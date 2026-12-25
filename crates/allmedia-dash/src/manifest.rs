//! What a manifest holds: periods, in them sets of interchangeable streams,
//! in them the single encodings.

use std::fmt;
use std::time::Duration;

use crate::addressing::{Addressing, Segments};
use crate::error::DashError;
use crate::protection::Protection;

/// A parsed manifest.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Manifest {
    /// `type="dynamic"`: the stream is live, or was when the manifest was
    /// made. The manifest must be loaded again for more.
    pub live: bool,
    /// `mediaPresentationDuration`: how long the whole presentation is.
    pub duration: Option<Duration>,
    /// `minimumUpdatePeriod`: how long to wait at least before a live
    /// manifest is loaded again.
    pub minimum_update_period: Option<Duration>,
    /// `timeShiftBufferDepth`: how far back a live stream can be fetched.
    pub time_shift_buffer_depth: Option<Duration>,
    /// `availabilityStartTime`, as written: the moment a live stream's
    /// first period counts from.
    pub availability_start_time: Option<String>,
    /// The periods, in the order they play. There is at least one.
    pub periods: Vec<Period>,
    /// What stands above the adaptation sets.
    pub(crate) outer_protection: Protection,
}

impl Manifest {
    /// True for a live stream: see [`Manifest::live`].
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// DRM when any part of the manifest is protected, else clear.
    ///
    /// A manifest may protect some encodings and leave others clear.
    /// [`Representation::protection`] has the answer for one of them.
    pub fn protection(&self) -> Protection {
        let sets = self
            .periods
            .iter()
            .flat_map(|period| &period.adaptation_sets);
        sets.fold(self.outer_protection.clone(), |found, set| {
            found.or(set.protection())
        })
    }
}

/// A stretch of the presentation. A stream with inserted advertisements has
/// one for each part.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Period {
    /// `id`, when given.
    pub id: Option<String>,
    /// When it starts, counted from the start of the presentation: as
    /// written, or the end of the period before. `None` when neither is
    /// known.
    pub start: Option<Duration>,
    /// How long it is: as written, or up to the next period or the end of
    /// the presentation. `None` when it has no known end, as the last
    /// period of a live stream.
    pub duration: Option<Duration>,
    /// The streams that play in it.
    pub adaptation_sets: Vec<AdaptationSet>,
}

/// What kind of media a stream is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContentType {
    /// Pictures, with or without sound beside them.
    Video,
    /// Sound.
    Audio,
    /// Subtitles or captions.
    Text,
    /// Still pictures, such as the preview images of a seek bar.
    Image,
    /// Anything else, as written.
    Other(String),
}

impl ContentType {
    pub(crate) fn from_text(text: &str) -> Self {
        match text.to_ascii_lowercase().as_str() {
            "video" => Self::Video,
            "audio" => Self::Audio,
            "text" => Self::Text,
            "image" => Self::Image,
            _ => Self::Other(text.to_owned()),
        }
    }
}

impl fmt::Display for ContentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Text => "text",
            Self::Image => "image",
            Self::Other(text) => text,
        })
    }
}

/// Encodings of the same content, to choose one from.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AdaptationSet {
    /// `id`, when given.
    pub id: Option<String>,
    /// What the set holds: `contentType`, or what its MIME type and codecs
    /// say, or those of its first encoding.
    pub content_type: Option<ContentType>,
    /// `lang`, as written.
    pub language: Option<String>,
    /// The values of its `Role` elements in the DASH role scheme: `main`,
    /// `dub`, `commentary`, `subtitle` and so on.
    pub roles: Vec<String>,
    /// The first `Label`: a name to show to people.
    pub label: Option<String>,
    /// The set holds only key frames, for seeking and fast forward. It is
    /// not for ordinary playback.
    pub trick_mode: bool,
    /// The encodings.
    pub representations: Vec<Representation>,
    /// What applies to the set as a whole.
    pub(crate) own_protection: Protection,
}

impl AdaptationSet {
    /// DRM when the set or any encoding in it is protected, else clear.
    pub fn protection(&self) -> Protection {
        self.representations
            .iter()
            .fold(self.own_protection.clone(), |found, representation| {
                found.or(representation.protection.clone())
            })
    }
}

