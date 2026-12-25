//! The line-by-line reader that turns a playlist's text into typed data.
//!
//! One pass over the lines. A tag either applies to the whole playlist, or
//! is held until the link it describes comes along.

use url::Url;

use crate::attributes::{AttributeList, Resolution, decimal_integer};
use crate::error::HlsError;
use crate::key::{Key, Protection, read_key};
use crate::master::{IFrameVariant, MasterPlaylist, MediaType, Rendition, Variant};
use crate::media::MediaPlaylist;
use crate::{Limits, Playlist};

/// The two kinds of playlist. The first tag that belongs to one of them
/// decides, and a later tag of the other kind is an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Master,
    Media,
}

/// Which kind of playlist a tag belongs to. `None` for tags both kinds may
/// carry and for tags this crate does not know.
fn kind_of(tag: &str) -> Option<Kind> {
    match tag {
        "EXT-X-STREAM-INF"
        | "EXT-X-I-FRAME-STREAM-INF"
        | "EXT-X-MEDIA"
        | "EXT-X-SESSION-KEY"
        | "EXT-X-SESSION-DATA" => Some(Kind::Master),
        "EXTINF"
        | "EXT-X-BYTERANGE"
        | "EXT-X-DISCONTINUITY"
        | "EXT-X-KEY"
        | "EXT-X-MAP"
        | "EXT-X-PROGRAM-DATE-TIME"
        | "EXT-X-DATERANGE"
        | "EXT-X-TARGETDURATION"
        | "EXT-X-MEDIA-SEQUENCE"
        | "EXT-X-DISCONTINUITY-SEQUENCE"
        | "EXT-X-ENDLIST"
        | "EXT-X-PLAYLIST-TYPE"
        | "EXT-X-I-FRAMES-ONLY" => Some(Kind::Media),
        _ => None,
    }
}

/// `#EXTM3U`, alone on its line or followed by a space and anything.
fn is_header(line: &str) -> bool {
    line.strip_prefix("#EXTM3U")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

pub(crate) fn parse(text: &str, base: &Url, limits: &Limits) -> Result<Playlist, HlsError> {
    // A byte-order mark is not allowed in a playlist and turns up anyway.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // `lines` ends a line at LF or CRLF; `trim` drops stray spaces and any
    // carriage return left over.
    let mut lines = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim()));

    let first = lines.by_ref().find(|(_, line)| !line.is_empty());
    if !first.is_some_and(|(_, line)| is_header(line)) {
        return Err(HlsError::MissingHeader);
    }

    let mut reader = Reader::new(base, limits);
    for (number, line) in lines {
        if line.is_empty() {
            continue;
        }
        match line.strip_prefix('#') {
            // A tag. Any other line that starts with `#` is a comment.
            Some(rest) if rest.starts_with("EXT") => reader.tag(number, rest)?,
            Some(_) => {}
            None => reader.uri(number, line)?,
        }
    }
    reader.finish()
}

/// What an `EXT-X-STREAM-INF` says, held until its link comes.
struct StreamInf {
    bandwidth: Option<u64>,
    average_bandwidth: Option<u64>,
    resolution: Option<Resolution>,
    frame_rate: Option<f64>,
    codecs: Vec<String>,
    audio: Option<String>,
    video: Option<String>,
    subtitles: Option<String>,
    closed_captions: Option<String>,
}

/// `CODECS`, split at its commas.
fn codecs(attributes: &AttributeList<'_>) -> Vec<String> {
    let listed = attributes.text("CODECS").unwrap_or_default();
    listed
        .split(',')
        .map(str::trim)
        .filter(|codec| !codec.is_empty())
        .map(str::to_owned)
        .collect()
}

