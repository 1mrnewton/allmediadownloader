//! From a media playlist to the list of pieces to bring to disk. No I/O.

use std::{sync::Arc, time::Duration};

use allmedia_hls::{ByteRange, MediaPlaylist, Protection};
use url::{Position, Url};

use crate::{Limits, PeriodTimes, PieceId, StreamError, request::is_http};

/// One file to bring to disk.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Piece {
    pub(crate) id: PieceId,
    pub(crate) url: Url,
    /// The part of the file at `url` that is this piece, or `None` for the
    /// whole file.
    pub(crate) range: Option<ByteRange>,
    /// The piece's file name in the folder.
    pub(crate) name: String,
    /// What makes this the same piece when the stream is planned again: see
    /// [`identity`].
    pub(crate) identity: u64,
    /// What the piece is encrypted with, when it is.
    pub(crate) key: Option<PieceKey>,
    /// How long it plays, in seconds, when the playlist says. Zero for an
    /// initialization section.
    pub(crate) seconds: Option<f64>,
    /// Whether an answer that calls itself a web page is refused. Some
    /// servers give their segments that type on purpose, so this is only for
    /// a link that may lead to a folder.
    pub(crate) refuse_page: bool,
}

/// The key of a piece under ordinary AES-128 encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PieceKey {
    /// Shared by all the pieces under the same key: one long link must not
    /// be kept once for every segment.
    pub(crate) uri: Arc<Url>,
    pub(crate) iv: [u8; 16],
    /// The media sequence number; `None` for the initialization section.
    pub(crate) sequence: Option<u64>,
}

/// Everything a fetch needs to know about a playlist.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Layout {
    /// The initialization sections first, if there are any, then the segments
    /// in playback order.
    pub(crate) pieces: Vec<Piece>,
    /// How many of the pieces are initialization sections. More than one
    /// means that the same section is named in several places; that it is the
    /// same is checked once they are on disk.
    pub(crate) inits: usize,
    pub(crate) duration: Duration,
    /// Indexes into the segments: each one is the first segment after an
    /// `EXT-X-DISCONTINUITY`.
    pub(crate) discontinuities: Vec<usize>,
    /// See [`Fetched::periods`](crate::Fetched::periods).
    pub(crate) periods: Vec<PeriodTimes>,
    /// Set when the number of segments was worked out from a length that may
    /// have been rounded up: then the last may not exist. This is how long it
    /// would play.
    pub(crate) last_may_be_missing: Option<Duration>,
    /// Bits per second, when the manifest says.
    pub(crate) bandwidth: Option<u64>,
}

/// Checks that a playlist can be fetched and lists its pieces.
///
/// Everything that can be refused from the playlist alone is refused here,
/// before a single piece is asked for: DRM, a live stream, encryption
/// nobody can undo, a link that is not http, a declared size past the
/// limits.
///
/// `stream` is the caller's word for what the stream is: see [`identity`].
/// The playlist is taken apart on the way, so its links are not in memory
/// twice.
pub(crate) fn layout(
    media: MediaPlaylist,
    limits: &Limits,
    can_decrypt: bool,
    stream: Option<&str>,
) -> Result<Layout, StreamError> {
    let protection = media.protection();
    if let Protection::Drm(system) = &protection {
        return Err(StreamError::drm(system));
    }
    if media.is_live() {
        return Err(StreamError::Live);
    }
    if protection == Protection::Aes128 && !can_decrypt {
        return Err(StreamError::Encrypted);
    }
    let Some(first) = media.segments.first() else {
        return Err(StreamError::NoSegments);
    };
    let init = first.map.clone();
    if media.segments.len() > limits.max_segments {
        return Err(StreamError::TooManySegments {
            limit: limits.max_segments,
        });
    }

    let seconds = media.total_duration();
    let mut keys = KeyLinks::new(limits);
    let mut pieces = Vec::with_capacity(media.segments.len() + 1);
    if let Some(map) = init.as_deref() {
        let key = match map.protection() {
            Protection::Clear => None,
            // The parser refuses an encrypted section without an IV, so the
            // key is always there.
            _ => {
                let key = map.aes128().ok_or(StreamError::Encrypted)?;
                Some(PieceKey {
                    uri: keys.shared(key.key_uri, PieceId::Init)?,
                    iv: key.iv,
                    sequence: None,
                })
            }
        };
        pieces.push(Piece {
            id: PieceId::Init,
            url: map.uri.clone(),
            range: map.byte_range,
            name: format!("init.{}", extension(&map.uri)),
            identity: identity(stream, &map.uri, map.byte_range),
            key,
            seconds: Some(0.0),
            refuse_page: false,
        });
    }
    let inits = pieces.len();

    let mut discontinuities = Vec::new();
    for (index, segment) in media.segments.into_iter().enumerate() {
        if segment.map != init {
            return Err(StreamError::Unsupported(
                "a playlist whose initialization section changes part way through",
            ));
        }
        if segment.discontinuity && index > 0 {
            discontinuities.push(index);
        }
        let key = match segment.protection() {
            Protection::Clear => None,
            _ => {
                let key = segment.aes128().ok_or(StreamError::Encrypted)?;
                Some(PieceKey {
                    uri: keys.shared(key.key_uri, PieceId::Segment(index))?,
                    iv: key.iv,
                    sequence: Some(segment.sequence),
                })
            }
        };
        pieces.push(Piece {
            id: PieceId::Segment(index),
            range: segment.byte_range,
            name: format!("seg-{index:06}.{}", extension(&segment.uri)),
            identity: identity(stream, &segment.uri, segment.byte_range),
            url: segment.uri,
            key,
            seconds: Some(segment.duration),
            refuse_page: false,
        });
    }

    check(&pieces, limits)?;
    Ok(Layout {
        pieces,
        inits,
        duration: Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX),
        discontinuities,
        periods: Vec::new(),
        last_may_be_missing: None,
        bandwidth: None,
    })
}

