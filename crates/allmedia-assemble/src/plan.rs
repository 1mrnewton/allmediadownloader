//! Which media operations put the parts together.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use allmedia_media::{
    Container, Input, MediaOp, MediaRouter, Output, StreamDesc, StreamKind, Unsupported,
};

use crate::{Assembly, Part, folder, packed, pieces::Pieces};

/// One part as the finish sees it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ready {
    File {
        path: PathBuf,
        input: Vec<StreamDesc>,
    },
    Stream {
        pieces: Pieces,
        /// Where the pieces go when they are joined for a merge.
        joined: PathBuf,
        input: Vec<StreamDesc>,
    },
    /// Sound of AAC without a container on its way into a merge. Its pieces are
    /// one file by now, which no backend merges as it is.
    Raw {
        path: PathBuf,
        /// Where it goes when it is made an M4A for that.
        joined: PathBuf,
        input: Vec<StreamDesc>,
    },
}

impl Ready {
    pub(crate) fn input(&self) -> &[StreamDesc] {
        match self {
            Self::File { input, .. } | Self::Stream { input, .. } | Self::Raw { input, .. } => {
                input
            }
        }
    }

    fn input_mut(&mut self) -> &mut Vec<StreamDesc> {
        match self {
            Self::File { input, .. } | Self::Stream { input, .. } | Self::Raw { input, .. } => {
                input
            }
        }
    }

    /// The pieces of a stream.
    pub(crate) fn pieces(&self) -> Option<&Pieces> {
        match self {
            Self::File { .. } | Self::Raw { .. } => None,
            Self::Stream { pieces, .. } => Some(pieces),
        }
    }

    /// Whether `path` is a file of this part.
    pub(crate) fn has(&self, path: &Path) -> bool {
        match self {
            Self::File { path: file, .. } => file == path,
            Self::Raw {
                path: file, joined, ..
            } => file == path || joined == path,
            Self::Stream { pieces, joined, .. } => {
                let mut files = pieces.init.iter().chain(&pieces.segments);
                joined == path || files.any(|file| file == path)
            }
        }
    }
}

/// The containers a joined stream may have on its way into a merge, the
/// preferred one first. The first that can be written and then merged is
/// taken. Pictures try the container of the result before these.
const FOR_VIDEO: [Container; 4] = [
    Container::Mp4,
    Container::WebM,
    Container::Mkv,
    Container::Ts,
];
/// Raw AAC is made this, which everything merges that takes AAC.
const FOR_RAW: Container = Container::M4a;
const FOR_SOUND: [Container; 7] = [
    Container::M4a,
    Container::WebM,
    Container::Mp3,
    Container::Ogg,
    Container::Mp4,
    Container::Mkv,
    Container::Ts,
];

/// The most combinations of containers that are tried. That is every one for
/// a video with up to three sounds, all of them streams.
const MOST_COMBINATIONS: usize = 2000;

/// The operations for an assembly of which nothing is on disk yet: what a
/// backend is asked about before the download.
pub(crate) fn beforehand(
    router: &MediaRouter,
    assembly: &Assembly,
) -> Result<Vec<MediaOp>, Unsupported> {
    let parts = as_said(assembly);
    operations(router, &parts, &assembly.dest, assembly.finish.container())
}

/// The parts by what the assembly says of them, without a byte of them.
fn as_said(assembly: &Assembly) -> Vec<Ready> {
    let is_alone = assembly.parts.len() == 1;
    (0..)
        .zip(&assembly.parts)
        .map(|(index, part)| match part {
            Part::File { input, .. } => Ready::File {
                path: folder::file(&assembly.work, index),
                input: input.clone(),
            },
            // It will be one file before a backend gets it.
            Part::Stream { input, .. } if is_alone && packed::home(input).is_some() => {
                Ready::File {
                    path: folder::joined(&assembly.work, index),
                    input: input.clone(),
                }
            }
            Part::Stream { input, .. } if packed::home(input) == Some(FOR_RAW) => Ready::Raw {
                path: folder::raw(&assembly.work, index),
                joined: folder::joined(&assembly.work, index),
                input: input.clone(),
            },
            Part::Stream { input, .. } => Ready::Stream {
                pieces: Pieces::default(),
                joined: folder::joined(&assembly.work, index),
                input: input.clone(),
            },
        })
        .collect()
}