/// An attribute that names something: absent when it is empty.
fn named(attributes: &AttributeList<'_>, name: &str) -> Option<String> {
    attributes
        .text(name)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

struct Reader<'a> {
    base: &'a Url,
    limits: &'a Limits,
    kind: Option<Kind>,
    version: Option<u32>,
    independent_segments: bool,

    variants: Vec<Variant>,
    iframe_variants: Vec<IFrameVariant>,
    renditions: Vec<Rendition>,
    session_keys: Vec<Key>,
    /// An `EXT-X-STREAM-INF` that waits for its link, and the line it is on.
    open_variant: Option<(usize, StreamInf)>,
}

impl<'a> Reader<'a> {
    fn new(base: &'a Url, limits: &'a Limits) -> Self {
        Self {
            base,
            limits,
            kind: None,
            version: None,
            independent_segments: false,
            variants: Vec::new(),
            iframe_variants: Vec::new(),
            renditions: Vec::new(),
            session_keys: Vec::new(),
            open_variant: None,
        }
    }

    /// Resolves a link against the playlist's own URL.
    fn resolve(&self, link: &str, line: usize) -> Result<Url, HlsError> {
        self.base
            .join(link)
            .map_err(|_| HlsError::InvalidUri { line })
    }

    /// Settles the playlist's kind, or refuses a tag of the other kind.
    fn claim(&mut self, kind: Kind, line: usize) -> Result<(), HlsError> {
        match self.kind {
            None => {
                self.kind = Some(kind);
                Ok(())
            }
            Some(settled) if settled == kind => Ok(()),
            Some(_) => Err(HlsError::MixedPlaylist { line }),
        }
    }

    /// One tag line, without its `#`.
    fn tag(&mut self, line: usize, text: &str) -> Result<(), HlsError> {
        let (name, value) = text.split_once(':').unwrap_or((text, ""));
        let (name, value) = (name.trim_end(), value.trim_start());
        if let Some(kind) = kind_of(name) {
            self.claim(kind, line)?;
        }
        match name {
            "EXT-X-VERSION" => {
                self.version = decimal_integer(value).and_then(|version| version.try_into().ok());
            }
            "EXT-X-INDEPENDENT-SEGMENTS" => self.independent_segments = true,
            "EXT-X-STREAM-INF" => self.stream_inf(line, value)?,
            "EXT-X-I-FRAME-STREAM-INF" => self.iframe_stream_inf(line, value)?,
            "EXT-X-MEDIA" => self.media(line, value)?,
            "EXT-X-SESSION-KEY" => self.session_key(line, value)?,
            // Tags this crate does not know are skipped.
            _ => {}
        }
        Ok(())
    }

    /// One link line.
    fn uri(&mut self, line: usize, link: &str) -> Result<(), HlsError> {
        if let Some((_, info)) = self.open_variant.take() {
            let uri = self.resolve(link, line)?;
            self.variants.push(Variant {
                uri,
                bandwidth: info.bandwidth,
                average_bandwidth: info.average_bandwidth,
                resolution: info.resolution,
                frame_rate: info.frame_rate,
                codecs: info.codecs,
                audio: info.audio,
                video: info.video,
                subtitles: info.subtitles,
                closed_captions: info.closed_captions,
            });
            return Ok(());
        }
        Err(HlsError::UnexpectedUri { line })
    }

    /// Makes room for one more entry of a master playlist, or refuses.
    fn count_entry(&self) -> Result<(), HlsError> {
        let entries = self.variants.len()
            + self.iframe_variants.len()
            + self.renditions.len()
            + self.session_keys.len()
            + usize::from(self.open_variant.is_some());
        if entries >= self.limits.max_entries {
            return Err(HlsError::TooManyEntries {
                limit: self.limits.max_entries,
            });
        }
        Ok(())
    }