/// Checks the link and the declared size of every piece, whatever kind of
/// stream it is a piece of.
pub(crate) fn check(pieces: &[Piece], limits: &Limits) -> Result<(), StreamError> {
    let mut declared: u64 = 0;
    for piece in pieces {
        if !is_http(&piece.url) {
            return Err(StreamError::BadLink {
                piece: Some(piece.id),
            });
        }
        if piece.url.as_str().len() > limits.max_link_bytes {
            return Err(StreamError::LinkTooLong {
                piece: Some(piece.id),
                limit: limits.max_link_bytes,
            });
        }
        let Some(range) = piece.range else { continue };
        if range.length == 0 {
            return Err(StreamError::Unsupported("a byte range of no bytes"));
        }
        if range.length > limits.max_piece_bytes {
            return Err(StreamError::TooLarge {
                piece: Some(piece.id),
                limit: limits.max_piece_bytes,
            });
        }
        declared = declared.saturating_add(range.length);
    }
    if let Some(limit) = limits.max_total_bytes
        && declared > limit
    {
        return Err(StreamError::TooLarge { piece: None, limit });
    }
    Ok(())
}

/// Hands out one shared copy of a key's link for all the pieces under it.
struct KeyLinks {
    longest: usize,
    last: Option<Arc<Url>>,
}

impl KeyLinks {
    fn new(limits: &Limits) -> Self {
        Self {
            longest: limits.max_link_bytes,
            last: None,
        }
    }

    /// The copy of `link`. Pieces under the same key follow each other, and
    /// a link that differs from the one before had a line of its own in the
    /// playlist, so looking back by one is enough.
    fn shared(&mut self, link: &Url, piece: PieceId) -> Result<Arc<Url>, StreamError> {
        if link.as_str().len() > self.longest {
            return Err(StreamError::LinkTooLong {
                piece: Some(piece),
                limit: self.longest,
            });
        }
        if let Some(last) = &self.last
            && **last == *link
        {
            return Ok(Arc::clone(last));
        }
        let link = Arc::new(link.clone());
        self.last = Some(Arc::clone(&link));
        Ok(link)
    }
}

/// The last part of a link's path: `seg-12.ts` of `/show/720p/seg-12.ts`.
fn file_name(url: &Url) -> &str {
    url.path().rsplit('/').next().unwrap_or_default()
}