/// The containers the result may be in, the one that was asked for first.
pub(crate) fn containers(assembly: &Assembly) -> Vec<Container> {
    let asked = assembly.finish.container();
    let others = assembly.options.other_containers.iter().copied();
    std::iter::once(asked)
        .chain(others.filter(|other| *other != asked))
        .collect()
}

/// As [`containers`], for these parts: sound without a container gets the one
/// it is at home in, if that is allowed, and not the one a picture would have
/// been in. And what was asked for as sound, and has a picture, gets one for
/// pictures.
pub(crate) fn containers_for(assembly: &Assembly, parts: &[Ready]) -> Vec<Container> {
    let mut all = containers(assembly);
    if let [only] = parts
        && let Some(home) = packed::home(only.input())
        && let Some(at) = all.iter().position(|container| *container == home)
    {
        all[..=at].rotate_right(1);
    }
    let has_picture = |part: &Ready| part.input().iter().any(|s| s.kind() == StreamKind::Video);
    if let [only] = parts
        && has_picture(only)
        && !FOR_VIDEO.contains(&all[0])
        && let Some(at) = FOR_VIDEO
            .iter()
            .find_map(|fit| all.iter().position(|container| container == fit))
    {
        all[..=at].rotate_right(1);
    }
    all
}

/// Whether a wrong guess of what a part holds is put right with what a
/// backend found. The parts of a merge are each there for one thing.
pub(crate) fn is_guessed(assembly: &Assembly) -> bool {
    assembly.options.guessed && assembly.parts.len() == 1
}

/// Whether the parts could be put together now that part `index` was found to
/// be what `holds` says. That is asked before the backends of `router` had a
/// look at it themselves.
///
/// A picture whose codec has no name in the pipeline is none that any backend
/// is known to bring along. Sound that has none can come with its picture.
pub(crate) fn has_way_for(
    router: &MediaRouter,
    assembly: &Assembly,
    index: usize,
    holds: &[StreamDesc],
) -> bool {
    let mut parts = as_said(assembly);
    let Some(part) = parts.get_mut(index) else {
        return false;
    };
    if let Ready::Stream { pieces, .. } = part {
        pieces.container = holds.iter().find_map(|stream| stream.container);
    }
    let mut containers = containers(assembly);
    match corrected(part, holds, is_guessed(assembly)) {
        Some(right) => *part = right,
        // As long as the parts are what they were to be, so is the result.
        None => containers.truncate(1),
    }
    let ways = ways(router, &parts, &assembly.dest, &containers);
    ways.iter()
        .any(|way| !way.nameless.contains(&StreamKind::Video))
}

/// The operations for parts that are complete, the last of which writes
/// `out`.
///
/// The pieces of a stream are known now, and with them the container they
/// are in. If that is not what the caller said, the caller was wrong, and
/// what is there counts. When no backend takes it that way, the operations
/// are the ones that were agreed on beforehand.
pub(crate) fn afterwards(
    router: &MediaRouter,
    parts: &[Ready],
    out: &Path,
    container: Container,
) -> Result<Vec<MediaOp>, Unsupported> {
    let seen: Vec<Ready> = parts.iter().map(as_found).collect();
    operations(router, &seen, out, container).or_else(|_| operations(router, parts, out, container))
}

/// One way to put the parts together.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Way {
    pub(crate) ops: Vec<MediaOp>,
    /// What the result is.
    pub(crate) container: Container,
    /// Streams that have to be in the result without being asked for: their
    /// codecs have no name in the pipeline, so no backend can be asked to
    /// copy them. One that copies what it finds may bring them along.
    pub(crate) nameless: Vec<StreamKind>,
}

impl Way {
    /// Whether `made`, the streams of the result, has all that belongs there.
    pub(crate) fn is_kept_in(&self, made: &[StreamDesc]) -> bool {
        let asked = self.ops.last().map(|op| op.spec().inputs);
        let asked = asked.iter().flatten().map(StreamDesc::kind);
        let all: Vec<StreamKind> = asked.chain(self.nameless.iter().copied()).collect();
        self.nameless.iter().all(|kind| {
            let there = made.iter().filter(|stream| stream.kind() == *kind);
            there.count() >= all.iter().filter(|other| *other == kind).count()
        })
    }
}

