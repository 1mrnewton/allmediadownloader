//! What to download and what to make of it.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_engine::{DownloadOptions, Source};
use allmedia_media::{Container, StreamDesc, StreamKind};
use allmedia_stream::FetchOptions;

use crate::{StreamFetch, record::STREAM};

/// One part of an assembly.
///
/// `input` says which video and sound the part holds. It is what
/// [`Assembler::check`](crate::Assembler::check) asks the media backends
/// about, so name the codecs and the container wherever they are known. If the
/// complete part turns out to hold other codecs, those count.
#[derive(Clone)]
pub enum Part {
    /// One file, downloaded by the accelerator.
    File {
        /// Where its bytes come from.
        source: Arc<dyn Source>,
        /// The video and sound in it.
        input: Vec<StreamDesc>,
    },
    /// A stream, whose pieces land in a folder and are joined later.
    Stream {
        /// Brings the pieces.
        stream: Arc<dyn StreamFetch>,
        /// The video and sound in the pieces, and the container the pieces
        /// are in.
        input: Vec<StreamDesc>,
    },
}

impl Part {
    /// A part that is one file.
    pub fn file(source: Arc<dyn Source>, input: Vec<StreamDesc>) -> Self {
        Self::File { source, input }
    }

    /// A part that is a stream.
    pub fn stream(stream: Arc<dyn StreamFetch>, input: Vec<StreamDesc>) -> Self {
        Self::Stream { stream, input }
    }

    /// The video and sound the part holds.
    pub fn input(&self) -> &[StreamDesc] {
        match self {
            Self::File { input, .. } | Self::Stream { input, .. } => input,
        }
    }

    pub(crate) fn is_stream(&self) -> bool {
        matches!(self, Self::Stream { .. })
    }

    /// What the part is, in words that a resume record is compared by. Holds
    /// no link.
    pub(crate) fn shape(&self) -> String {
        let mut shape = String::from(if self.is_stream() { STREAM } else { "file" });
        for stream in self.input() {
            shape.push_str(&format!(" {stream}"));
        }
        shape
    }
}

/// Leaves out the link behind the part, which can be a secret.
impl fmt::Debug for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = if self.is_stream() { "Stream" } else { "File" };
        f.debug_struct(name)
            .field("input", &self.input())
            .finish_non_exhaustive()
    }
}

/// Which part of an assembly something is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PartId {
    /// Its place in [`Assembly::parts`], counted from 0.
    pub index: usize,
    /// What it brings.
    pub role: PartRole,
}

/// What a part brings to the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartRole {
    /// The picture, with or without sound.
    Video,
    /// Sound alone.
    Sound,
}

impl PartId {
    /// Read from what the part says it holds. One that says nothing is the
    /// video when it comes first, and sound otherwise.
    pub(crate) fn of(index: usize, part: &Part) -> Self {
        let input = part.input();
        let video = if input.is_empty() {
            index == 0
        } else {
            input
                .iter()
                .any(|stream| stream.kind() == StreamKind::Video)
        };
        Self {
            index,
            role: if video {
                PartRole::Video
            } else {
                PartRole::Sound
            },
        }
    }
}

/// `video` or `sound`.
impl fmt::Display for PartRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Video => "video",
            Self::Sound => "sound",
        })
    }
}

/// The media operation that ends an assembly. Nothing is ever re-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    /// Several parts into one file: first the video, then the sound.
    Merge {
        /// The container of the result.
        container: Container,
    },
    /// One part into this container.
    Remux {
        /// The container of the result.
        container: Container,
    },
}

impl Finish {
    /// The container of the result.
    pub fn container(self) -> Container {
        match self {
            Self::Merge { container } | Self::Remux { container } => container,
        }
    }
}

/// What can be tuned. Start from the default and change what differs.
#[derive(Debug, Clone, Default)]
pub struct AssemblyOptions {
    /// How each file is downloaded. `limit` is the speed limit of the whole
    /// assembly, streams included. `part_path` is not used: the parts live
    /// in the work folder.
    pub files: DownloadOptions,
    /// How each stream is fetched. `progress`, `cancel`, `throttle` and
    /// `room` are not used: the assembly has its own. Nor is `sync_every`:
    /// that of `files` holds for all.
    pub streams: FetchOptions,
    /// The most connections the whole assembly has open at a time. The parts
    /// share them: a file that is sound alone gets a quarter, another file
    /// the rest, and a stream takes one for each piece as they come free.
    /// With only one, the parts take turns. This replaces the numbers in
    /// `files` and `streams`; without it those hold for each part.
    pub connections: Option<usize>,
    /// Replace a file that is at the destination already. Without this, the
    /// assembly ends with
    /// [`AssembleError::DestinationExists`](crate::AssembleError::DestinationExists)
    /// and the file stays as it is. So does one that has the name of the
    /// result in another container (`other_containers`), also with this.
    pub overwrite: bool,
    /// Nobody said what the only part holds, and that it has a picture and
    /// sound is a guess: a link to a playlist tells neither. When the
    /// complete part turns out to lack one of them, the other is taken
    /// alone. Without this, and with several parts, a part that lacks a
    /// stream it was said to have is an error.
    pub guessed: bool,
    /// Containers the result may be in when the parts turn out to hold what
    /// the one of the [`Finish`] can't, the best first. The result has the
    /// extension of its container then, if the destination has that of the
    /// other, and [`Outcome::Completed`](crate::Outcome::Completed) says where
    /// it is.
    pub other_containers: Vec<Container>,
    /// Leave the work folder after success, with nothing in it but a note
    /// that the file is at its place. If the app is cut off before it has
    /// stored that the assembly is complete, starting it again then ends with
    /// the file that is there, and not with an error or a second file. Call
    /// [`discard`](crate::discard) once it is stored.
    pub keep_note: bool,
}