    fn stream_inf(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        if let Some((open_line, _)) = self.open_variant {
            return Err(HlsError::MissingUri {
                line: open_line,
                tag: "EXT-X-STREAM-INF",
            });
        }
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        let info = StreamInf {
            bandwidth: attributes.integer("BANDWIDTH"),
            average_bandwidth: attributes.integer("AVERAGE-BANDWIDTH"),
            resolution: attributes.resolution("RESOLUTION"),
            frame_rate: attributes.float("FRAME-RATE").filter(|rate| *rate > 0.0),
            codecs: codecs(&attributes),
            audio: named(&attributes, "AUDIO"),
            video: named(&attributes, "VIDEO"),
            subtitles: named(&attributes, "SUBTITLES"),
            // `CLOSED-CAPTIONS=NONE` says there are none.
            closed_captions: named(&attributes, "CLOSED-CAPTIONS").filter(|group| group != "NONE"),
        };
        self.open_variant = Some((line, info));
        Ok(())
    }

    fn iframe_stream_inf(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        const TAG: &str = "EXT-X-I-FRAME-STREAM-INF";
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        let link = attributes.text("URI").filter(|link| !link.is_empty());
        let link = link.ok_or(HlsError::InvalidTag {
            line,
            tag: TAG,
            reason: "URI is missing",
        })?;
        self.iframe_variants.push(IFrameVariant {
            uri: self.resolve(link, line)?,
            bandwidth: attributes.integer("BANDWIDTH"),
            average_bandwidth: attributes.integer("AVERAGE-BANDWIDTH"),
            resolution: attributes.resolution("RESOLUTION"),
            codecs: codecs(&attributes),
            video: named(&attributes, "VIDEO"),
        });
        Ok(())
    }

    fn media(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        const TAG: &str = "EXT-X-MEDIA";
        let invalid = |reason| HlsError::InvalidTag {
            line,
            tag: TAG,
            reason,
        };
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        let kind = named(&attributes, "TYPE").ok_or_else(|| invalid("TYPE is missing"))?;
        let group_id =
            named(&attributes, "GROUP-ID").ok_or_else(|| invalid("GROUP-ID is missing"))?;
        let uri = match attributes.text("URI").filter(|link| !link.is_empty()) {
            Some(link) => Some(self.resolve(link, line)?),
            None => None,
        };
        self.renditions.push(Rendition {
            kind: MediaType::from_text(&kind),
            group_id,
            name: named(&attributes, "NAME"),
            language: named(&attributes, "LANGUAGE"),
            default: attributes.is_yes("DEFAULT"),
            autoselect: attributes.is_yes("AUTOSELECT"),
            forced: attributes.is_yes("FORCED"),
            channels: named(&attributes, "CHANNELS"),
            uri,
            instream_id: named(&attributes, "INSTREAM-ID"),
        });
        Ok(())
    }

    fn session_key(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        // `METHOD=NONE` has no place here; it is no key, so nothing is kept.
        if let Some(key) = read_key(&attributes, self.base, line, "EXT-X-SESSION-KEY")? {
            self.session_keys.push(key);
        }
        Ok(())
    }