/// Every way to put complete parts together into one of these containers, the
/// best first.
pub(crate) fn ways(
    router: &MediaRouter,
    parts: &[Ready],
    out: &Path,
    containers: &[Container],
) -> VecDeque<Way> {
    let named = without_nameless(parts);
    let mut ways = VecDeque::new();
    for &container in containers {
        let mut add = |parts: &[Ready], nameless: &[StreamKind]| {
            if let Ok(ops) = afterwards(router, parts, out, container) {
                let nameless = nameless.to_vec();
                ways.push_back(Way {
                    ops,
                    container,
                    nameless,
                });
            }
        };
        add(parts, &[]);
        if let Some((parts, nameless)) = &named {
            add(parts, nameless);
        }
    }
    ways
}

/// The parts without the streams whose codecs have no name, and what those
/// are. `None` when there are none, or when nothing would be left of a part.
fn without_nameless(parts: &[Ready]) -> Option<(Vec<Ready>, Vec<StreamKind>)> {
    let mut parts = parts.to_vec();
    let mut nameless = Vec::new();
    for part in &mut parts {
        let input = part.input_mut();
        input.retain(|stream| {
            if !stream.codec.is_known() {
                nameless.push(stream.kind());
            }
            stream.codec.is_known()
        });
        if input.is_empty() {
            return None;
        }
    }
    (!nameless.is_empty()).then_some((parts, nameless))
}

/// The part as a media backend found it: `holds` is what is in it. `None`
/// when that says nothing new, or when a stream the part was said to have is
/// not there and `guessed` does not say that it was only a guess.
///
/// What the caller said counts for which streams are wanted: the first video
/// it named is the first video that is there, and so on.
pub(crate) fn corrected(part: &Ready, holds: &[StreamDesc], guessed: bool) -> Option<Ready> {
    let mut right = part.clone();
    let input = right.input_mut();
    if holds.is_empty() {
        // It is not in the container that was said, and in which one was not
        // told. The pieces of a stream have been looked at, but not every
        // kind is known by its looks.
        let is_known = matches!(part, Ready::Stream { pieces, .. } if pieces.container.is_some());
        if !is_known {
            input.iter_mut().for_each(|stream| stream.container = None);
        }
    } else {
        let mut seen: Vec<StreamKind> = Vec::new();
        let mut all_there = true;
        input.retain_mut(|stream| {
            let kind = stream.kind();
            let before = seen.iter().filter(|other| **other == kind).count();
            seen.push(kind);
            let Some(held) = holds.iter().filter(|held| held.kind() == kind).nth(before) else {
                all_there = false;
                return false;
            };
            stream.codec = held.codec;
            // The pieces of a stream say themselves what they are in.
            if let (Ready::File { .. }, Some(found)) = (part, held.container) {
                stream.container = Some(found_in(stream.container, found));
            }
            true
        });
        if input.is_empty() || !(all_there || guessed) {
            return None;
        }
    }
    (right.input() != part.input()).then_some(right)
}

/// The container something is in, by what was said and what was found.
fn found_in(said: Option<Container>, found: Container) -> Container {
    match (said, found) {
        // M4A is MP4 under another name.
        (Some(Container::M4a), Container::Mp4) => Container::M4a,
        _ => found,
    }
}

/// The part with the container its pieces were found to be in.
fn as_found(part: &Ready) -> Ready {
    let mut part = part.clone();
    if let Ready::Stream { pieces, input, .. } = &mut part
        && let Some(found) = pieces.container
    {
        for stream in input {
            stream.container = Some(found_in(stream.container, found));
        }
    }
    part
}

