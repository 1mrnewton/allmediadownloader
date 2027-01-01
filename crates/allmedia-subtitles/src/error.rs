//! Why a text was refused, and where.

use std::fmt;

/// Why a file, or a piece of a track, was refused.
///
/// A cue that cannot be read is no reason: it is left out and counted in
/// [`Subtitles::left_out`](crate::Subtitles::left_out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Where reading stopped.
    pub place: Place,
    /// What is wrong there.
    pub kind: ErrorKind,
}

/// A place in what was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// Which piece of a track it is, counted from 0 in the order they were
    /// given to a [`Joiner`](crate::Joiner). None for a file of its own.
    pub piece: Option<usize>,
    /// Where in the file or the piece.
    pub at: At,
}

/// Where in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// A line of a text, counted from 1.
    Line(usize),
    /// A byte of an MP4 file, counted from 0.
    Byte(usize),
}

/// What is wrong with a file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The text does not begin with `WEBVTT`. A web page or an error served
    /// in its place ends here.
    NotWebVtt,
    /// The text has words but no line with two times.
    NotSrt,
    /// The text has no `tt` element at its root.
    NotTtml,
    /// The boxes of an MP4 file are not what they should be.
    InvalidMp4(&'static str),
    /// The MP4 file has a track of another kind than `wvtt` or `stpp`: that
    /// of the sample entry named here.
    OtherTrack([u8; 4]),
    /// The track is encrypted.
    Encrypted,
    /// `X-TIMESTAMP-MAP` cannot be read, so no time in the piece means
    /// anything.
    InvalidTimestampMap,
    /// More cues than [`Limits::max_cues`](crate::Limits::max_cues).
    TooManyCues {
        /// The limit that was passed.
        limit: usize,
    },
    /// A cue longer than [`Limits::max_cue_bytes`](crate::Limits::max_cue_bytes).
    CueTooLong {
        /// The limit that was passed, in bytes.
        limit: usize,
    },
    /// Tags nested deeper than [`Limits::max_depth`](crate::Limits::max_depth).
    TooDeep {
        /// The limit that was passed.
        limit: usize,
    },
    /// The cues take more memory than [`Limits::max_memory`](crate::Limits::max_memory).
    TooLarge {
        /// The limit that was passed, in bytes.
        limit: usize,
    },
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line(line) => write!(f, "line {line}"),
            Self::Byte(byte) => write!(f, "byte {byte}"),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(piece) = self.piece {
            write!(f, "piece {piece}, ")?;
        }
        self.at.fmt(f)
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotWebVtt => f.write_str("not WebVTT: it does not begin with WEBVTT"),
            Self::NotSrt => f.write_str("not SRT: no line has two times"),
            Self::NotTtml => f.write_str("not TTML: it has no tt element"),
            Self::InvalidMp4(reason) => write!(f, "not readable as MP4: {reason}"),
            Self::OtherTrack(kind) => {
                write!(f, "not a subtitle track: {}", kind.escape_ascii())
            }
            Self::Encrypted => f.write_str("the track is encrypted"),
            Self::InvalidTimestampMap => f.write_str("X-TIMESTAMP-MAP cannot be read"),
            Self::TooManyCues { limit } => write!(f, "more than {limit} cues"),
            Self::CueTooLong { limit } => write!(f, "a cue is longer than {limit} bytes"),
            Self::TooDeep { limit } => write!(f, "tags are nested more than {limit} deep"),
            Self::TooLarge { limit } => write!(f, "the cues take more than {limit} bytes"),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.place, self.kind)
    }
}

impl std::error::Error for Error {}
