//! Media work as data: what should come out, never how.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{AudioTarget, Container, Input, Output, StreamDesc, SubtitleInput, Tags};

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
    ///
    /// `cover` is a JPEG or PNG file. A backend may take other images; one
    /// that does not returns
    /// [`MediaError::InputUnreadable`](crate::MediaError::InputUnreadable)
    /// naming the cover. Whether there is a cover at all is part of the
    /// operation's shape ([`OpSpec::cover`]), so a backend that cannot embed
    /// pictures is never chosen for an operation that has one.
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

    /// The operation without its files: its kind, the streams that go in and
    /// the container that comes out, and the two things that change what a
    /// backend has to be able to do: an audio conversion, and a cover image.
    ///
    /// The inputs are the streams of every file the operation reads, in the
    /// order the operation names them; subtitle files count as one subtitle
    /// stream each. [`MediaOp::ExtractAudio`] lists every stream of its
    /// input, the video included, because the backend has to read past it.
    /// The cover of a [`MediaOp::Tag`] is not a stream: the spec says only
    /// that there is one.
    pub fn spec(&self) -> OpSpec {
        let out = self.out().container;
        match self {
            Self::Merge {
                video,
                audio,
                subtitles,
                ..
            } => {
                let mut inputs = video.streams.clone();
                inputs.extend(audio.iter().flat_map(|input| input.streams.iter().cloned()));
                inputs.extend(subtitles.iter().map(SubtitleInput::stream));
                OpSpec::new(OpKind::Merge, inputs, out)
            }
            Self::Remux { input, .. } => OpSpec::new(OpKind::Remux, input.streams.clone(), out),
            Self::JoinSegments { streams, .. } => {
                OpSpec::new(OpKind::JoinSegments, streams.clone(), out)
            }
            Self::ExtractAudio { input, convert, .. } => OpSpec {
                convert: *convert,
                ..OpSpec::new(OpKind::ExtractAudio, input.streams.clone(), out)
            },
            Self::Tag { input, cover, .. } => OpSpec {
                cover: cover.is_some(),
                ..OpSpec::new(OpKind::Tag, input.streams.clone(), out)
            },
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

/// The shape of an operation with no paths in it: its kind, the streams that
/// go in, the container that comes out.
///
/// This is what a backend is asked about, so the question can be put before
/// a single byte is downloaded: "can anything merge VP9 and Opus into WebM?"
///
/// ```
/// use allmedia_media::{AudioCodec, Container, OpKind, OpSpec, StreamDesc, VideoCodec};
///
/// let spec = OpSpec::new(
///     OpKind::Merge,
///     vec![
///         StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM),
///         StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM),
///     ],
///     Container::WebM,
/// );
/// assert_eq!(spec.to_string(), "merge VP9 (WebM) + Opus (WebM) into WebM");
/// ```
///
/// Get one from an operation with [`MediaOp::spec`], or build one with
/// [`OpSpec::new`]; a field added later does not break either.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct OpSpec {
    pub kind: OpKind,
    /// Every stream the operation reads, across all its input files.
    pub inputs: Vec<StreamDesc>,
    /// The container of the output.
    pub out: Container,
    /// What the audio is converted to. Only [`OpKind::ExtractAudio`] sets
    /// it; `None` means the audio is copied as it is.
    pub convert: Option<AudioTarget>,
    /// Whether a cover image is written into the file. Only [`OpKind::Tag`]
    /// sets it. Writing text tags and embedding a picture are different
    /// work, so a backend can say yes to one and no to the other.
    pub cover: bool,
}

impl OpSpec {
    pub fn new(kind: OpKind, inputs: Vec<StreamDesc>, out: Container) -> Self {
        Self {
            kind,
            inputs,
            out,
            convert: None,
            cover: false,
        }
    }

    /// Says the audio is converted, not copied.
    pub fn converting_to(mut self, target: AudioTarget) -> Self {
        self.convert = Some(target);
        self
    }

    /// Says a cover image is written into the file.
    pub fn with_cover(mut self) -> Self {
        self.cover = true;
        self
    }
}

/// The operation in words, for messages: `merge VP9 (WebM) + Opus (WebM)
/// into WebM`, `extract audio from H.264 (MP4) + AAC (MP4) into MP3,
/// converted to MP3 at 192 kbit/s`, `tag AAC (M4A) in M4A, with cover art`.
impl fmt::Display for OpSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(f)?;
        if !self.inputs.is_empty() {
            f.write_str(match self.kind {
                OpKind::Merge | OpKind::Remux | OpKind::Tag => " ",
                OpKind::JoinSegments => " of ",
                OpKind::ExtractAudio => " from ",
            })?;
            for (i, stream) in self.inputs.iter().enumerate() {
                if i > 0 {
                    f.write_str(" + ")?;
                }
                stream.fmt(f)?;
            }
        }
        match self.kind {
            OpKind::Tag => write!(f, " in {}", self.out)?,
            _ => write!(f, " into {}", self.out)?,
        }
        if let Some(target) = self.convert {
            write!(f, ", converted to {target}")?;
        }
        if self.cover {
            f.write_str(", with cover art")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioCodec, SubtitleFormat, VideoCodec};

    fn vp9() -> StreamDesc {
        StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM)
    }

    fn opus() -> StreamDesc {
        StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM)
    }

    fn h264() -> StreamDesc {
        StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4)
    }

    fn aac() -> StreamDesc {
        StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4)
    }

    fn merge() -> MediaOp {
        MediaOp::Merge {
            video: Input::new("/dl/v.webm", vec![vp9()]),
            audio: vec![
                Input::new("/dl/a.en.webm", vec![opus().with_language("en")]),
                Input::new("/dl/a.fr.m4a", vec![aac().with_language("fr")]),
            ],
            subtitles: vec![
                SubtitleInput::new("/dl/s.en.vtt", SubtitleFormat::WebVtt).with_language("en"),
                SubtitleInput::new("/dl/s.srv3", None),
            ],
            out: Output::new("/dl/clip.mkv", Container::Mkv),
        }
    }

    fn remux() -> MediaOp {
        MediaOp::Remux {
            input: Input::new("/dl/clip.ts", vec![h264().in_container(Container::Ts)]),
            out: Output::new("/dl/clip.mp4", Container::Mp4),
        }
    }

    fn join() -> MediaOp {
        MediaOp::JoinSegments {
            init: Some("/dl/parts/init.mp4".into()),
            segments: vec!["/dl/parts/1.m4s".into(), "/dl/parts/2.m4s".into()],
            streams: vec![h264(), aac()],
            out: Output::new("/dl/clip.mp4", Container::Mp4),
        }
    }

    fn extract(convert: Option<AudioTarget>) -> MediaOp {
        MediaOp::ExtractAudio {
            input: Input::new("/dl/clip.mp4", vec![h264(), aac()]),
            out: Output::new("/dl/clip.mp3", Container::Mp3),
            convert,
        }
    }

    fn tag() -> MediaOp {
        let tags = Tags {
            title: Some("A clip".into()),
            ..Tags::default()
        };
        MediaOp::Tag {
            input: Input::new("/dl/clip.m4a", vec![aac().in_container(Container::M4a)]),
            out: Output::new("/dl/clip.m4a", Container::M4a),
            tags,
            cover: Some("/dl/cover.jpg".into()),
        }
    }

    #[test]
    fn spec_of_a_merge_lists_every_stream_in_order() {
        let spec = merge().spec();
        assert_eq!(spec.kind, OpKind::Merge);
        assert_eq!(
            spec.inputs,
            [
                vp9(),
                opus().with_language("en"),
                aac().with_language("fr"),
                StreamDesc::subtitle(SubtitleFormat::WebVtt).with_language("en"),
                StreamDesc::subtitle(None),
            ]
        );
        assert_eq!(spec.out, Container::Mkv);
        assert_eq!(spec.convert, None);
    }

    #[test]
    fn spec_of_a_merge_without_extras_is_the_video_file_alone() {
        let op = MediaOp::Merge {
            video: Input::new("/dl/v.mp4", vec![h264(), aac()]),
            audio: vec![],
            subtitles: vec![],
            out: Output::new("/dl/clip.mp4", Container::Mp4),
        };
        assert_eq!(
            op.spec(),
            OpSpec::new(OpKind::Merge, vec![h264(), aac()], Container::Mp4)
        );
    }

    #[test]
    fn spec_of_a_remux() {
        assert_eq!(
            remux().spec(),
            OpSpec::new(
                OpKind::Remux,
                vec![h264().in_container(Container::Ts)],
                Container::Mp4
            )
        );
    }

    #[test]
    fn spec_of_a_join_is_the_streams_it_was_told() {
        assert_eq!(
            join().spec(),
            OpSpec::new(OpKind::JoinSegments, vec![h264(), aac()], Container::Mp4)
        );
    }

    #[test]
    fn spec_of_an_audio_extraction_keeps_the_video_and_the_target() {
        assert_eq!(
            extract(None).spec(),
            OpSpec::new(OpKind::ExtractAudio, vec![h264(), aac()], Container::Mp3)
        );
        let target = AudioTarget::new(AudioCodec::Mp3).at_kbps(192);
        let spec = extract(Some(target)).spec();
        assert_eq!(spec.convert, Some(target));
        assert_eq!(
            spec,
            OpSpec::new(OpKind::ExtractAudio, vec![h264(), aac()], Container::Mp3)
                .converting_to(target)
        );
    }

    #[test]
    fn spec_of_a_tag() {
        assert_eq!(
            tag().spec(),
            OpSpec::new(
                OpKind::Tag,
                vec![aac().in_container(Container::M4a)],
                Container::M4a
            )
            .with_cover()
        );
    }

    #[test]
    fn spec_of_a_tag_without_a_cover_says_so() {
        let MediaOp::Tag {
            input, out, tags, ..
        } = tag()
        else {
            unreachable!("tag() is a Tag");
        };
        let words_only = MediaOp::Tag {
            input,
            out,
            tags,
            cover: None,
        };
        let spec = words_only.spec();
        assert!(!spec.cover);
        assert!(tag().spec().cover);
        // The cover is the only difference, and it is one a backend can see.
        assert_ne!(spec, tag().spec());
        assert_eq!(spec.with_cover(), tag().spec());
    }

    #[test]
    fn only_a_tag_has_a_cover() {
        for op in [merge(), remux(), join(), extract(None)] {
            assert!(!op.spec().cover, "{}", op.spec());
        }
    }

    #[test]
    fn a_spec_holds_no_path() {
        // Two operations on different files have the same shape.
        let mut elsewhere = merge();
        elsewhere.out_mut().path = "/other/place.mkv".into();
        assert_ne!(elsewhere, merge());
        assert_eq!(elsewhere.spec(), merge().spec());
    }

    #[test]
    fn kinds() {
        let kinds = [merge(), remux(), join(), extract(None), tag()].map(|op| op.kind());
        assert_eq!(
            kinds,
            [
                OpKind::Merge,
                OpKind::Remux,
                OpKind::JoinSegments,
                OpKind::ExtractAudio,
                OpKind::Tag
            ]
        );
        assert_eq!(merge().spec().kind, merge().kind());
    }

    #[test]
    fn every_operation_names_its_output() {
        let outs = [merge(), remux(), join(), extract(None), tag()].map(|op| op.out().path.clone());
        assert_eq!(
            outs,
            [
                "/dl/clip.mkv",
                "/dl/clip.mp4",
                "/dl/clip.mp4",
                "/dl/clip.mp3",
                "/dl/clip.m4a"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn every_operation_names_the_files_it_reads() {
        let read = |op: MediaOp| -> Vec<String> {
            op.input_paths()
                .iter()
                .map(|path| path.display().to_string())
                .collect()
        };
        assert_eq!(
            read(merge()),
            [
                "/dl/v.webm",
                "/dl/a.en.webm",
                "/dl/a.fr.m4a",
                "/dl/s.en.vtt",
                "/dl/s.srv3"
            ]
        );
        assert_eq!(read(remux()), ["/dl/clip.ts"]);
        assert_eq!(
            read(join()),
            ["/dl/parts/init.mp4", "/dl/parts/1.m4s", "/dl/parts/2.m4s"]
        );
        assert_eq!(read(extract(None)), ["/dl/clip.mp4"]);
        assert_eq!(read(tag()), ["/dl/clip.m4a", "/dl/cover.jpg"]);
    }

    #[test]
    fn specs_read_as_words() {
        let words = |op: MediaOp| op.spec().to_string();
        assert_eq!(
            words(merge()),
            "merge VP9 (WebM) + Opus (WebM) + AAC (MP4) + WebVTT subtitles + unknown subtitles \
             into MKV"
        );
        assert_eq!(words(remux()), "remux H.264 (MPEG-TS) into MP4");
        assert_eq!(
            words(join()),
            "join segments of H.264 (MP4) + AAC (MP4) into MP4"
        );
        assert_eq!(
            words(extract(None)),
            "extract audio from H.264 (MP4) + AAC (MP4) into MP3"
        );
        assert_eq!(
            words(extract(Some(
                AudioTarget::new(AudioCodec::Mp3).at_kbps(192)
            ))),
            "extract audio from H.264 (MP4) + AAC (MP4) into MP3, converted to MP3 at 192 kbit/s"
        );
        assert_eq!(words(tag()), "tag AAC (M4A) in M4A, with cover art");
        assert_eq!(
            OpSpec::new(OpKind::Tag, vec![aac()], Container::Mp4).to_string(),
            "tag AAC (MP4) in MP4"
        );
        assert_eq!(
            OpSpec::new(OpKind::JoinSegments, vec![], Container::Mp4).to_string(),
            "join segments into MP4"
        );
    }
}
