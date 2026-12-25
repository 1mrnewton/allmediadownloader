//! What a file is, as far as reading it goes.

use std::fmt;

use allmedia_media::Container;

/// A family of files ffmpeg reads with one demuxer.
///
/// MP4 and M4A are one family, and so are WebM and Matroska: they differ in
/// what may be in them, not in how they are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Mp4,
    Matroska,
    Mp3,
    Ogg,
    Ts,
    Aac,
    /// Flash video. It has no name among the pipeline's containers, but
    /// some sites still serve it, as a file whose container is "not known".
    Flv,
}

impl Kind {
    /// The family a container belongs to; `None` for a container added to
    /// the pipeline after this was written.
    pub(crate) fn of(container: Container) -> Option<Self> {
        Some(match container {
            Container::Mp4 | Container::M4a => Self::Mp4,
            Container::WebM | Container::Mkv => Self::Matroska,
            Container::Mp3 => Self::Mp3,
            Container::Ogg => Self::Ogg,
            Container::Ts => Self::Ts,
            Container::Aac => Self::Aac,
            _ => return None,
        })
    }

    /// ffmpeg's name for the demuxer.
    pub(crate) fn demuxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Matroska => "matroska",
            Self::Mp3 => "mp3",
            Self::Ogg => "ogg",
            Self::Ts => "mpegts",
            Self::Aac => "aac",
            Self::Flv => "flv",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Mp4 => "MP4",
            Self::Matroska => "Matroska or WebM",
            Self::Mp3 => "MP3",
            Self::Ogg => "Ogg",
            Self::Ts => "MPEG-TS",
            Self::Aac => "raw AAC",
            Self::Flv => "Flash video (FLV)",
        })
    }
}

/// ffmpeg's name for the muxer that writes a container; `None` for a
/// container added to the pipeline after this was written.
pub(crate) fn muxer(container: Container) -> Option<&'static str> {
    Some(match container {
        Container::Mp4 => "mp4",
        // MP4 with the brand players expect of an .m4a file.
        Container::M4a => "ipod",
        Container::WebM => "webm",
        Container::Mkv => "matroska",
        Container::Mp3 => "mp3",
        Container::Ogg => "ogg",
        Container::Ts => "mpegts",
        Container::Aac => "adts",
        _ => return None,
    })
}
