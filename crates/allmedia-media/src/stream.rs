//! What a stream is, without the file it is in.

use std::fmt;

use allmedia_types::{Format, Protocol};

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
    /// Codecs are read with [`VideoCodec::parse`] and [`AudioCodec::parse`],
    /// so whatever the extractor did not say, or said in words not known
    /// here, stays unknown. The format's language belongs to its audio.
    ///
    /// The container is read with [`Container::from_extension`], and only
    /// for a format that is one file ([`Protocol::Http`]). For an HLS or
    /// DASH format it is always unknown, whatever the extension says:
    /// extractors write the extension of the file the user ends up with
    /// (`mp4` for most playlists), and the pieces behind the playlist are
    /// often a transport stream. What they are is known once the playlist
    /// has been read, and whoever reads it says so with
    /// [`StreamDesc::in_container`].
    pub fn from_format(format: &Format) -> Vec<Self> {
        let container = match format.protocol {
            Protocol::Http => Container::from_extension(&format.ext),
            Protocol::Hls | Protocol::Dash => None,
        };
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

#[cfg(test)]
mod tests {
    use allmedia_types::{FormatKind, Headers};
    use url::Url;

    use super::*;

    fn format(kind: FormatKind, ext: &str, vcodec: Option<&str>, acodec: Option<&str>) -> Format {
        Format {
            id: "f".into(),
            kind,
            protocol: Protocol::Http,
            url: Url::parse("https://cdn.example.com/f").expect("url"),
            track: None,
            ext: ext.into(),
            vcodec: vcodec.map(str::to_owned),
            acodec: acodec.map(str::to_owned),
            width: None,
            height: None,
            fps: None,
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        }
    }

    #[test]
    fn a_format_with_both_gives_video_then_audio() {
        let format = format(
            FormatKind::Muxed,
            "mp4",
            Some("avc1.64001F"),
            Some("mp4a.40.2"),
        );
        assert_eq!(
            StreamDesc::from_format(&format),
            [
                StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4),
                StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4),
            ]
        );
    }

    #[test]
    fn a_format_with_one_track_gives_one_stream() {
        let video = format(FormatKind::VideoOnly, "webm", Some("vp09.00.40.08"), None);
        assert_eq!(
            StreamDesc::from_format(&video),
            [StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM)]
        );
        let audio = format(FormatKind::AudioOnly, "webm", None, Some("opus"));
        assert_eq!(
            StreamDesc::from_format(&audio),
            [StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM)]
        );
    }

    #[test]
    fn the_kind_decides_which_streams_there_are() {
        // A codec string for a track the format does not have is ignored.
        let audio = format(
            FormatKind::AudioOnly,
            "m4a",
            Some("none"),
            Some("mp4a.40.2"),
        );
        let streams = StreamDesc::from_format(&audio);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].kind(), StreamKind::Audio);
    }

    #[test]
    fn what_the_extractor_did_not_say_stays_unknown() {
        let silent = format(FormatKind::Muxed, "mp4", None, None);
        assert_eq!(
            StreamDesc::from_format(&silent),
            [
                StreamDesc::video(None).in_container(Container::Mp4),
                StreamDesc::audio(None).in_container(Container::Mp4),
            ]
        );
        let odd = format(FormatKind::Muxed, "flv", Some("vp8"), Some("ac-3"));
        let streams = StreamDesc::from_format(&odd);
        assert!(streams.iter().all(|s| !s.codec.is_known()));
        assert!(streams.iter().all(|s| s.container.is_none()));
        assert_eq!(streams[0].kind(), StreamKind::Video);
        assert_eq!(streams[1].kind(), StreamKind::Audio);
    }

    #[test]
    fn a_playlist_extension_names_no_container() {
        let mut hls = format(FormatKind::Muxed, "m3u8", Some("h264"), Some("mp4a"));
        hls.protocol = Protocol::Hls;
        let streams = StreamDesc::from_format(&hls);
        assert_eq!(streams[0].video_codec(), Some(VideoCodec::H264));
        assert_eq!(streams[1].audio_codec(), Some(AudioCodec::Aac));
        assert!(streams.iter().all(|s| s.container.is_none()));
    }

    #[test]
    fn an_hls_format_named_mp4_names_no_container() {
        // Sites' playlists are written down with the extension of the file
        // the user ends up with; the pieces may well be a transport stream.
        let mut hls = format(
            FormatKind::Muxed,
            "mp4",
            Some("avc1.64001F"),
            Some("mp4a.40.2"),
        );
        hls.protocol = Protocol::Hls;
        assert_eq!(
            StreamDesc::from_format(&hls),
            [
                StreamDesc::video(VideoCodec::H264),
                StreamDesc::audio(AudioCodec::Aac),
            ]
        );
    }

    #[test]
    fn a_dash_format_named_mp4_names_no_container() {
        let mut video = format(FormatKind::VideoOnly, "mp4", Some("avc1.4d401f"), None);
        video.protocol = Protocol::Dash;
        assert_eq!(
            StreamDesc::from_format(&video),
            [StreamDesc::video(VideoCodec::H264)]
        );
        let mut audio = format(FormatKind::AudioOnly, "m4a", None, Some("mp4a.40.2"));
        audio.protocol = Protocol::Dash;
        assert_eq!(
            StreamDesc::from_format(&audio),
            [StreamDesc::audio(AudioCodec::Aac)]
        );
    }

    #[test]
    fn the_language_goes_to_the_audio() {
        let mut both = format(FormatKind::Muxed, "mp4", Some("h265"), Some("aac"));
        both.language = Some("pt-BR".into());
        let streams = StreamDesc::from_format(&both);
        assert_eq!(streams[0].language, None);
        assert_eq!(streams[1].language.as_deref(), Some("pt-BR"));
    }

    #[test]
    fn typed_getters_answer_only_for_their_kind() {
        let video = StreamDesc::video(VideoCodec::Av1);
        assert_eq!(video.kind(), StreamKind::Video);
        assert_eq!(video.video_codec(), Some(VideoCodec::Av1));
        assert_eq!(video.audio_codec(), None);
        assert_eq!(video.subtitle_format(), None);

        let text = StreamDesc::subtitle(SubtitleFormat::WebVtt).with_language("en");
        assert_eq!(text.kind(), StreamKind::Subtitle);
        assert_eq!(text.subtitle_format(), Some(SubtitleFormat::WebVtt));
        assert_eq!(text.video_codec(), None);
        assert_eq!(text.language.as_deref(), Some("en"));

        assert_eq!(StreamDesc::audio(None).audio_codec(), None);
        assert!(!StreamDesc::audio(None).codec.is_known());
        assert!(StreamDesc::new(AudioCodec::Flac).codec.is_known());
    }

    #[test]
    fn streams_read_as_words() {
        let show = |s: StreamDesc| s.to_string();
        assert_eq!(show(StreamDesc::video(VideoCodec::H264)), "H.264");
        assert_eq!(
            show(StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM)),
            "Opus (WebM)"
        );
        assert_eq!(show(StreamDesc::video(None)), "unknown video");
        assert_eq!(
            show(StreamDesc::audio(None).in_container(Container::Ts)),
            "unknown audio (MPEG-TS)"
        );
        assert_eq!(
            show(StreamDesc::subtitle(SubtitleFormat::Srt)),
            "SubRip subtitles"
        );
        assert_eq!(show(StreamDesc::subtitle(None)), "unknown subtitles");
    }
}
