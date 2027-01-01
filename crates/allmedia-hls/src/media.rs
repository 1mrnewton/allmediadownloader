//! Media playlists: the segments of one stream, in order.

use std::sync::Arc;

use url::Url;

use crate::key::{Key, Protection, default_iv};

/// A part of a file: `length` bytes starting at `offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    /// How many bytes.
    pub length: u64,
    /// Where the first byte is, counted from the start of the file.
    pub offset: u64,
}

impl ByteRange {
    /// The offset just past the last byte, where a following range with no
    /// offset of its own begins. The parser never makes a range whose end
    /// does not fit 64 bits.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.length)
    }
}

/// A media initialization section (`EXT-X-MAP`): the header a player needs
/// before the segments that follow it, as in fragmented MP4.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Map {
    /// Where the section is, resolved against the playlist's URL.
    pub uri: Url,
    /// The part of that file that holds the section, or `None` for the
    /// whole file.
    pub byte_range: Option<ByteRange>,
    /// The keys that apply to the section itself: those in force where its
    /// `EXT-X-MAP` stands (RFC 8216, section 4.3.2.4). Empty when the
    /// section is not encrypted.
    ///
    /// These are not always the keys of the segments that use the section.
    /// A key written after the `EXT-X-MAP` encrypts the segments and leaves
    /// the section clear.
    pub keys: Vec<Arc<Key>>,
}

impl Map {
    /// What the section's keys mean: DRM if one of them belongs to a DRM
    /// system, else AES-128, else clear.
    pub fn protection(&self) -> Protection {
        protection_of(&self.keys)
    }

    /// The key link and IV to decrypt the section with, when its protection
    /// is [`Protection::Aes128`]. `None` for a clear section and for one
    /// under DRM.
    ///
    /// The IV is always the key tag's own. A section has no sequence number
    /// to stand in for a missing one, so the parser refuses a playlist whose
    /// AES-128 key over an `EXT-X-MAP` has no IV.
    pub fn aes128(&self) -> Option<Aes128<'_>> {
        let key = ordinary_key(&self.keys)?;
        Some(Aes128 {
            key_uri: key.uri.as_ref()?,
            iv: key.iv?,
        })
    }
}

/// What the keys in force at one place mean together.
fn protection_of(keys: &[Arc<Key>]) -> Protection {
    keys.iter()
        .fold(Protection::Clear, |found, key| found.or(key.protection()))
}

/// The key to decrypt with, when `keys` together mean ordinary AES-128
/// encryption. `None` when they mean clear, and when they mean DRM.
fn ordinary_key(keys: &[Arc<Key>]) -> Option<&Key> {
    if protection_of(keys) != Protection::Aes128 {
        return None;
    }
    let ordinary = |key: &&Arc<Key>| key.protection() == Protection::Aes128;
    keys.iter().find(ordinary).map(Arc::as_ref)
}

/// `EXT-X-PLAYLIST-TYPE`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlaylistType {
    /// `VOD`: the playlist never changes.
    Vod,
    /// `EVENT`: segments are only ever added at the end.
    Event,
}

/// One segment of a media playlist: a link and everything that applies to
/// it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Segment {
    /// The media sequence number: the playlist's `EXT-X-MEDIA-SEQUENCE` for
    /// its first segment, one more for each segment after it.
    pub sequence: u64,
    /// The discontinuity sequence number: the playlist's
    /// `EXT-X-DISCONTINUITY-SEQUENCE`, plus one for every
    /// `EXT-X-DISCONTINUITY` up to and including this segment's.
    pub discontinuity_sequence: u64,
    /// The segment's file, resolved against the playlist's URL.
    pub uri: Url,
    /// Seconds of media, from `EXTINF`.
    pub duration: f64,
    /// The title after the duration in `EXTINF`, when there is one.
    pub title: Option<String>,
    /// The part of the file that is this segment (`EXT-X-BYTERANGE`), or
    /// `None` for the whole file.
    ///
    /// The offset is always filled in. When the tag writes none, the range
    /// starts where the segment before ended, if that was a range of the
    /// same file. If no earlier segment is a range of that file, it starts
    /// at byte 0. The parser refuses the playlist in the case between: an
    /// earlier segment is a range of the file, and the segment just before
    /// is not.
    pub byte_range: Option<ByteRange>,
    /// `EXT-X-DISCONTINUITY` stands before this segment: its encoding or
    /// timestamps do not continue those of the segment before.
    pub discontinuity: bool,
    /// `EXT-X-PROGRAM-DATE-TIME` for this segment, as written.
    pub program_date_time: Option<String>,
    /// The initialization section this segment needs, if any. Segments
    /// under the same `EXT-X-MAP` share one.
    pub map: Option<Arc<Map>>,
    /// The keys that apply to this segment; empty when it is not
    /// encrypted. More than one means the same key in the formats of
    /// several systems.
    pub keys: Vec<Arc<Key>>,
}

