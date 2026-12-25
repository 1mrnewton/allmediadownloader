//! The line-by-line reader that turns a playlist's text into typed data.
//!
//! One pass over the lines. A tag either applies to the whole playlist, or
//! is held until the link it describes comes along.

use std::collections::HashSet;
use std::sync::Arc;

use url::Url;

use crate::attributes::{AttributeList, Resolution, decimal_float, decimal_integer};
use crate::error::HlsError;
use crate::key::{Key, Protection, read_key};
use crate::master::{IFrameVariant, MasterPlaylist, MediaType, Rendition, Variant};
use crate::media::{ByteRange, Map, MediaPlaylist, PlaylistType, Segment};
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

/// The tags that describe the next segment, held until its link comes.
#[derive(Default)]
struct OpenSegment {
    /// `EXTINF`: the line it is on, the duration and the title.
    extinf: Option<(usize, f64, Option<String>)>,
    /// `EXT-X-BYTERANGE`: the line it is on, the length, and the offset if
    /// one is written.
    byte_range: Option<(usize, u64, Option<u64>)>,
    discontinuity: bool,
    program_date_time: Option<String>,
}

/// Reads `length[@offset]`, the form of every byte range in a playlist.
fn length_and_offset(text: &str) -> Option<(u64, Option<u64>)> {
    match text.split_once('@') {
        Some((length, offset)) => Some((
            decimal_integer(length.trim())?,
            Some(decimal_integer(offset.trim())?),
        )),
        None => Some((decimal_integer(text.trim())?, None)),
    }
}

/// `EXT-X-TARGETDURATION`: whole seconds. A fraction, which the format does
/// not allow, is rounded up.
fn whole_seconds(text: &str) -> Option<u64> {
    let text = text.trim_end();
    decimal_integer(text).or_else(|| {
        let seconds = decimal_float(text)
            .filter(|seconds| *seconds >= 0.0)?
            .ceil();
        // The cast cannot wrap: a float too large for 64 bits is refused.
        (seconds < 18_000_000_000_000_000_000.0).then_some(seconds as u64)
    })
}

