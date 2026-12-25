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
    /// Something the pipeline has no name for, such as FLV or WAV. Such a
    /// file comes with its container "not known", and ffmpeg finds out what
    /// it is, among [`OTHERS`] only.
    Other,
}

/// The demuxers a file of a kind that is not known may be read with. All of
/// them read one file and nothing else: no playlist is among them, no list
/// of files, and no script.
///
/// MP4, Matroska and MPEG-TS are not among them either. They are what
/// protected media comes in, and are looked through for it before ffmpeg
/// gets them. A file of theirs that was not recognised was not looked
/// through, so ffmpeg must not recognise it.
pub(crate) const OTHERS: &str = "mp3,ogg,aac,flv,flac,wav,avi,asf,mpeg,aiff,caf,ac3,eac3,amr";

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

    /// ffmpeg's name for the demuxer; `None` when it has to find out.
    pub(crate) fn demuxer(self) -> Option<&'static str> {
        Some(match self {
            Self::Mp4 => "mp4",
            Self::Matroska => "matroska",
            Self::Mp3 => "mp3",
            Self::Ogg => "ogg",
            Self::Ts => "mpegts",
            Self::Aac => "aac",
            Self::Other => return None,
        })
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
            Self::Other => "of another kind",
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