    fn finish(self) -> Result<Playlist, HlsError> {
        if let Some((line, _)) = self.open_variant {
            return Err(HlsError::MissingUri {
                line,
                tag: "EXT-X-STREAM-INF",
            });
        }
        match self.kind {
            None => Err(HlsError::Empty),
            Some(Kind::Master) => Ok(Playlist::Master(MasterPlaylist {
                version: self.version,
                independent_segments: self.independent_segments,
                variants: self.variants,
                iframe_variants: self.iframe_variants,
                renditions: self.renditions,
                session_keys: self.session_keys,
            })),
            Some(Kind::Media) => Ok(Playlist::Media(MediaPlaylist {
                version: self.version,
                target_duration: None,
                media_sequence: 0,
                discontinuity_sequence: 0,
                playlist_type: None,
                ended: false,
                i_frames_only: false,
                independent_segments: self.independent_segments,
                segments: Vec::new(),
                protection: Protection::Clear,
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Playlist, HlsError> {
        let base = Url::parse("https://media.test/a/index.m3u8").unwrap();
        parse(text, &base, &Limits::default())
    }

    #[test]
    fn the_header_must_come_first() {
        assert_eq!(read(""), Err(HlsError::MissingHeader));
        assert_eq!(read("\n\n"), Err(HlsError::MissingHeader));
        assert_eq!(
            read("<!doctype html><title>Not found</title>"),
            Err(HlsError::MissingHeader)
        );
        assert_eq!(
            read("#EXT-X-ENDLIST\n#EXTM3U\n"),
            Err(HlsError::MissingHeader)
        );
        assert_eq!(
            read("#EXTM3U8\n#EXT-X-ENDLIST\n"),
            Err(HlsError::MissingHeader)
        );
        assert_eq!(
            read("# EXTM3U\n#EXT-X-ENDLIST\n"),
            Err(HlsError::MissingHeader)
        );
    }

    #[test]
    fn blank_lines_a_byte_order_mark_and_spaces_may_come_before_the_header() {
        for text in [
            "#EXTM3U\n#EXT-X-ENDLIST\n",
            "\u{feff}#EXTM3U\n#EXT-X-ENDLIST\n",
            "\n\r\n  #EXTM3U  \r\n#EXT-X-ENDLIST",
            "#EXTM3U some players write more here\n#EXT-X-ENDLIST\n",
        ] {
            assert!(read(text).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn a_header_alone_is_empty() {
        assert_eq!(read("#EXTM3U"), Err(HlsError::Empty));
        assert_eq!(
            read("#EXTM3U\n#EXT-X-VERSION:4\n# a comment\n\n"),
            Err(HlsError::Empty)
        );
        assert_eq!(
            read("#EXTM3U\n#EXT-X-SOMETHING-NEW:1\n"),
            Err(HlsError::Empty)
        );
    }

    #[test]
    fn the_first_telling_tag_decides_the_kind() {
        assert!(matches!(
            read("#EXTM3U\n#EXT-X-TARGETDURATION:6\n"),
            Ok(Playlist::Media(_))
        ));
        assert!(matches!(
            read("#EXTM3U\n#EXT-X-SESSION-DATA:DATA-ID=\"x\",VALUE=\"y\"\n"),
            Ok(Playlist::Master(_))
        ));
    }

    #[test]
    fn tags_of_both_kinds_are_refused_at_the_second_kind() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\"\n";
        assert_eq!(read(text), Err(HlsError::MixedPlaylist { line: 4 }));
        let text = "#EXTM3U\n#EXT-X-SESSION-DATA:DATA-ID=\"x\"\n#EXT-X-ENDLIST\n";
        assert_eq!(read(text), Err(HlsError::MixedPlaylist { line: 3 }));
    }

    #[test]
    fn version_and_independent_segments_fit_both_kinds() {
        let text = "#EXTM3U\r\n#EXT-X-VERSION: 7\r\n#EXT-X-INDEPENDENT-SEGMENTS\r\n";
        let Ok(Playlist::Media(media)) = read(&format!("{text}#EXT-X-ENDLIST\r\n")) else {
            panic!("expected a media playlist");
        };
        assert_eq!(media.version, Some(7));
        assert!(media.independent_segments);

        let Ok(Playlist::Master(master)) =
            read(&format!("{text}#EXT-X-SESSION-DATA:DATA-ID=\"x\""))
        else {
            panic!("expected a master playlist");
        };
        assert_eq!(master.version, Some(7));
        assert!(master.independent_segments);
    }

    #[test]
    fn a_version_that_is_not_a_number_reads_as_absent() {
        for version in ["", "seven", "-1", "99999999999999999999"] {
            let text = format!("#EXTM3U\n#EXT-X-VERSION:{version}\n#EXT-X-ENDLIST\n");
            let Ok(Playlist::Media(media)) = read(&text) else {
                panic!("{version}")
            };
            assert_eq!(media.version, None, "{version}");
        }
    }

    #[test]
    fn comments_and_unknown_tags_are_skipped() {
        let text = "#EXTM3U\n# made by hand\n#EXT-X-FUTURE:A=1\n#EXTNOTHING\n#EXT-X-ENDLIST\n#";
        assert!(matches!(read(text), Ok(Playlist::Media(_))));
    }
}