fn operations(
    router: &MediaRouter,
    parts: &[Ready],
    out: &Path,
    container: Container,
) -> Result<Vec<MediaOp>, Unsupported> {
    let out = Output::new(out, container);
    // A single part goes straight to its place.
    if let [part] = parts {
        let op = match part {
            Ready::File { path, input } if packed::home(input).is_some() => {
                take_sound(path, input, out)
            }
            Ready::File { path, input } => MediaOp::Remux {
                input: Input::new(path, input.clone()),
                out,
            },
            Ready::Stream { pieces, input, .. } => join(pieces, input, out),
            // One that is alone is a file.
            Ready::Raw { path, input, .. } => take_sound(path, input, out),
        };
        router.plan(&op.spec())?;
        return Ok(vec![op]);
    }

    let choices: Vec<Vec<Container>> = parts
        .iter()
        .map(|part| joinable(router, part, container))
        .collect::<Result<_, _>>()?;
    let mut refused = None;
    for between in combinations(&choices).take(MOST_COMBINATIONS) {
        let mut inputs = parts.iter().zip(&between).map(merged);
        let Some(video) = inputs.next() else {
            return Ok(Vec::new());
        };
        let merge = MediaOp::Merge {
            video,
            audio: inputs.collect(),
            subtitles: Vec::new(),
            out: out.clone(),
        };
        match router.plan(&merge.spec()) {
            Ok(_) => {
                let joins = parts.iter().zip(&between).filter_map(joined);
                return Ok(joins.chain([merge]).collect());
            }
            // The first "no" is about the preferred way.
            Err(no) => refused = refused.or(Some(no)),
        }
    }
    refused.map_or(Ok(Vec::new()), Err)
}

/// One container for each part, `None` for a part that has no choice. The
/// preferred ones come first, then every combination with one step down the
/// lists, then with two, and so on. The last part steps down first, so the
/// video keeps the container of the result for as long as it can.
fn combinations(choices: &[Vec<Container>]) -> impl Iterator<Item = Vec<Option<Container>>> {
    // With each combination, how many of the parts may still step down. Those
    // after them had their turn, so none comes twice.
    let first = (vec![0; choices.len()], choices.len());
    let mut next = VecDeque::from([first]);
    std::iter::from_fn(move || {
        let (ranks, until) = next.pop_front()?;
        for part in (0..until).rev() {
            if ranks[part] + 1 < choices[part].len() {
                let mut ranks = ranks.clone();
                ranks[part] += 1;
                next.push_back((ranks, part + 1));
            }
        }
        let chosen = choices.iter().zip(&ranks);
        Some(
            chosen
                .map(|(choices, rank)| choices.get(*rank).copied())
                .collect(),
        )
    })
}

/// The part as an input of the merge, a stream joined into `between`.
fn merged((part, between): (&Ready, &Option<Container>)) -> Input {
    match (part, between) {
        (Ready::Stream { joined, input, .. } | Ready::Raw { joined, input, .. }, Some(between)) => {
            let input = input.iter().cloned();
            Input::new(joined, input.map(|s| s.in_container(*between)).collect())
        }
        (
            Ready::File { path: from, input }
            | Ready::Stream {
                joined: from,
                input,
                ..
            }
            | Ready::Raw {
                joined: from,
                input,
                ..
            },
            _,
        ) => Input::new(from, input.clone()),
    }
}

/// The operation that joins a stream into `between`.
fn joined((part, between): (&Ready, &Option<Container>)) -> Option<MediaOp> {
    match part {
        Ready::Stream {
            pieces,
            joined,
            input,
        } => Some(join(pieces, input, Output::new(joined, (*between)?))),
        Ready::Raw {
            path,
            joined,
            input,
        } => Some(take_sound(path, input, Output::new(joined, (*between)?))),
        Ready::File { .. } => None,
    }
}