/// What it takes to decrypt a segment or an initialization section under
/// ordinary AES-128 encryption. Made by [`Segment::aes128`] and
/// [`Map::aes128`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aes128<'a> {
    /// Where the 16 key bytes are served.
    pub key_uri: &'a Url,
    /// The initialization vector: the key tag's own. For a segment whose
    /// key tag has none, the segment's sequence number.
    pub iv: [u8; 16],
}

impl Segment {
    /// What this segment's keys mean: DRM if one of them belongs to a DRM
    /// system, else AES-128, else clear.
    pub fn protection(&self) -> Protection {
        protection_of(&self.keys)
    }

    /// The key link and IV to decrypt this segment with, when its
    /// protection is [`Protection::Aes128`]. `None` for a clear segment and
    /// for one under DRM.
    ///
    /// This is for the segment alone. Its initialization section has keys
    /// of its own: see [`Map::aes128`].
    pub fn aes128(&self) -> Option<Aes128<'_>> {
        let key = ordinary_key(&self.keys)?;
        Some(Aes128 {
            key_uri: key.uri.as_ref()?,
            iv: key.iv.unwrap_or_else(|| default_iv(self.sequence)),
        })
    }
}

/// Sound that is in its segments without a container: frame after frame, with
/// at most a tag in front. RFC 8216, 3.4, calls that packed audio, and these
/// are all it allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackedAudio {
    /// AAC, each frame behind an ADTS header.
    Aac,
    Mp3,
    Ac3,
    /// Enhanced AC-3.
    Eac3,
}

impl PackedAudio {
    /// By the ending of a segment's name, which is all there is to see of it
    /// in a playlist.
    fn named(segment: &Url) -> Option<Self> {
        let name = segment.path().rsplit('/').next()?;
        let (_, ext) = name.rsplit_once('.')?;
        Some(match ext.to_ascii_lowercase().as_str() {
            "aac" => Self::Aac,
            "mp3" => Self::Mp3,
            "ac3" => Self::Ac3,
            "ec3" => Self::Eac3,
            _ => return None,
        })
    }
}

/// A media playlist: the segments of one stream.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MediaPlaylist {
    /// `EXT-X-VERSION`, when given.
    pub version: Option<u32>,
    /// `EXT-X-TARGETDURATION`: the longest a segment may be, in seconds. A
    /// live playlist is reloaded about this often. Every well-formed
    /// playlist has it.
    pub target_duration: Option<u64>,
    /// `EXT-X-MEDIA-SEQUENCE`: the sequence number of the first segment; 0
    /// when not given.
    pub media_sequence: u64,
    /// `EXT-X-DISCONTINUITY-SEQUENCE`; 0 when not given.
    pub discontinuity_sequence: u64,
    /// `EXT-X-PLAYLIST-TYPE`, when given.
    pub playlist_type: Option<PlaylistType>,
    /// `EXT-X-ENDLIST` is present: no segment will ever be added. Without
    /// it the stream is live and the playlist must be loaded again for more.
    pub ended: bool,
    /// `EXT-X-I-FRAMES-ONLY` is present: each segment is a single key frame.
    pub i_frames_only: bool,
    /// `EXT-X-INDEPENDENT-SEGMENTS` is present.
    pub independent_segments: bool,
    /// The segments, in the order written.
    pub segments: Vec<Segment>,
    pub(crate) protection: Protection,
}

impl MediaPlaylist {
    /// True while the stream may still grow: there is no `EXT-X-ENDLIST`.
    pub fn is_live(&self) -> bool {
        !self.ended
    }

    /// Seconds of media in the playlist: the sum of its segments, and 0
    /// when there are none.
    pub fn total_duration(&self) -> f64 {
        // Counted up from zero. The sum of no floats at all is negative
        // zero, which prints as "-0".
        self.segments
            .iter()
            .fold(0.0, |total, segment| total + segment.duration)
    }

    /// The sound its segments are, when their names say that they are sound
    /// without a container. `None` says nothing: a server may give them any
    /// name.
    pub fn packed_audio(&self) -> Option<PackedAudio> {
        // What has an initialization section has a container.
        let kind = |segment: &Segment| match segment.map {
            None => PackedAudio::named(&segment.uri),
            Some(_) => None,
        };
        let first = kind(self.segments.first()?)?;
        let is_same = |segment| kind(segment) == Some(first);
        self.segments.iter().all(is_same).then_some(first)
    }

    /// What it takes to use this playlist: DRM if any key in it belongs to
    /// a DRM system, else AES-128 if any is an ordinary key, else clear.
    ///
    /// It counts every `EXT-X-KEY` in the text, also one at the very end
    /// that no segment follows yet. A playlist that is clear in one part and
    /// encrypted in another reports the encryption.
    pub fn protection(&self) -> Protection {
        self.protection.clone()
    }
}
