//! What a stream is, without the file it is in.

use std::fmt;

use allmedia_types::Format;

use crate::{AudioCodec, Container, SubtitleFormat, VideoCodec};

/// The kind of a stream: picture, sound or text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

/// How a stream is coded.
///
/// The kind is always known; the codec inside it may not be. Many sites do
/// not say which codec a file holds, and that stays `None` here: a backend
/// decides for itself what it does with a stream it cannot name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    Video(Option<VideoCodec>),
    Audio(Option<AudioCodec>),
    Subtitle(Option<SubtitleFormat>),
}

impl Codec {
    pub fn kind(self) -> StreamKind {
        match self {
            Self::Video(_) => StreamKind::Video,
            Self::Audio(_) => StreamKind::Audio,
            Self::Subtitle(_) => StreamKind::Subtitle,
        }
    }

    /// Whether the codec itself is named, not only the kind.
    pub fn is_known(self) -> bool {
        match self {
            Self::Video(codec) => codec.is_some(),
            Self::Audio(codec) => codec.is_some(),
            Self::Subtitle(format) => format.is_some(),
        }
    }
}

impl From<VideoCodec> for Codec {
    fn from(codec: VideoCodec) -> Self {
        Self::Video(Some(codec))
    }
}

impl From<AudioCodec> for Codec {
    fn from(codec: AudioCodec) -> Self {
        Self::Audio(Some(codec))
    }
}

impl From<SubtitleFormat> for Codec {
    fn from(format: SubtitleFormat) -> Self {
        Self::Subtitle(Some(format))
    }
}

/// The codec's name, or the kind with "unknown" when it has none:
/// `H.264`, `Opus`, `unknown video`.
impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Video(Some(codec)) => codec.fmt(f),
            Self::Audio(Some(codec)) => codec.fmt(f),
            Self::Subtitle(Some(format)) => write!(f, "{format} subtitles"),
            Self::Video(None) => f.write_str("unknown video"),
            Self::Audio(None) => f.write_str("unknown audio"),
            Self::Subtitle(None) => f.write_str("unknown subtitles"),
        }
    }
}

/// One stream of an input or an output: what it is, never where it is.
///
/// This is what a backend's `supports()` answers from, so it holds nothing
/// that needs the file. Build one with [`StreamDesc::video`],
/// [`StreamDesc::audio`] or [`StreamDesc::subtitle`], then add what else is
/// known:
///
/// ```
/// use allmedia_media::{AudioCodec, Container, StreamDesc};
///
/// let audio = StreamDesc::audio(AudioCodec::Opus)
///     .in_container(Container::WebM)
///     .with_language("en");
/// assert_eq!(audio.audio_codec(), Some(AudioCodec::Opus));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StreamDesc {
    pub codec: Codec,
    /// The container the stream sits in now, if known. A backend needs it to
    /// say whether it can read the stream at all: the same H.264 is one job
    /// in MP4 and another in a transport stream.
    pub container: Option<Container>,
    /// Language as a BCP 47 tag (`en`, `pt-BR`), if known. Written into the
    /// output so players can label the track.
    pub language: Option<String>,
}

impl StreamDesc {
    pub fn new(codec: impl Into<Codec>) -> Self {
        Self {
            codec: codec.into(),
            container: None,
            language: None,
        }
    }

    /// A video stream; pass `None` when the codec is not known.
    pub fn video(codec: impl Into<Option<VideoCodec>>) -> Self {
        Self::new(Codec::Video(codec.into()))
    }

    /// An audio stream; pass `None` when the codec is not known.
    pub fn audio(codec: impl Into<Option<AudioCodec>>) -> Self {
        Self::new(Codec::Audio(codec.into()))
    }

    /// A subtitle stream; pass `None` when the format is not known.
    pub fn subtitle(format: impl Into<Option<SubtitleFormat>>) -> Self {
        Self::new(Codec::Subtitle(format.into()))
    }

    /// Says which container the stream sits in now.
    pub fn in_container(mut self, container: impl Into<Option<Container>>) -> Self {
        self.container = container.into();
        self
    }

    /// Says which language the stream is in, as a BCP 47 tag.
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    pub fn kind(&self) -> StreamKind {
        self.codec.kind()
    }

    /// The video codec, if this is a video stream whose codec is known.
    pub fn video_codec(&self) -> Option<VideoCodec> {
        match self.codec {
            Codec::Video(codec) => codec,
            _ => None,
        }
    }

    /// The audio codec, if this is an audio stream whose codec is known.
    pub fn audio_codec(&self) -> Option<AudioCodec> {
        match self.codec {
            Codec::Audio(codec) => codec,
            _ => None,
        }
    }

    /// The subtitle format, if this is a subtitle stream whose format is known.
    pub fn subtitle_format(&self) -> Option<SubtitleFormat> {
        match self.codec {
            Codec::Subtitle(format) => format,
            _ => None,
        }
    }

    /// The streams a format from an extractor holds: one for a video-only or
    /// audio-only format, video then audio for a format with both.
    ///
    /// Codecs are read with [`VideoCodec::parse`] and [`AudioCodec::parse`]
    /// and the container with [`Container::from_extension`], so whatever the
    /// extractor did not say, or said in words not known here, stays
    /// unknown. The container of an HLS or DASH format is unknown for that
    /// reason: its extension names the playlist, not the pieces. The
    /// format's language belongs to its audio.
    pub fn from_format(format: &Format) -> Vec<Self> {
        let container = Container::from_extension(&format.ext);
        let mut streams = Vec::with_capacity(2);
        if format.kind.has_video() {
            let codec = format.vcodec.as_deref().and_then(VideoCodec::parse);
            streams.push(Self::video(codec).in_container(container));
        }
        if format.kind.has_audio() {
            let codec = format.acodec.as_deref().and_then(AudioCodec::parse);
            let mut audio = Self::audio(codec).in_container(container);
            audio.language.clone_from(&format.language);
            streams.push(audio);
        }
        streams
    }
}

/// The codec, then the container in brackets when it is known: `H.264 (MP4)`.
impl fmt::Display for StreamDesc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.codec.fmt(f)?;
        match self.container {
            Some(container) => write!(f, " ({container})"),
            None => Ok(()),
        }
    }
}