/// One download made of several parts.
#[derive(Debug, Clone)]
pub struct Assembly {
    /// The parts: first the video, then the sound.
    pub parts: Vec<Part>,
    /// What is made of them.
    pub finish: Finish,
    /// The finished file.
    pub dest: PathBuf,
    /// A folder for this assembly alone. It is created when it is missing
    /// and removed, with everything in it, after success (see
    /// [`AssemblyOptions::keep_note`]). A folder that holds other files
    /// already is refused.
    pub work: PathBuf,
    /// What can be tuned.
    pub options: AssemblyOptions,
}

impl Assembly {
    /// An assembly with the default options.
    pub fn new(
        parts: Vec<Part>,
        finish: Finish,
        dest: impl Into<PathBuf>,
        work: impl Into<PathBuf>,
    ) -> Self {
        Self {
            parts,
            finish,
            dest: dest.into(),
            work: work.into(),
            options: AssemblyOptions::default(),
        }
    }

    /// Why this can't be started, if it can't.
    pub(crate) fn fault(&self) -> Option<&'static str> {
        if self.parts.is_empty() {
            return Some("there is no part to download");
        }
        if self.parts.len() > 1 && matches!(self.finish, Finish::Remux { .. }) {
            return Some("only one part can be remuxed");
        }
        if self.dest.file_name().is_none() {
            return Some("the destination has no file name");
        }
        if self.work.as_os_str().is_empty() {
            return Some("there is no work folder");
        }
        // The folder is removed at the end, and the result with it.
        if absolute(&self.dest).starts_with(absolute(&self.work)) {
            return Some("the destination is inside the work folder");
        }
        None
    }
}

/// The path from the root, or as it is when the current folder is unknown.
pub(crate) fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use allmedia_engine::UrlSource;
    use allmedia_media::{AudioCodec, VideoCodec};
    use allmedia_net::Url;

    use super::*;

    fn part(input: Vec<StreamDesc>) -> Part {
        let link = Url::parse("https://cdn.example/v.mp4?sig=s3cr3t").expect("a url");
        Part::file(Arc::new(UrlSource::new(link)), input)
    }

    fn assembly(parts: usize, finish: Finish, dest: &str, work: &str) -> Assembly {
        Assembly::new(vec![part(vec![]); parts], finish, dest, work)
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        let container = Container::Mp4;
        let (merge, remux) = (Finish::Merge { container }, Finish::Remux { container });
        assert_eq!(assembly(2, merge, "/d/a.mp4", "/w/1").fault(), None);
        assert_eq!(assembly(1, remux, "/d/a.mp4", "/w/1").fault(), None);
        // One part is all there is, whatever the finish is called.
        assert_eq!(assembly(1, merge, "/d/a.mp4", "/w/1").fault(), None);
        for bad in [
            assembly(0, merge, "/d/a.mp4", "/w/1"),
            assembly(2, remux, "/d/a.mp4", "/w/1"),
            assembly(2, merge, "/", "/w/1"),
            assembly(2, merge, "/d/a.mp4", ""),
            assembly(2, merge, "/w/1/a.mp4", "/w/1"),
        ] {
            assert!(bad.fault().is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_part_is_named_by_what_it_holds() {
        let video = part(vec![StreamDesc::video(VideoCodec::H264)]);
        let sound = part(vec![StreamDesc::audio(AudioCodec::Aac)]);
        let silent = part(vec![]);
        assert_eq!(PartId::of(0, &video).role, PartRole::Video);
        assert_eq!(PartId::of(0, &sound).role, PartRole::Sound);
        assert_eq!(PartId::of(0, &silent).role, PartRole::Video);
        assert_eq!(PartId::of(1, &silent).role, PartRole::Sound);
    }

    #[test]
    fn neither_the_shape_nor_the_debug_form_shows_a_link() {
        let video = part(vec![StreamDesc::video(VideoCodec::H264)]);
        assert_eq!(video.shape(), "file H.264");
        let printed = format!("{video:?}");
        assert!(!printed.contains("s3cr3t"), "{printed}");
    }
}
