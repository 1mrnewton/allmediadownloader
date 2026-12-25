//! What an operation works on: the files it reads and writes, and the
//! choices that go with them.

use std::{fmt, path::PathBuf};

use allmedia_types::Format;

use crate::{AudioCodec, Container, StreamDesc, SubtitleFormat};

/// A file to read, and the streams in it as far as they are known.
///
/// The streams come from whoever made the file, usually an extractor's
/// [`Format`]. Nothing here opens the file to check them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub path: PathBuf,
    pub streams: Vec<StreamDesc>,
}

impl Input {
    pub fn new(path: impl Into<PathBuf>, streams: Vec<StreamDesc>) -> Self {
        Self {
            path: path.into(),
            streams,
        }
    }

    /// The file a format was downloaded to; see [`StreamDesc::from_format`]
    /// for how its streams are read. For an HLS or DASH format that leaves
    /// the container unknown: the file is whatever the join wrote, and the
    /// caller who ran the join says so on each stream with
    /// [`StreamDesc::in_container`].
    pub fn from_format(path: impl Into<PathBuf>, format: &Format) -> Self {
        Self::new(path, StreamDesc::from_format(format))
    }
}

/// The file to write, and the container to write it as.
///
/// The container is stated, never taken from the path: a download in
/// progress may be named `clip.mp4.amdpart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub path: PathBuf,
    pub container: Container,
}

impl Output {
    pub fn new(path: impl Into<PathBuf>, container: Container) -> Self {
        Self {
            path: path.into(),
            container,
        }
    }

    /// An output whose container is the one its extension stands for, or
    /// `None` when the extension names no container.
    pub fn from_path(path: impl Into<PathBuf>) -> Option<Self> {
        let path = path.into();
        let container = Container::from_path(&path)?;
        Some(Self { path, container })
    }
}

/// What to convert audio to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioTarget {
    pub codec: AudioCodec,
    /// Bitrate in kbit/s; `None` leaves the choice to the backend.
    pub bitrate_kbps: Option<u32>,
}

impl AudioTarget {
    pub fn new(codec: AudioCodec) -> Self {
        Self {
            codec,
            bitrate_kbps: None,
        }
    }

    pub fn at_kbps(mut self, bitrate_kbps: u32) -> Self {
        self.bitrate_kbps = Some(bitrate_kbps);
        self
    }
}

/// `MP3`, or `MP3 at 192 kbit/s`.
impl fmt::Display for AudioTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.codec.fmt(f)?;
        match self.bitrate_kbps {
            Some(kbps) => write!(f, " at {kbps} kbit/s"),
            None => Ok(()),
        }
    }
}

/// A subtitle file to put into a merged file.
///
/// Build it with [`SubtitleInput::new`] and set the language after, so a
/// field added later does not break callers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubtitleInput {
    pub path: PathBuf,
    /// `None` when the file's format is not one named here.
    pub format: Option<SubtitleFormat>,
    /// Language as a BCP 47 tag (`en`, `pt-BR`), if known.
    pub language: Option<String>,
}

impl SubtitleInput {
    pub fn new(path: impl Into<PathBuf>, format: impl Into<Option<SubtitleFormat>>) -> Self {
        Self {
            path: path.into(),
            format: format.into(),
            language: None,
        }
    }

    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    /// The file as a stream description.
    pub fn stream(&self) -> StreamDesc {
        let mut stream = StreamDesc::subtitle(self.format);
        stream.language.clone_from(&self.language);
        stream
    }
}

/// Words to write into a file so players and libraries can show them.
///
/// Every field is optional; a backend writes what is set and leaves the
/// rest of the file's tags alone. Start from `Tags::default()` and set
/// fields, so a field added later does not break callers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Tags {
    pub title: Option<String>,
    /// The uploader, channel or performer.
    pub artist: Option<String>,
    pub album: Option<String>,
    /// When the media was published, as ISO 8601: a year (`2024`) or a
    /// full date (`2024-05-17`).
    pub date: Option<String>,
    /// Free text, usually the description or the page it came from.
    pub comment: Option<String>,
}

impl Tags {
    /// True when no field is set.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[cfg(test)]
mod tests {
    use allmedia_types::{FormatKind, Headers, Protocol};
    use url::Url;

    use super::*;
    use crate::VideoCodec;

    #[test]
    fn an_input_takes_its_streams_from_a_format() {
        let format = Format {
            id: "22".into(),
            kind: FormatKind::Muxed,
            protocol: Protocol::Http,
            url: Url::parse("https://cdn.example.com/22.mp4").expect("url"),
            track: None,
            ext: "mp4".into(),
            vcodec: Some("avc1.64001F".into()),
            acodec: Some("mp4a.40.2".into()),
            width: None,
            height: None,
            fps: None,
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        };
        let input = Input::from_format("/tmp/22.mp4", &format);
        assert_eq!(input.path, PathBuf::from("/tmp/22.mp4"));
        assert_eq!(
            input.streams,
            [
                StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4),
                StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4),
            ]
        );
    }

    #[test]
    fn an_output_can_take_its_container_from_its_name() {
        let out = Output::from_path("/tmp/clip.webm").expect("webm is a container");
        assert_eq!(out, Output::new("/tmp/clip.webm", Container::WebM));
        assert_eq!(Output::from_path("/tmp/clip.mp4.amdpart"), None);
        assert_eq!(Output::from_path("/tmp/clip"), None);
    }

    #[test]
    fn an_audio_target_reads_as_words() {
        let target = AudioTarget::new(AudioCodec::Mp3);
        assert_eq!(target.bitrate_kbps, None);
        assert_eq!(target.to_string(), "MP3");
        assert_eq!(target.at_kbps(192).to_string(), "MP3 at 192 kbit/s");
    }

    #[test]
    fn a_subtitle_input_describes_itself_as_a_stream() {
        let subtitle =
            SubtitleInput::new("/tmp/clip.en.vtt", SubtitleFormat::WebVtt).with_language("en");
        assert_eq!(
            subtitle.stream(),
            StreamDesc::subtitle(SubtitleFormat::WebVtt).with_language("en")
        );
        let unknown = SubtitleInput::new("/tmp/clip.srv3", None);
        assert_eq!(unknown.stream(), StreamDesc::subtitle(None));
    }

    #[test]
    fn tags_start_empty() {
        assert!(Tags::default().is_empty());
        let tags = Tags {
            date: Some("2024-05-17".into()),
            ..Tags::default()
        };
        assert!(!tags.is_empty());
    }
}