/// The extension a piece's file gets: the link's own when it is short and
/// plain, otherwise `bin`. The name on disk never takes anything else from
/// the link.
pub(crate) fn extension(url: &Url) -> String {
    let plain = |extension: &&str| {
        (1..=5).contains(&extension.len()) && extension.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    file_name(url)
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(plain)
        .map_or_else(|| "bin".to_owned(), str::to_ascii_lowercase)
}

/// What makes a piece the same piece when the stream is planned again.
///
/// Without a word from the caller that is its whole link as it is asked for
/// (host, path and query) and its byte range. Two qualities of a video often
/// name their segments alike and differ in a folder or in the query, so
/// nothing less tells them apart.
///
/// Signed links change with every plan. A caller who says what the `stream`
/// is vouches for the rest of the link: then it is that text, the file name
/// at the end of the link's path, and the byte range.
///
/// The piece's place in the playlist is part of its name on disk, so that
/// counts too, either way.
pub(crate) fn identity(stream: Option<&str>, url: &Url, range: Option<ByteRange>) -> u64 {
    // FNV-1a, 64 bits: small, and the same on every system and in every
    // version, which a hasher from the standard library does not promise.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    // The first byte keeps the two kinds apart, and the length keeps the
    // text and the file name from running into each other.
    match stream {
        Some(text) => {
            feed(&[1]);
            feed(&(text.len() as u64).to_le_bytes());
            feed(text.as_bytes());
            feed(file_name(url).as_bytes());
        }
        None => {
            feed(&[0]);
            feed(url[..Position::AfterQuery].as_bytes());
        }
    }
    match range {
        Some(range) => {
            feed(&[1]);
            feed(&range.offset.to_le_bytes());
            feed(&range.length.to_le_bytes());
        }
        None => feed(&[0]),
    }
    hash
}

#[cfg(test)]
mod tests {
    use allmedia_hls::{Playlist, parse};

    use super::*;

    fn media(text: &str) -> MediaPlaylist {
        let base = Url::parse("https://media.example/show/720p/index.m3u8").expect("a url");
        match parse(text, &base).expect("a playlist") {
            Playlist::Media(media) => media,
            Playlist::Master(_) => panic!("expected a media playlist"),
        }
    }

    fn plain(text: &str) -> Result<Layout, StreamError> {
        layout(media(text), &Limits::default(), false, None)
    }

    const TS: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
        #EXTINF:6.0,\nseg-0.ts?token=abc\n\
        #EXTINF:5.5,\nhttps://cdn.example/x/seg-1.TS\n\
        #EXT-X-DISCONTINUITY\n\
        #EXTINF:2.25,\nsegment\n\
        #EXT-X-ENDLIST\n";

    #[test]
    fn segments_are_listed_in_order_with_names_of_our_own() {
        let layout = plain(TS).expect("a layout");
        assert_eq!(layout.inits, 0);
        let names: Vec<&str> = layout.pieces.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["seg-000000.ts", "seg-000001.ts", "seg-000002.bin"]);
        assert_eq!(layout.pieces[1].id, PieceId::Segment(1));
        assert_eq!(
            layout.pieces[1].url.as_str(),
            "https://cdn.example/x/seg-1.TS"
        );
        assert_eq!(layout.duration, Duration::from_millis(13_750));
        assert_eq!(layout.discontinuities, [2]);
        assert!(layout.pieces.iter().all(|piece| piece.key.is_none()));
    }

    #[test]
    fn the_initialization_section_comes_first_and_ranges_are_kept() {
        let layout = plain(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
             #EXT-X-MAP:URI=\"all.mp4\",BYTERANGE=\"800@0\"\n\
             #EXTINF:4,\n#EXT-X-BYTERANGE:1000@800\nall.mp4\n\
             #EXTINF:4,\n#EXT-X-BYTERANGE:500\nall.mp4\n\
             #EXT-X-ENDLIST\n",
        )
        .expect("a layout");
        assert_eq!(layout.inits, 1);
        assert_eq!(layout.pieces.len(), 3);
        assert_eq!(layout.pieces[0].id, PieceId::Init);
        assert_eq!(layout.pieces[0].name, "init.mp4");
        let ranges: Vec<(u64, u64)> = layout
            .pieces
            .iter()
            .map(|piece| {
                let range = piece.range.expect("a range");
                (range.offset, range.length)
            })
            .collect();
        assert_eq!(ranges, [(0, 800), (800, 1000), (1800, 500)]);
        // The same file three times, three different pieces.
        assert_ne!(layout.pieces[0].identity, layout.pieces[1].identity);
        assert_ne!(layout.pieces[1].identity, layout.pieces[2].identity);
    }

    fn url(link: &str) -> Url {
        Url::parse(link).expect("a url")
    }

    #[test]
    fn without_a_text_only_the_same_link_is_the_same_piece() {
        let at = |link: &str| identity(None, &url(link), None);
        let first = at("https://a.example/v/720p/seg-7.ts?sig=aaa");
        assert_eq!(first, at("https://a.example/v/720p/seg-7.ts?sig=aaa"));
        // A fragment is not part of what is asked for.
        assert_eq!(first, at("https://a.example/v/720p/seg-7.ts?sig=aaa#x"));
        for other in [
            "https://a.example/v/360p/seg-7.ts?sig=aaa",
            "https://b.example/v/720p/seg-7.ts?sig=aaa",
            "https://a.example/v/720p/seg-7.ts?sig=bbb",
            "https://a.example/v/720p/seg-7.ts",
            "https://a.example/v/720p/seg-8.ts?sig=aaa",
        ] {
            assert_ne!(first, at(other), "{other}");
        }
    }

    #[test]
    fn with_a_text_a_piece_keeps_its_identity_when_its_link_is_signed_again() {
        let at = |text: &str, link: &str| identity(Some(text), &url(link), None);
        let first = at("job 42", "https://a.cdn.example/t/111/seg-7.ts?sig=aaa");
        assert_eq!(
            first,
            at("job 42", "https://b.cdn.example/t/222/seg-7.ts?sig=bbb")
        );
        assert_ne!(
            first,
            at("job 42", "https://a.cdn.example/t/111/seg-8.ts?sig=aaa")
        );
        assert_ne!(
            first,
            at("job 43", "https://a.cdn.example/t/111/seg-7.ts?sig=aaa")
        );
        // The end of the text is not taken for the start of the file name.
        assert_ne!(
            at("job 4", "https://a.example/2.ts"),
            at("job 42", "https://a.example/.ts")
        );
        // A text never matches the absence of one.
        let link = url("https://a.example/seg-7.ts");
        assert_ne!(identity(Some(""), &link, None), identity(None, &link, None));
    }

    #[test]
    fn the_byte_range_counts_with_and_without_a_text() {
        let file = url("https://a.cdn.example/all.ts");
        let range = |offset, length| Some(ByteRange { length, offset });
        for text in [None, Some("job 42")] {
            let of = |range| identity(text, &file, range);
            assert_ne!(of(None), of(range(0, 10)));
            assert_ne!(of(range(0, 10)), of(range(10, 10)));
            assert_eq!(of(range(5, 10)), of(range(5, 10)));
        }
    }

    #[test]
    fn a_live_playlist_is_refused() {
        let live = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg-0.ts\n";
        assert!(matches!(plain(live), Err(StreamError::Live)));
    }

    #[test]
    fn an_empty_playlist_is_refused() {
        let empty = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-ENDLIST\n";
        assert!(matches!(plain(empty), Err(StreamError::NoSegments)));
    }

    const AES: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"keys/a.bin\"\n\
        #EXTINF:6,\nseg-7.ts\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"keys/b.bin\",IV=0x000102030405060708090A0B0C0D0E0F\n\
        #EXTINF:6,\nseg-8.ts\n\
        #EXT-X-KEY:METHOD=NONE\n\
        #EXTINF:6,\nseg-9.ts\n\
        #EXT-X-ENDLIST\n";

    #[test]
    fn an_encrypted_playlist_is_refused_when_nothing_can_decrypt_it() {
        assert!(matches!(plain(AES), Err(StreamError::Encrypted)));
    }

    #[test]
    fn with_a_decryptor_every_encrypted_piece_carries_its_key() {
        let layout = layout(media(AES), &Limits::default(), true, None).expect("a layout");
        let first = layout.pieces[0].key.as_ref().expect("a key");
        assert_eq!(
            first.uri.as_str(),
            "https://media.example/show/720p/keys/a.bin"
        );
        // No IV in the tag: the media sequence number, big-endian.
        let mut from_sequence = [0u8; 16];
        from_sequence[15] = 7;
        assert_eq!(first.iv, from_sequence);
        assert_eq!(first.sequence, Some(7));

        let second = layout.pieces[1].key.as_ref().expect("a key");
        assert_eq!(
            second.uri.as_str(),
            "https://media.example/show/720p/keys/b.bin"
        );
        assert_eq!(
            second.iv,
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
        );
        assert_eq!(second.sequence, Some(8));

        assert!(layout.pieces[2].key.is_none());
    }

    #[test]
    fn pieces_under_one_key_share_its_link_and_the_link_has_the_limit_of_any_other() {
        let text = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"{}\"\n\
             #EXTINF:6,\ns-0.ts\n#EXTINF:6,\ns-1.ts\n#EXT-X-ENDLIST\n",
            "k".repeat(300)
        );
        let whole = layout(media(&text), &Limits::default(), true, None).expect("a layout");
        let link = |index: usize| &whole.pieces[index].key.as_ref().expect("a key").uri;
        assert!(Arc::ptr_eq(link(0), link(1)));

        let limits = Limits {
            max_link_bytes: 300,
            ..Limits::default()
        };
        assert!(matches!(
            layout(media(&text), &limits, true, None),
            Err(StreamError::LinkTooLong {
                piece: Some(PieceId::Segment(0)),
                limit: 300
            })
        ));
    }

    #[test]
    fn drm_is_refused_before_anything_else_and_never_reaches_a_decryptor() {
        let fairplay = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
            #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
            #EXTINF:6,\nseg-0.ts\n";
        for can_decrypt in [false, true] {
            match layout(media(fairplay), &Limits::default(), can_decrypt, None) {
                Err(StreamError::Drm { system }) => assert_eq!(system, "FairPlay"),
                other => panic!("expected a DRM error, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_key_format_nobody_knows_is_named_short_and_plain() {
        let text = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
             #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\",KEYFORMAT=\"\u{1b}[31m{}\"\n\
             #EXTINF:6,\nseg-0.ts\n#EXT-X-ENDLIST\n",
            "x".repeat(100_000)
        );
        match plain(&text) {
            Err(StreamError::Drm { system }) => {
                assert_eq!(system, format!("[31m{}", "x".repeat(60)));
            }
            other => panic!("expected a DRM error, got {other:?}"),
        }
    }

    #[test]
    fn a_second_initialization_section_is_refused() {
        let two = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXT-X-MAP:URI=\"init-a.mp4\"\n#EXTINF:4,\na-0.m4s\n\
            #EXT-X-DISCONTINUITY\n\
            #EXT-X-MAP:URI=\"init-b.mp4\"\n#EXTINF:4,\nb-0.m4s\n\
            #EXT-X-ENDLIST\n";
        assert!(matches!(plain(two), Err(StreamError::Unsupported(_))));

        let late = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXTINF:4,\na-0.ts\n\
            #EXT-X-MAP:URI=\"init-b.mp4\"\n#EXTINF:4,\nb-0.m4s\n\
            #EXT-X-ENDLIST\n";
        assert!(matches!(plain(late), Err(StreamError::Unsupported(_))));
    }

    #[test]
    fn a_link_that_is_not_http_is_refused_with_its_piece() {
        let odd = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXTINF:4,\nseg-0.ts\n#EXTINF:4,\nfile:///etc/hosts\n#EXT-X-ENDLIST\n";
        assert!(matches!(
            plain(odd),
            Err(StreamError::BadLink {
                piece: Some(PieceId::Segment(1))
            })
        ));
    }

    #[test]
    fn a_link_longer_than_the_limit_is_refused_with_its_piece() {
        let long = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
             #EXTINF:4,\nseg-0.ts\n#EXTINF:4,\n{}/seg-1.ts\n#EXT-X-ENDLIST\n",
            "d".repeat(200)
        );
        let limits = Limits {
            max_link_bytes: 200,
            ..Limits::default()
        };
        assert!(matches!(
            layout(media(&long), &limits, false, None),
            Err(StreamError::LinkTooLong {
                piece: Some(PieceId::Segment(1)),
                limit: 200
            })
        ));
        assert!(layout(media(&long), &Limits::default(), false, None).is_ok());
    }

    #[test]
    fn declared_sizes_past_the_limits_are_refused() {
        let ranges = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXTINF:4,\n#EXT-X-BYTERANGE:600@0\nall.ts\n\
            #EXTINF:4,\n#EXT-X-BYTERANGE:5000@600\nall.ts\n\
            #EXT-X-ENDLIST\n";
        let piece = Limits {
            max_piece_bytes: 1000,
            ..Limits::default()
        };
        assert!(matches!(
            layout(media(ranges), &piece, false, None),
            Err(StreamError::TooLarge {
                piece: Some(PieceId::Segment(1)),
                limit: 1000
            })
        ));
        let total = Limits {
            max_total_bytes: Some(5000),
            ..Limits::default()
        };
        assert!(matches!(
            layout(media(ranges), &total, false, None),
            Err(StreamError::TooLarge {
                piece: None,
                limit: 5000
            })
        ));
        assert!(layout(media(ranges), &Limits::default(), false, None).is_ok());
    }

    #[test]
    fn more_segments_than_the_limit_are_refused() {
        let limits = Limits {
            max_segments: 2,
            ..Limits::default()
        };
        assert!(matches!(
            layout(media(TS), &limits, false, None),
            Err(StreamError::TooManySegments { limit: 2 })
        ));
    }
}