/// The containers this part can be joined into on its way into `end`, the
/// preferred one first. None for a file, which is not joined.
fn joinable(
    router: &MediaRouter,
    part: &Ready,
    end: Container,
) -> Result<Vec<Container>, Unsupported> {
    let (pieces, joined, input) = match part {
        Ready::Stream {
            pieces,
            joined,
            input,
        } => (pieces, joined, input),
        Ready::Raw {
            path,
            joined,
            input,
        } => {
            let op = take_sound(path, input, Output::new(joined, FOR_RAW));
            return router.plan(&op.spec()).map(|_| vec![FOR_RAW]);
        }
        Ready::File { .. } => return Ok(Vec::new()),
    };
    let sound = !input.is_empty() && input.iter().all(|s| s.kind() == StreamKind::Audio);
    let wanted: Vec<Container> = if sound {
        FOR_SOUND.to_vec()
    } else {
        let others = FOR_VIDEO.into_iter().filter(|other| *other != end);
        std::iter::once(end).chain(others).collect()
    };
    let mut refused = None;
    let mut takes = Vec::new();
    for container in wanted {
        let op = join(pieces, input, Output::new(joined, container));
        match router.plan(&op.spec()) {
            Ok(_) => takes.push(container),
            Err(no) => refused = refused.or(Some(no)),
        }
    }
    match refused {
        Some(no) if takes.is_empty() => Err(no),
        _ => Ok(takes),
    }
}

/// Sound without a container has nothing that could be copied but the sound.
fn take_sound(path: &Path, input: &[StreamDesc], out: Output) -> MediaOp {
    MediaOp::ExtractAudio {
        input: Input::new(path, input.to_vec()),
        out,
        convert: None,
    }
}