/// The number of a sequence tag. Segment numbers and default IVs are
/// counted from it, so it has to be readable.
fn sequence_number(line: usize, tag: &'static str, text: &str) -> Result<u64, HlsError> {
    decimal_integer(text.trim_end()).ok_or(HlsError::InvalidTag {
        line,
        tag,
        reason: "not a whole number that fits 64 bits",
    })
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

    target_duration: Option<u64>,
    /// `EXT-X-MEDIA-SEQUENCE` and the line it is on.
    media_sequence: (usize, u64),
    /// `EXT-X-DISCONTINUITY-SEQUENCE` and the line it is on.
    discontinuity_sequence: (usize, u64),
    playlist_type: Option<PlaylistType>,
    ended: bool,
    i_frames_only: bool,
    segments: Vec<Segment>,
    /// The files some segment so far is a byte range of.
    ranged_files: HashSet<Url>,
    open_segment: OpenSegment,
    /// The `EXT-X-MAP` in force: it applies to every segment after it,
    /// until the next one.
    map: Option<Arc<Map>>,
    /// The keys in force, at most one for each key format.
    keys: Vec<Arc<Key>>,
    /// The strongest protection any `EXT-X-KEY` has shown so far.
    protection: Protection,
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
            target_duration: None,
            media_sequence: (0, 0),
            discontinuity_sequence: (0, 0),
            playlist_type: None,
            ended: false,
            i_frames_only: false,
            segments: Vec::new(),
            ranged_files: HashSet::new(),
            open_segment: OpenSegment::default(),
            map: None,
            keys: Vec::new(),
            protection: Protection::Clear,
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
            "EXT-X-I-FRAME-STREAM-INF" => self.iframe_stream_inf(value)?,
            "EXT-X-MEDIA" => self.media(line, value)?,
            "EXT-X-SESSION-KEY" => self.session_key(line, value)?,
            "EXTINF" => self.extinf(line, value)?,
            "EXT-X-BYTERANGE" => {
                let (length, offset) = length_and_offset(value).ok_or(HlsError::InvalidTag {
                    line,
                    tag: "EXT-X-BYTERANGE",
                    reason: "expected length[@offset] in whole numbers",
                })?;
                self.open_segment.byte_range = Some((line, length, offset));
            }
            "EXT-X-DISCONTINUITY" => self.open_segment.discontinuity = true,
            "EXT-X-MAP" => self.map(line, value)?,
            "EXT-X-KEY" => self.key(line, value)?,
            "EXT-X-PROGRAM-DATE-TIME" => {
                let stamp = value.trim_end();
                self.open_segment.program_date_time = (!stamp.is_empty()).then(|| stamp.to_owned());
            }
            "EXT-X-TARGETDURATION" => self.target_duration = whole_seconds(value),
            "EXT-X-MEDIA-SEQUENCE" => {
                self.media_sequence = (line, sequence_number(line, "EXT-X-MEDIA-SEQUENCE", value)?);
            }
            "EXT-X-DISCONTINUITY-SEQUENCE" => {
                self.discontinuity_sequence = (
                    line,
                    sequence_number(line, "EXT-X-DISCONTINUITY-SEQUENCE", value)?,
                );
            }
            "EXT-X-PLAYLIST-TYPE" => {
                self.playlist_type = match value.trim_end() {
                    "VOD" => Some(PlaylistType::Vod),
                    "EVENT" => Some(PlaylistType::Event),
                    _ => None,
                };
            }
            "EXT-X-ENDLIST" => self.ended = true,
            "EXT-X-I-FRAMES-ONLY" => self.i_frames_only = true,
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
        if self.kind == Some(Kind::Master) {
            return Err(HlsError::UnexpectedUri { line });
        }
        self.segment(line, link)
    }

    fn extinf(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        // `duration,title`. The comma is required and often forgotten.
        let (duration, title) = value.split_once(',').unwrap_or((value, ""));
        let duration = decimal_float(duration.trim()).filter(|seconds| *seconds >= 0.0);
        let duration = duration.ok_or(HlsError::InvalidTag {
            line,
            tag: "EXTINF",
            reason: "the duration is not a number of seconds",
        })?;
        let title = title.trim();
        self.open_segment.extinf = Some((
            line,
            duration,
            (!title.is_empty()).then(|| title.to_owned()),
        ));
        Ok(())
    }

    fn map(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        const TAG: &str = "EXT-X-MAP";
        let invalid = |reason| HlsError::InvalidTag {
            line,
            tag: TAG,
            reason,
        };
        let attributes = AttributeList::parse(value);
        let link = attributes.text("URI").filter(|link| !link.is_empty());
        let uri = self.resolve(link.ok_or_else(|| invalid("URI is missing"))?, line)?;
        let byte_range = match attributes.text("BYTERANGE") {
            None => None,
            Some(text) => {
                let (length, offset) = length_and_offset(text)
                    .ok_or_else(|| invalid("BYTERANGE is not length[@offset] in whole numbers"))?;
                // A map has no segment before it to carry on from.
                let offset = offset.unwrap_or(0);
                if offset.checked_add(length).is_none() {
                    return Err(invalid("the range ends past what 64 bits can count"));
                }
                Some(ByteRange { length, offset })
            }
        };
        let map = Map {
            uri,
            byte_range,
            // A key applies to the sections declared after it, just as it
            // applies to the segments after it.
            keys: self.keys.clone(),
        };
        // A segment whose key has no IV uses its sequence number. A section
        // has no number, so the format requires the IV to be written
        // (RFC 8216, section 4.3.2.5). Any IV made up here would decrypt the
        // first block of the section to the wrong bytes.
        if map.protection() == Protection::Aes128 && map.aes128().is_none() {
            return Err(invalid("the AES-128 key that applies to it has no IV"));
        }
        self.map = Some(Arc::new(map));
        Ok(())
    }

    fn key(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        const TAG: &str = "EXT-X-KEY";
        let attributes = AttributeList::parse(value);
        let Some(key) = read_key(&attributes, self.base, line, TAG)? else {
            // `METHOD=NONE`: the segments from here on are not encrypted.
            self.keys.clear();
            return Ok(());
        };
        let found = std::mem::replace(&mut self.protection, Protection::Clear);
        self.protection = found.or(key.protection());

        // A key takes the place of the one before it in the same key
        // format. Keys in other formats stay: they are the same key, served
        // for other systems.
        self.keys.retain(|held| held.key_format != key.key_format);
        if self.keys.len() >= Limits::MAX_KEYS_PER_SEGMENT {
            return Err(HlsError::InvalidTag {
                line,
                tag: TAG,
                reason: "too many key formats apply at once",
            });
        }
        self.keys.push(Arc::new(key));
        Ok(())
    }

    /// A link in a media playlist: the segment its `EXTINF` announced.
    fn segment(&mut self, line: usize, link: &str) -> Result<(), HlsError> {
        let Some((_, duration, title)) = self.open_segment.extinf.take() else {
            return Err(HlsError::UnexpectedUri { line });
        };
        if self.segments.len() >= self.limits.max_segments {
            return Err(HlsError::TooManySegments {
                limit: self.limits.max_segments,
            });
        }
        let open = std::mem::take(&mut self.open_segment);
        let uri = self.resolve(link, line)?;

        let byte_range = match open.byte_range {
            None => None,
            Some((range_line, length, offset)) => {
                let offset = match offset {
                    Some(offset) => offset,
                    None => self.carried_offset(&uri).ok_or(HlsError::InvalidTag {
                        line: range_line,
                        tag: "EXT-X-BYTERANGE",
                        reason: "no offset, and the last range of the same file is not the segment before",
                    })?,
                };
                if offset.checked_add(length).is_none() {
                    return Err(HlsError::InvalidTag {
                        line: range_line,
                        tag: "EXT-X-BYTERANGE",
                        reason: "the range ends past what 64 bits can count",
                    });
                }
                if !self.ranged_files.contains(&uri) {
                    self.ranged_files.insert(uri.clone());
                }
                Some(ByteRange { length, offset })
            }
        };

        self.segments.push(Segment {
            // Numbered in `finish`, once the whole playlist has been read.
            sequence: 0,
            discontinuity_sequence: 0,
            uri,
            duration,
            title,
            byte_range,
            discontinuity: open.discontinuity,
            program_date_time: open.program_date_time,
            map: self.map.clone(),
            keys: self.keys.clone(),
        });
        Ok(())
    }

    /// Where a byte range of `file` begins when its tag writes no offset.
    ///
    /// Right after the segment before, when that is a range of the same
    /// file. At byte 0, when no segment so far is a range of that file: the
    /// format does not allow it, and it can only mean the top. `None` when
    /// an earlier segment is a range of the file and the one just before is
    /// not: carrying on from that earlier range and starting at the top are
    /// both guesses, and a wrong one is a segment of the wrong bytes.
    fn carried_offset(&self, file: &Url) -> Option<u64> {
        let before = self.segments.last().filter(|before| before.uri == *file);
        match before.and_then(|before| before.byte_range) {
            Some(range) => Some(range.end()),
            None if self.ranged_files.contains(file) => None,
            None => Some(0),
        }
    }

    /// Gives every segment its sequence numbers. Done last, because a
    /// sloppy playlist may state where the numbers start after its first
    /// segment.
    fn number_segments(&mut self) -> Result<(), HlsError> {
        let (sequence_line, first) = self.media_sequence;
        let (discontinuity_line, mut discontinuities) = self.discontinuity_sequence;
        for (index, segment) in self.segments.iter_mut().enumerate() {
            let index = u64::try_from(index).unwrap_or(u64::MAX);
            segment.sequence = first.checked_add(index).ok_or(HlsError::InvalidTag {
                line: sequence_line,
                tag: "EXT-X-MEDIA-SEQUENCE",
                reason: "the sequence numbers run past what 64 bits can count",
            })?;
            if segment.discontinuity {
                discontinuities = discontinuities.checked_add(1).ok_or(HlsError::InvalidTag {
                    line: discontinuity_line,
                    tag: "EXT-X-DISCONTINUITY-SEQUENCE",
                    reason: "the sequence numbers run past what 64 bits can count",
                })?;
            }
            segment.discontinuity_sequence = discontinuities;
        }
        Ok(())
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

    fn iframe_stream_inf(&mut self, value: &str) -> Result<(), HlsError> {
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        // Key frames for scrubbing: no download depends on them. An entry
        // with no link, or one that cannot be resolved, is left out.
        let link = attributes.text("URI").filter(|link| !link.is_empty());
        let Some(uri) = link.and_then(|link| self.base.join(link).ok()) else {
            return Ok(());
        };
        self.iframe_variants.push(IFrameVariant {
            uri,
            bandwidth: attributes.integer("BANDWIDTH"),
            average_bandwidth: attributes.integer("AVERAGE-BANDWIDTH"),
            resolution: attributes.resolution("RESOLUTION"),
            codecs: codecs(&attributes),
            video: named(&attributes, "VIDEO"),
        });
        Ok(())
    }

    fn media(&mut self, line: usize, value: &str) -> Result<(), HlsError> {
        self.count_entry()?;
        let attributes = AttributeList::parse(value);
        // A rendition is found by its kind and its group. One that lacks
        // either belongs to no variant, so it is left out and the rest of
        // the playlist is read.
        let (Some(kind), Some(group_id)) =
            (named(&attributes, "TYPE"), named(&attributes, "GROUP-ID"))
        else {
            return Ok(());
        };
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
        // A session key announces what the media playlists will ask for;
        // nothing is decrypted with it, and each media playlist states its
        // keys again. One that cannot be read is left out, and so is
        // `METHOD=NONE`, which has no place here and is no key.
        if let Ok(Some(key)) = read_key(&attributes, self.base, line, "EXT-X-SESSION-KEY") {
            self.session_keys.push(key);
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Playlist, HlsError> {
        if let Some((line, _)) = self.open_variant {
            return Err(HlsError::MissingUri {
                line,
                tag: "EXT-X-STREAM-INF",
            });
        }
        if let Some((line, ..)) = self.open_segment.extinf {
            return Err(HlsError::MissingUri {
                line,
                tag: "EXTINF",
            });
        }
        self.number_segments()?;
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
                target_duration: self.target_duration,
                media_sequence: self.media_sequence.1,
                discontinuity_sequence: self.discontinuity_sequence.1,
                playlist_type: self.playlist_type,
                ended: self.ended,
                i_frames_only: self.i_frames_only,
                independent_segments: self.independent_segments,
                segments: self.segments,
                protection: self.protection,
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