/// A frame rate as a fraction: `30000/1001` is the 29.97 of television.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameRate {
    /// Frames.
    pub numerator: u32,
    /// In this many seconds. Never 0 in a parsed manifest.
    pub denominator: u32,
}

impl FrameRate {
    /// Frames in a second.
    pub fn as_f64(self) -> f64 {
        f64::from(self.numerator) / f64::from(self.denominator)
    }

    /// Reads `30` or `30000/1001`.
    pub(crate) fn from_text(text: &str) -> Option<Self> {
        let (numerator, denominator) = text.split_once('/').unwrap_or((text, "1"));
        let rate = Self {
            numerator: numerator.trim().parse().ok()?,
            denominator: denominator.trim().parse().ok()?,
        };
        (rate.numerator != 0 && rate.denominator != 0).then_some(rate)
    }
}

/// The rate with up to three decimals: `25`, `29.97`.
impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = format!("{:.3}", self.as_f64());
        f.write_str(text.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// One encoding of a stream: a quality to download.
///
/// What it does not say itself is filled in from the adaptation set around
/// it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Representation {
    /// `id`. Every well-formed manifest has it.
    pub id: Option<String>,
    /// `bandwidth`: bits in a second.
    pub bandwidth: Option<u64>,
    /// What it holds.
    pub content_type: Option<ContentType>,
    /// `mimeType`, as written.
    pub mime_type: Option<String>,
    /// `codecs`, one entry for each: `avc1.64001f`, `mp4a.40.2`.
    pub codecs: Vec<String>,
    /// Width in pixels.
    pub width: Option<u32>,
    /// Height in pixels.
    pub height: Option<u32>,
    /// `frameRate`.
    pub frame_rate: Option<FrameRate>,
    /// `audioSamplingRate`: samples in a second.
    pub audio_sampling_rate: Option<u32>,
    /// How many audio channels, from `AudioChannelConfiguration`. 6 stands
    /// for 5.1.
    pub channels: Option<u32>,
    /// The size of the file in bytes, where a site writes it beside the
    /// link. DASH itself has no place for it.
    pub content_length: Option<u64>,
    /// `dependencyId`: the ids of encodings this one adds to. When there are
    /// any, it cannot be played alone.
    pub depends_on: Vec<String>,
    /// What applies to this encoding, from the set around it or its own.
    /// Under DRM nothing playable can be made of its bytes.
    pub protection: Protection,
    /// Where its bytes are.
    pub addressing: Addressing,
}

impl Representation {
    /// What to fetch for this encoding, in order: first
    /// [`Segments::initialization`], if there is one, then each segment.
    /// Written one after the other they make up the file.
    ///
    /// The links are made as the list is read. How many there are was
    /// counted when the manifest was parsed, against
    /// [`Limits::max_segments`].
    ///
    /// For [`Addressing::SegmentBase`] this is the whole file in one piece.
    /// [`SegmentBase::segments`] cuts it up, once the index in it is read.
    ///
    /// # Errors
    ///
    /// [`DashError::UnknownEnd`] when the number of segments depends on the
    /// end of a period that has none. That is usual for a live stream.
    ///
    /// [`Limits::max_segments`]: crate::Limits::max_segments
    /// [`SegmentBase::segments`]: crate::SegmentBase::segments
    pub fn segments(&self) -> Result<Segments<'_>, DashError> {
        self.addressing.segments()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rates() {
        let read = |text: &str| FrameRate::from_text(text).map(|rate| rate.to_string());
        assert_eq!(read("30").as_deref(), Some("30"));
        assert_eq!(read("30000/1001").as_deref(), Some("29.97"));
        assert_eq!(read("24000/1001").as_deref(), Some("23.976"));
        assert_eq!(read("15360/512").as_deref(), Some("30"));
        assert_eq!(read("100").as_deref(), Some("100"));
        for text in ["", "0", "30/0", "0/1", "fast", "30/", "-30", "1/2/3"] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }
}