fn join(pieces: &Pieces, input: &[StreamDesc], out: Output) -> MediaOp {
    MediaOp::JoinSegments {
        init: pieces.init.clone(),
        segments: pieces.segments.clone(),
        streams: input.to_vec(),
        out,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use allmedia_media::{
        AudioCodec, BoxFuture, CancelToken, MediaBackend, MediaError, MediaOutput, OpKind, OpSpec,
        ProgressSink, Support, VideoCodec,
    };

    use super::*;

    /// Says yes to what its function says yes to.
    struct Picky(fn(&OpSpec) -> bool);

    impl MediaBackend for Picky {
        fn name(&self) -> &'static str {
            "picky"
        }

        fn supports(&self, spec: &OpSpec) -> Support {
            if self.0(spec) {
                Support::Yes
            } else {
                Support::no("Not this one")
            }
        }

        fn run<'a>(
            &'a self,
            _: MediaOp,
            _: &'a dyn ProgressSink,
            _: CancelToken,
        ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
            Box::pin(async { Err(MediaError::Cancelled) })
        }
    }

    fn router(takes: fn(&OpSpec) -> bool) -> MediaRouter {
        MediaRouter::new(vec![Arc::new(Picky(takes))])
    }

    fn stream(desc: StreamDesc, container: Option<Container>) -> Ready {
        Ready::Stream {
            pieces: Pieces {
                container,
                ..Pieces::default()
            },
            joined: "joined".into(),
            input: vec![desc],
        }
    }

    fn file(desc: StreamDesc) -> Ready {
        Ready::File {
            path: "file".into(),
            input: vec![desc],
        }
    }

    fn vp9() -> StreamDesc {
        StreamDesc::video(VideoCodec::Vp9)
    }

    fn opus() -> StreamDesc {
        StreamDesc::audio(AudioCodec::Opus)
    }

    /// The operations in words.
    fn words(ops: &[MediaOp]) -> Vec<String> {
        ops.iter().map(|op| op.spec().to_string()).collect()
    }

    #[test]
    fn a_stream_is_joined_into_what_can_be_written_and_merged() {
        // Reads and writes WebM alone, as a library for one format does.
        let webm = router(|spec| {
            let known = |s: &StreamDesc| s.container == Some(Container::WebM);
            spec.out == Container::WebM
                && (spec.kind == OpKind::JoinSegments || spec.inputs.iter().all(known))
        });
        let parts = [
            stream(vp9(), None),
            file(opus().in_container(Container::WebM)),
        ];
        let ops = operations(&webm, &parts, Path::new("out"), Container::WebM).expect("planned");
        assert_eq!(
            words(&ops),
            [
                "join segments of VP9 into WebM",
                "merge VP9 (WebM) + Opus (WebM) into WebM",
            ]
        );
    }

    #[test]
    fn a_container_that_cannot_be_merged_is_passed_over() {
        // Joins into anything, and merges only from a transport stream.
        let odd = router(|spec| {
            spec.kind == OpKind::JoinSegments || spec.inputs[0].container == Some(Container::Ts)
        });
        let parts = [stream(vp9(), None), stream(opus(), None)];
        let ops = operations(&odd, &parts, Path::new("out"), Container::Mp4).expect("planned");
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].out().container, Container::Ts);
    }

    #[test]
    fn streams_may_be_joined_into_different_containers() {
        // Joins into anything, and merges an MP4 with a WebM alone: neither
        // the first choice of both nor the second.
        let mixed = router(|spec| {
            let containers = spec.inputs.iter().map(|s| s.container);
            spec.kind == OpKind::JoinSegments
                || containers.eq([Some(Container::Mp4), Some(Container::WebM)])
        });
        let parts = [stream(vp9(), None), stream(opus(), None)];
        let ops = operations(&mixed, &parts, Path::new("out"), Container::Mp4).expect("planned");
        assert_eq!(
            words(&ops),
            [
                "join segments of VP9 into MP4",
                "join segments of Opus into WebM",
                "merge VP9 (MP4) + Opus (WebM) into MP4",
            ]
        );
    }

    #[test]
    fn every_combination_comes_once_and_the_preferred_first() {
        use Container::{M4a, Mkv, Mp3, Mp4, Ts, WebM};
        let two = [vec![Mp4, Mkv], vec![], vec![M4a, WebM, Mp3]];
        let all: Vec<_> = combinations(&two)
            .map(|chosen| (chosen[0].expect("video"), chosen[2].expect("sound")))
            .collect();
        assert_eq!(
            all,
            [
                (Mp4, M4a),
                (Mp4, WebM),
                (Mkv, M4a),
                (Mp4, Mp3),
                (Mkv, WebM),
                (Mkv, Mp3),
            ]
        );
        assert!(combinations(&two).all(|chosen| chosen[1].is_none()));

        // As many as there can be for three sounds.
        let video = vec![Mp4, WebM, Mkv, Ts, M4a];
        let four = [
            video,
            FOR_SOUND.to_vec(),
            FOR_SOUND.to_vec(),
            FOR_SOUND.to_vec(),
        ];
        let all: Vec<_> = combinations(&four).collect();
        assert_eq!(all.len(), 5 * 7 * 7 * 7);
        assert!(all.len() <= MOST_COMBINATIONS);
        assert!((1..all.len()).all(|at| !all[..at].contains(&all[at])));
    }

    #[test]
    fn a_single_part_takes_one_operation() {
        let all = router(|_| true);
        let out = Path::new("out");
        let one = operations(&all, &[stream(vp9(), None)], out, Container::WebM).expect("planned");
        assert_eq!(words(&one), ["join segments of VP9 into WebM"]);
        assert_eq!(one[0].out().path, out);
        let one = operations(&all, &[file(vp9())], out, Container::Mkv).expect("planned");
        assert_eq!(words(&one), ["remux VP9 into MKV"]);
    }

    #[test]
    fn a_refusal_is_about_the_preferred_way() {
        let none = router(|_| false);
        let parts = [stream(vp9(), None), file(opus())];
        let no = operations(&none, &parts, Path::new("out"), Container::WebM).unwrap_err();
        assert_eq!(no.spec.to_string(), "join segments of VP9 into WebM");
        let no_merge = router(|spec| spec.kind == OpKind::JoinSegments);
        let no = operations(&no_merge, &parts, Path::new("out"), Container::WebM).unwrap_err();
        assert_eq!(no.spec.to_string(), "merge VP9 (WebM) + Opus into WebM");
    }

    #[test]
    fn a_part_is_put_right_by_what_it_holds() {
        let h264 = || StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4);
        let aac = || StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4);
        let said = |input: Vec<StreamDesc>| Ready::File {
            path: "file".into(),
            input,
        };
        let put_right = |part: &Ready, holds: &[StreamDesc], guessed| {
            corrected(part, holds, guessed).map(|part| part.input().to_vec())
        };

        let both = said(vec![h264(), aac()]);
        let real = [opus().in_container(Container::Mp4), h264()];
        let right = vec![h264(), opus().in_container(Container::Mp4)];
        assert_eq!(put_right(&both, &real, false), Some(right));
        // A codec nobody has a name for.
        let odd = [h264(), StreamDesc::audio(None)];
        let right = vec![h264(), StreamDesc::audio(None).in_container(Container::Mp4)];
        assert_eq!(put_right(&both, &odd, false), Some(right));
        // Nothing new.
        assert_eq!(put_right(&both, &[h264(), aac(), aac()], true), None);

        // A stream that is not there is only left out when it was a guess.
        assert_eq!(put_right(&both, &[h264()], false), None);
        assert_eq!(put_right(&both, &[h264()], true), Some(vec![h264()]));
        assert_eq!(put_right(&said(vec![aac()]), &[h264()], true), None);

        // Another container, named or not. M4A is no other one.
        let webm = [h264().in_container(Container::WebM), aac()];
        let right = vec![h264().in_container(Container::WebM), aac()];
        assert_eq!(put_right(&both, &webm, false), Some(right));
        let m4a = said(vec![aac().in_container(Container::M4a)]);
        assert_eq!(put_right(&m4a, &[aac()], false), None);
        let mp4 = [opus().in_container(Container::Mp4)];
        let right = vec![opus().in_container(Container::M4a)];
        assert_eq!(put_right(&m4a, &mp4, false), Some(right));
        let unknown = put_right(&m4a, &[], false).expect("no container");
        assert_eq!(unknown, [StreamDesc::audio(AudioCodec::Aac)]);
        // Pieces were looked at when they were fetched.
        let pieces = stream(vp9(), Some(Container::Ts));
        assert_eq!(put_right(&pieces, &[], true), None);
        // But not every kind is known by its looks.
        let assumed = stream(vp9().in_container(Container::Ts), None);
        assert_eq!(put_right(&assumed, &[], true), Some(vec![vp9()]));
        let real = [h264()];
        let right = vec![StreamDesc::video(VideoCodec::H264)];
        assert_eq!(put_right(&pieces, &real, true), Some(right));
    }

    #[test]
    fn what_the_pieces_are_counts_more_than_what_was_said() {
        let out = Path::new("out");
        let said = vp9().in_container(Container::Mp4);
        let parts = [stream(said.clone(), Some(Container::Ts))];
        let ops = afterwards(&router(|_| true), &parts, out, Container::Mp4).expect("planned");
        assert_eq!(words(&ops), ["join segments of VP9 (MPEG-TS) into MP4"]);
        // Unless nothing takes them for what they are.
        let as_said = router(|spec| spec.inputs[0].container == Some(Container::Mp4));
        let ops = afterwards(&as_said, &parts, out, Container::Mp4).expect("planned");
        assert_eq!(words(&ops), ["join segments of VP9 (MP4) into MP4"]);
        // M4A pieces are MP4 pieces.
        let sound = [stream(
            opus().in_container(Container::M4a),
            Some(Container::Mp4),
        )];
        let ops = afterwards(&router(|_| true), &sound, out, Container::Mp4).expect("planned");
        assert_eq!(words(&ops), ["join segments of Opus (M4A) into MP4"]);
    }

    #[test]
    fn raw_sound_is_made_an_m4a_before_it_is_merged() {
        let aac = StreamDesc::audio(AudioCodec::Aac);
        let raw = Ready::Raw {
            path: "raw".into(),
            joined: "joined".into(),
            input: vec![aac.in_container(Container::Aac)],
        };
        let parts = [stream(vp9(), None), raw];
        // Nothing merges raw AAC.
        let usual = router(|spec| {
            let is_raw = |s: &StreamDesc| s.container == Some(Container::Aac);
            spec.kind == OpKind::ExtractAudio || !spec.inputs.iter().any(is_raw)
        });
        let out = Path::new("out");
        let ops = operations(&usual, &parts, out, Container::Mp4).expect("planned");
        assert_eq!(
            words(&ops),
            [
                "join segments of VP9 into MP4",
                "extract audio from AAC (AAC) into M4A",
                "merge VP9 (MP4) + AAC (M4A) into MP4",
            ]
        );
        assert_eq!(ops[1].out().path, Path::new("joined"));
        let none = router(|spec| spec.kind != OpKind::ExtractAudio);
        let no = operations(&none, &parts, out, Container::Mp4).unwrap_err();
        assert_eq!(no.spec.kind, OpKind::ExtractAudio);
    }
}
