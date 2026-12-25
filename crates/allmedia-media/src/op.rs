//! Media work as data: what should come out, never how.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{AudioTarget, Input, Output, StreamDesc, SubtitleInput, Tags};

/// One media job, described by its result.
///
/// An operation names files and says what the output must be. It holds no
/// command line, no library call and no backend's name: the router picks a
/// backend for it, and the backend decides how.
///
/// In every case `out.path` may name a file that already exists, one of the
/// inputs included (tagging a file in place). A backend replaces it only
/// when the whole output is written; see
/// [`MediaBackend`](crate::MediaBackend).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaOp {
    /// Video, audio tracks and subtitles into one file. No re-encode.
    ///
    /// Every stream of every input goes into the output, in the order
    /// given: the video file's streams, then each audio file's, then the
    /// subtitles.
    Merge {
        video: Input,
        audio: Vec<Input>,
        subtitles: Vec<SubtitleInput>,
        out: Output,
    },
    /// The same streams in a different container. No re-encode.
    Remux { input: Input, out: Output },
    /// The downloaded pieces of an HLS or DASH stream into one file.
    ///
    /// `segments` are in playing order. `init` is the piece that comes
    /// before them all when the stream has one (fragmented MP4). `streams`
    /// says what the pieces hold and which container they are in, as read
    /// from the playlist or manifest.
    JoinSegments {
        init: Option<PathBuf>,
        segments: Vec<PathBuf>,
        streams: Vec<StreamDesc>,
        out: Output,
    },
    /// The audio alone: copied as it is, or converted when `convert` is set.
    /// When the input has several audio streams, the first one is taken.
    ExtractAudio {
        input: Input,
        out: Output,
        convert: Option<AudioTarget>,
    },
    /// Title, artist, date and cover art written into the file. The streams
    /// are copied as they are.
    Tag {
        input: Input,
        out: Output,
        tags: Tags,
        cover: Option<PathBuf>,
    },
}

impl MediaOp {
    pub fn kind(&self) -> OpKind {
        match self {
            Self::Merge { .. } => OpKind::Merge,
            Self::Remux { .. } => OpKind::Remux,
            Self::JoinSegments { .. } => OpKind::JoinSegments,
            Self::ExtractAudio { .. } => OpKind::ExtractAudio,
            Self::Tag { .. } => OpKind::Tag,
        }
    }

    /// The file the operation writes.
    pub fn out(&self) -> &Output {
        match self {
            Self::Merge { out, .. }
            | Self::Remux { out, .. }
            | Self::JoinSegments { out, .. }
            | Self::ExtractAudio { out, .. }
            | Self::Tag { out, .. } => out,
        }
    }

    /// The file the operation writes, to point it somewhere else.
    pub fn out_mut(&mut self) -> &mut Output {
        match self {
            Self::Merge { out, .. }
            | Self::Remux { out, .. }
            | Self::JoinSegments { out, .. }
            | Self::ExtractAudio { out, .. }
            | Self::Tag { out, .. } => out,
        }
    }

    /// Every file the operation reads, in the order it names them: inputs,
    /// subtitles, the init piece and the segments, the cover.
    pub fn input_paths(&self) -> Vec<&Path> {
        let mut paths: Vec<&Path> = Vec::new();
        match self {
            Self::Merge {
                video,
                audio,
                subtitles,
                ..
            } => {
                paths.push(&video.path);
                paths.extend(audio.iter().map(|input| input.path.as_path()));
                paths.extend(subtitles.iter().map(|subtitle| subtitle.path.as_path()));
            }
            Self::Remux { input, .. } | Self::ExtractAudio { input, .. } => {
                paths.push(&input.path);
            }
            Self::JoinSegments { init, segments, .. } => {
                paths.extend(init.as_deref());
                paths.extend(segments.iter().map(PathBuf::as_path));
            }
            Self::Tag { input, cover, .. } => {
                paths.push(&input.path);
                paths.extend(cover.as_deref());
            }
        }
        paths
    }
}

/// Which case of [`MediaOp`] an operation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpKind {
    Merge,
    Remux,
    JoinSegments,
    ExtractAudio,
    Tag,
}

/// The kind as a verb: `merge`, `remux`, `join segments`, `extract audio`,
/// `tag`.
impl fmt::Display for OpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Merge => "merge",
            Self::Remux => "remux",
            Self::JoinSegments => "join segments",
            Self::ExtractAudio => "extract audio",
            Self::Tag => "tag",
        })
    }
}
