//! WebM and Matroska: what goes into such a file comes out of it, and what
//! can't is refused.
//!
//! The files are read back with Cutlass's reader. The tests in `mod ffmpeg`
//! ask another one, and need ffmpeg and ffprobe, so they are ignored by
//! default:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test matroska -- --ignored
//! ```

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, Codec, Container, Input, MediaBackend, MediaError, MediaOp, MediaOutput, Output,
    StreamDesc, Support, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use cutlass_matroska::{
    ebml::{Children, UNKNOWN_SIZE, put_bytes, put_id, put_master, put_uint},
    ids,
};

use support::{
    aac, fixture, h264,
    webm::{Segment, Track, discards, piece, read},
};

const MS: i64 = 1_000_000;

fn stream(codec: impl Into<Codec>, container: Container) -> StreamDesc {
    StreamDesc::new(codec.into()).in_container(container)
}

fn vp8() -> StreamDesc {
    StreamDesc::video(None).in_container(Container::WebM)
}

fn vp9() -> StreamDesc {
    stream(VideoCodec::Vp9, Container::WebM)
}

fn av1() -> StreamDesc {
    stream(VideoCodec::Av1, Container::WebM)
}

fn opus() -> StreamDesc {
    stream(AudioCodec::Opus, Container::WebM)
}

fn vorbis() -> StreamDesc {
    stream(AudioCodec::Vorbis, Container::WebM)
}

/// Runs an operation that is said to be supported.
fn run(op: MediaOp) -> Result<MediaOutput, MediaError> {
    let spec = op.spec();
    assert_eq!(
        CutlassBackend::new().supports(&spec),
        Support::Yes,
        "{spec}"
    );
    support::run(op)
}

fn merge(
    video: (impl Into<PathBuf>, StreamDesc),
    audio: (impl Into<PathBuf>, StreamDesc),
    out: &Path,
    container: Container,
) -> MediaOp {
    MediaOp::Merge {
        video: Input::new(video.0, vec![video.1]),
        audio: vec![Input::new(audio.0, vec![audio.1])],
        subtitles: vec![],
        out: Output::new(out, container),
    }
}

fn remux(from: &Path, streams: Vec<StreamDesc>, out: &Path, container: Container) -> MediaOp {
    MediaOp::Remux {
        input: Input::new(from, streams),
        out: Output::new(out, container),
    }
}

/// The blocks of a track are those of another: the same bytes in the same
/// order, shown `later` nanoseconds later, to half a millisecond.
fn same_blocks(got: &Track, want: &Track, later: i64) {
    assert_eq!(got.codec(), want.codec());
    assert_eq!(got.blocks.len(), want.blocks.len(), "{}", want.codec());
    let is_opus = want.codec() == "A_OPUS";
    let (last, want_padding) = (want.blocks.len(), want.padding);
    for (number, (got, want)) in got.blocks.iter().zip(&want.blocks).enumerate() {
        assert!(got.bytes == want.bytes, "block {number} has other bytes");
        assert_eq!(got.key, want.key, "block {number} at {}", want.at);
        let off = got.at - want.at - later;
        assert!(off.abs() <= MS / 2, "block {number} is {off} ns off");
        if let (Some(got), Some(want)) = (got.lasts, want.lasts) {
            assert!((got - want).abs() <= MS, "block {number}: {got} for {want}");
        }
        // A packet of Opus says how long it is. And the writer has to say it
        // of a block that is not to be heard whole.
        let is_cut = number + 1 == last && want_padding.is_some();
        let is_said = want.lasts.is_some() || is_opus || is_cut;
        assert_eq!(got.lasts.is_some(), is_said, "block {number}");
    }
    assert_eq!(got.padding, want.padding);
    for id in [
        ids::CODEC_PRIVATE,
        ids::CODEC_DELAY,
        ids::SEEK_PRE_ROLL,
        ids::VIDEO,
        ids::AUDIO,
        ids::LANGUAGE,
    ] {
        assert_eq!(got.element(&[id]), want.element(&[id]), "element {id:x}");
    }
    let usual = |track: &Track| track.entry.default_duration.filter(|_| !is_opus);
    assert_eq!(usual(got), usual(want));
}

/// What the blocks of a file have beside their media, for each that has any.
fn additions(path: &Path) -> Vec<Vec<u8>> {
    let segment = Segment::of(&fs::read(path).expect("read"));
    let mut all = Vec::new();
    for cluster in segment.clusters() {
        let groups = Children::new(cluster).flatten();
        for group in groups.filter(|part| part.id == ids::BLOCK_GROUP) {
            let found = Children::new(group.data).flatten();
            let mut found = found.filter(|part| part.id == ids::BLOCK_ADDITIONS);
            all.extend(found.next().map(|part| part.data.to_vec()));
        }
    }
    all
}

const MAX_BLOCK_ADDITION_ID: u32 = 0x55EE;
const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;

/// How see-through a picture is lies beside each block. Only Matroska wants to
/// be told so in front.
#[test]
fn a_picture_that_is_see_through_stays_so() {
    let dir = support::scratch("webm-alpha");
    let mut segment = Segment::fixture("webm/alpha.webm");
    let from = dir.join("in.webm");
    for stated in [None, Some(0), Some(4)] {
        segment.change_tracks(|entry| {
            let mut changed = Vec::new();
            for part in Children::new(entry).flatten() {
                if part.id != MAX_BLOCK_ADDITION_ID {
                    put_bytes(&mut changed, part.id, part.data);
                }
            }
            if let Some(most) = stated {
                put_bytes(&mut changed, MAX_BLOCK_ADDITION_ID, &[most]);
            }
            *entry = changed;
        });
        fs::write(&from, segment.whole()).expect("write");
        let want = additions(&from);
        assert_eq!(want.len(), 25);
        for (container, most) in [
            (Container::WebM, None),
            (
                Container::Mkv,
                Some(stated.filter(|most| *most > 0).unwrap_or(1)),
            ),
        ] {
            let out = dir.join("out");
            run(remux(&from, vec![vp9()], &out, container)).expect("remuxed");
            let got = &read(&out)[0];
            assert_eq!(additions(&out), want);
            let said = got.element(&[MAX_BLOCK_ADDITION_ID]);
            assert_eq!(said, most.map(|most| vec![most]), "{container}, {stated:?}");
        }
    }
}

/// All that the file of a real encoder says of a picture in HDR10. VP9 has no
/// settings of its own that would make room for it.
#[test]
fn a_picture_in_hdr10_keeps_what_is_said_of_it() {
    let dir = support::scratch("webm-hdr10");
    let from = webm("hdr10.webm");
    let want = &read(&from)[0];
    // Cutlass has no name for the place where colours are sampled.
    for id in [ids::MASTERING_METADATA, ids::MAX_CLL, 0x55B7] {
        let path = [ids::VIDEO, ids::COLOUR, id];
        assert!(want.element(&path).is_some(), "{id:x} is in the fixture");
    }
    for container in [Container::WebM, Container::Mkv] {
        let out = dir.join("alone");
        run(remux(&from, vec![vp9()], &out, container)).expect("remuxed");
        same_blocks(&read(&out)[0], want, 0);
    }

    let segment = Segment::fixture("webm/hdr10.webm");
    let mut pieces = vec![segment.init()];
    pieces.extend(segment.clusters().iter().map(|cluster| piece(cluster, 0)));
    assert!(pieces.len() > 3);
    let paths: Vec<_> = (0..pieces.len()).map(|n| dir.join(n.to_string())).collect();
    for (path, bytes) in paths.iter().zip(&pieces) {
        fs::write(path, bytes).expect("write");
    }
    let out = dir.join("joined");
    run(MediaOp::JoinSegments {
        init: Some(paths[0].clone()),
        segments: paths[1..].to_vec(),
        streams: vec![vp9()],
        out: Output::new(&out, Container::WebM),
    })
    .expect("joined");
    same_blocks(&read(&out)[0], want, 0);

    let out = dir.join("merged");
    let sound = (fixture("aac.m4a"), aac(Container::M4a));
    run(merge((&from, vp9()), sound, &out, Container::Mkv)).expect("merged");
    same_blocks(&read(&out)[0], want, 0);
}

/// The fixture in HDR10 with the light of HDR10+ beside every picture, as a
/// WebM has it: under the number 4, and nothing said of it in front.
fn hdr10_plus() -> Segment {
    // The United States, SMPTE, its standard 2094-40, version 1 of it, and one
    // window. What the light in there is like is all zero.
    let light = [&[0xB5, 0, 0x3C, 0, 1, 4, 1, 0x40][..], &[0; 14]].concat();
    let mut more = Vec::new();
    put_uint(&mut more, ids::BLOCK_ADD_ID, 4);
    put_bytes(&mut more, ids::BLOCK_ADDITIONAL, &light);
    let mut beside = Vec::new();
    put_master(&mut beside, ids::BLOCK_MORE, &more);
    let mut segment = Segment::fixture("webm/hdr10.webm");
    for (_, cluster) in segment
        .parts
        .iter_mut()
        .filter(|(id, _)| *id == ids::CLUSTER)
    {
        let mut inside = Vec::new();
        for part in Children::new(cluster).flatten() {
            let mut group = Vec::new();
            match part.id {
                ids::SIMPLE_BLOCK => {
                    let mut block = part.data.to_vec();
                    let is_key = block[3] & 0x80 != 0;
                    block[3] &= 0x7F;
                    put_bytes(&mut group, ids::BLOCK, &block);
                    if !is_key {
                        put_bytes(&mut group, ids::REFERENCE_BLOCK, &[0xFF]);
                    }
                }
                ids::BLOCK_GROUP => group = part.data.to_vec(),
                _ => {
                    put_bytes(&mut inside, part.id, part.data);
                    continue;
                }
            }
            put_master(&mut group, ids::BLOCK_ADDITIONS, &beside);
            put_master(&mut inside, ids::BLOCK_GROUP, &group);
        }
        *cluster = inside;
    }
    segment
}

/// Matroska wants to be told what the number 4 stands for.
#[test]
fn the_light_of_each_picture_in_hdr10_plus_is_announced() {
    let dir = support::scratch("webm-hdr10-plus");
    let (from, out) = (dir.join("in.webm"), dir.join("out"));
    let mut segment = hdr10_plus();
    fs::write(&from, segment.whole()).expect("write");
    let want = additions(&from);
    assert_eq!(want.len(), 25);
    let mapping = vec![0x41, 0xE7, 0x81, 4, 0x41, 0xF0, 0x81, 4];
    let mkv = Container::Mkv;
    let look = |most: Option<u8>, mapping: Option<&Vec<u8>>| {
        assert_eq!(additions(&out), want);
        let got = &read(&out)[0];
        let said = got.element(&[MAX_BLOCK_ADDITION_ID]);
        assert_eq!(said, most.map(|most| vec![most]));
        assert_eq!(got.element(&[BLOCK_ADDITION_MAPPING]).as_ref(), mapping);
    };
    run(remux(&from, vec![vp9()], &out, Container::WebM)).expect("remuxed");
    look(None, None);
    run(remux(&from, vec![vp9()], &out, mkv)).expect("remuxed");
    look(Some(4), Some(&mapping));
    let sound = (fixture("aac.m4a"), aac(Container::M4a));
    run(merge((&from, vp9()), sound, &out, mkv)).expect("merged");
    look(Some(4), Some(&mapping));

    // What says it itself keeps its own words, and says it once.
    let named = [&mapping[..], &[0x41, 0xA4, 0x81, b'x']].concat();
    segment.change_tracks(|entry| put_bytes(entry, BLOCK_ADDITION_MAPPING, &named));
    fs::write(&from, segment.whole()).expect("write");
    run(remux(&from, vec![vp9()], &out, mkv)).expect("remuxed");
    look(Some(4), Some(&named));
    let raw = &read(&out)[0].raw;
    let parts = Children::new(raw).flatten();
    let said = parts.filter(|part| part.id == BLOCK_ADDITION_MAPPING);
    assert_eq!(said.count(), 1);
}

/// Adds an element with these contents to what is said of a picture or a sound.
fn with_more(name: &str, about: u32, id: u32, contents: &[u8]) -> Vec<u8> {
    let mut segment = Segment::fixture(name);
    segment.change_tracks(|entry| {
        let mut more = Vec::new();
        for part in Children::new(entry).flatten() {
            let mut inside = part.data.to_vec();
            if part.id == about {
                put_bytes(&mut inside, id, contents);
            }
            put_bytes(&mut more, part.id, &inside);
        }
        *entry = more;
    });
    segment.whole()
}

/// The mesh a round picture is laid on may take kilobytes. So may what nobody
/// has heard of.
#[test]
fn there_is_room_for_whatever_is_said_of_a_track() {
    const PRIVATE: u32 = 0x7672;
    let dir = support::scratch("webm-room");
    let (path, out) = (dir.join("in"), dir.join("out"));
    for size in [600, 2_000, 300_000] {
        let mut mesh = Vec::new();
        put_bytes(&mut mesh, PRIVATE, &vec![7; size]);
        fs::write(&path, with_more("webm/vp9.webm", ids::VIDEO, 0x7670, &mesh)).expect("write");
        let want = &read(&path)[0];
        for container in [Container::WebM, Container::Mkv] {
            run(remux(&path, vec![vp9()], &out, container)).expect("remuxed");
            same_blocks(&read(&out)[0], want, 0);
            let sound = (webm("opus.webm"), opus());
            run(merge((&path, vp9()), sound, &out, container)).expect("merged");
            same_blocks(&read(&out)[0], want, 0);
        }
        let more = with_more("webm/av.mkv", ids::AUDIO, 0x4ABC, &vec![7; size]);
        fs::write(&path, more).expect("write");
        let sound = MediaOp::ExtractAudio {
            input: Input::new(&path, vec![h264(Container::Mkv), aac(Container::Mkv)]),
            out: Output::new(&out, Container::Mkv),
            convert: None,
        };
        run(sound).expect("taken out");
        same_blocks(&read(&out)[0], &read(&path)[1], 0);
    }

    // Megabytes of it are no description.
    let mesh = vec![7; 5 << 20];
    let error = refused(
        &dir,
        "vast",
        &with_more("webm/av.webm", ids::VIDEO, 0x7670, &mesh),
    );
    assert!(matches!(error, MediaError::InputUnfit { .. }), "{error}");
    assert!(error.to_string().contains("more to say"), "{error}");
}

fn webm(name: &str) -> PathBuf {
    fixture(&format!("webm/{name}"))
}

#[test]
fn picture_and_sound_that_lie_apart_become_one_webm() {
    let dir = support::scratch("webm-merge");
    for (video, desc, audio, sound) in [
        ("vp9.webm", vp9(), "opus.webm", opus()),
        ("vp8.webm", vp8(), "vorbis.webm", vorbis()),
        ("av1.webm", av1(), "opus.webm", opus()),
        ("rotated.webm", vp9(), "vorbis.webm", vorbis()),
    ] {
        for container in [Container::WebM, Container::Mkv] {
            let out = dir.join(format!("{video}.{}", container.extension()));
            let op = merge(
                (webm(video), desc.clone()),
                (webm(audio), sound.clone()),
                &out,
                container,
            );
            let output = run(op).expect("merged");
            assert_eq!(output.streams.len(), 2);
            assert_eq!(output.streams[0].container, Some(container));
            let tracks = read(&out);
            assert_eq!(tracks.len(), 2);
            same_blocks(&tracks[0], &read(&webm(video))[0], 0);
            same_blocks(&tracks[1], &read(&webm(audio))[0], 0);
            assert!(support::webm::cues(&out) >= 2, "{video} can be sought in");
        }
    }
    let left: Vec<_> = support::listing(&dir).into_iter().collect();
    assert_eq!(left.len(), 8, "nothing else is left: {left:?}");
}

/// When the first sound that is to be heard starts, less when the first
/// picture is shown.
fn lead(tracks: &[Track]) -> i64 {
    // The delay is part of a block's time, and it is not heard.
    tracks[1].blocks[0].at - tracks[0].blocks[0].at
}

#[test]
fn what_an_mp4_holds_goes_into_matroska() {
    let dir = support::scratch("mkv-merge");
    let mkv = Container::Mkv;
    let mp4 = |codec: VideoCodec| stream(codec, Container::Mp4);
    let pairs = [
        ("h264.mp4", h264(Container::Mp4), "webm/opus.webm", opus()),
        (
            "h264.frag.mp4",
            h264(Container::Mp4),
            "webm/opus.webm",
            opus(),
        ),
        ("hevc.mp4", mp4(VideoCodec::Hevc), "webm/opus.webm", opus()),
        (
            "av1.mp4",
            mp4(VideoCodec::Av1),
            "webm/vorbis.webm",
            vorbis(),
        ),
        ("webm/vp9.webm", vp9(), "aac.m4a", aac(Container::M4a)),
        ("webm/vp9.webm", vp9(), "aac.frag.m4a", aac(Container::M4a)),
        (
            "h264.mp4",
            h264(Container::Mp4),
            "aac.m4a",
            aac(Container::M4a),
        ),
    ];
    for (number, (video, desc, audio, sound)) in pairs.into_iter().enumerate() {
        let out = dir.join(format!("{number}.mkv"));
        let op = merge((fixture(video), desc), (fixture(audio), sound), &out, mkv);
        run(op).unwrap_or_else(|error| panic!("{video} and {audio}: {error}"));
        let tracks = read(&out);
        for (track, name) in tracks.iter().zip([video, audio]) {
            if name.starts_with("webm/") {
                same_blocks(track, &read(&fixture(name))[0], 0);
                continue;
            }
            let movie = support::read(&fixture(name)).expect("the fixture");
            let want = &movie.tracks[0];
            assert_eq!(track.blocks.len(), want.samples.len());
            assert_eq!(track.entry.codec_private, want.extradata);
            let delay = i64::try_from(track.entry.codec_delay).expect("small");
            let shown = want.shown();
            for ((block, sample), shown) in track.blocks.iter().zip(&want.samples).zip(shown) {
                assert!(block.bytes == sample.payload);
                assert_eq!(block.key, sample.keyframe);
                let off = (block.at - delay) as f64 / 1e9 - shown;
                assert!(off.abs() <= 0.000_501, "{name}: {off} s off");
            }
            // The AAC of the fixtures starts with a frame that is not heard.
            let primed = want.media_start_seconds();
            assert!((delay as f64 / 1e9 - primed).abs() < 1e-6 || want.is_video());
        }
        // One fixture says that its picture is shown two pictures late.
        let late = if video == "h264.frag.mp4" { 80 * MS } else { 0 };
        let lead = lead(&tracks) + late;
        assert!(lead.abs() <= MS, "{video} and {audio}: {lead}");
    }
}

#[test]
fn a_file_goes_from_one_container_to_the_other() {
    let dir = support::scratch("webm-remux");
    let both = vec![vp9(), opus()];
    let mkv = dir.join("out.mkv");
    run(remux(&webm("av.webm"), both.clone(), &mkv, Container::Mkv)).expect("remuxed");
    let back = dir.join("back.webm");
    let named = both
        .into_iter()
        .map(|desc| desc.in_container(Container::Mkv));
    run(remux(&mkv, named.collect(), &back, Container::WebM)).expect("remuxed back");
    let want = read(&webm("av.webm"));
    for file in [&mkv, &back] {
        for (got, want) in read(file).iter().zip(&want) {
            same_blocks(got, want, 0);
        }
    }
    let kind = |path: &Path| fs::read(path).expect("read")[..64].to_vec();
    let says = |head: &[u8], word: &[u8]| head.windows(word.len()).any(|part| part == word);
    assert!(says(&kind(&mkv), b"matroska") && says(&kind(&back), b"webm"));

    // H.264 and AAC, whose first picture is not at the start of the file.
    let from = webm("av.mkv");
    let streams = vec![h264(Container::Mkv), aac(Container::Mkv)];
    let out = dir.join("h264.mkv");
    run(remux(&from, streams, &out, Container::Mkv)).expect("remuxed");
    for (got, want) in read(&out).iter().zip(&read(&from)) {
        same_blocks(got, want, 0);
    }
}

#[test]
fn an_mp4_goes_into_matroska_whole() {
    let dir = support::scratch("mkv-remux");
    for name in ["av.mp4", "av.frag.mp4", "rotated.mp4"] {
        let out = dir.join("out.mkv");
        let streams = vec![h264(Container::Mp4), aac(Container::Mp4)];
        run(remux(&fixture(name), streams, &out, Container::Mkv)).expect("remuxed");
        let movie = support::read(&fixture(name)).expect("the fixture");
        for (track, want) in read(&out).iter().zip(&movie.tracks) {
            assert_eq!(track.blocks.len(), want.samples.len());
            let delay = track.entry.codec_delay as f64 / 1e9;
            for (block, shown) in track.blocks.iter().zip(want.shown()) {
                assert!((block.at as f64 / 1e9 - delay - shown).abs() <= 0.000_501);
            }
        }
    }
}

#[test]
fn the_sound_is_taken_out_as_it_is() {
    let dir = support::scratch("webm-extract");
    for (from, streams, container) in [
        ("webm/av.webm", vec![vp9(), opus()], Container::WebM),
        ("webm/av.webm", vec![vp9(), opus()], Container::Mkv),
        ("webm/opus.webm", vec![opus()], Container::WebM),
        ("webm/vorbis.webm", vec![vorbis()], Container::WebM),
        (
            "webm/av.mkv",
            vec![h264(Container::Mkv), aac(Container::Mkv)],
            Container::Mkv,
        ),
    ] {
        let out = dir.join("out");
        let op = MediaOp::ExtractAudio {
            input: Input::new(fixture(from), streams),
            out: Output::new(&out, container),
            convert: None,
        };
        let output = run(op).expect("taken out");
        assert_eq!(output.streams.len(), 1, "{from}");
        let got = read(&out);
        let want = read(&fixture(from));
        let want = want.iter().find(|track| track.codec().starts_with("A_"));
        same_blocks(&got[0], want.expect("a sound track"), 0);
        assert!(support::webm::cues(&out) >= 1);
    }
}

/// Joins pieces of a stream with VP9 and Opus.
fn join(dir: &Path, init: Option<&[u8]>, pieces: &[Vec<u8>]) -> Result<Vec<Track>, MediaError> {
    let write = |name: String, bytes: &[u8]| {
        let path = dir.join(name);
        fs::write(&path, bytes).expect("write");
        path
    };
    let segments = pieces.iter().enumerate();
    let segments = segments.map(|(n, bytes)| write(format!("{n}.piece"), bytes));
    let out = dir.join("out.webm");
    run(MediaOp::JoinSegments {
        segments: segments.collect(),
        init: init.map(|bytes| write("init".into(), bytes)),
        streams: vec![vp9(), opus()],
        out: Output::new(&out, Container::WebM),
    })?;
    Ok(read(&out))
}

#[test]
fn the_pieces_of_a_stream_are_joined() {
    let dir = support::scratch("webm-join");
    let segment = Segment::fixture("webm/av.webm");
    let want = read(&webm("av.webm"));
    let pieces: Vec<_> = segment.clusters().iter().map(|c| piece(c, 0)).collect();
    assert!(pieces.len() >= 3, "the fixture has {} pieces", pieces.len());

    let same = |tracks: &[Track], later: i64| {
        for (got, want) in tracks.iter().zip(&want) {
            assert_eq!(got.blocks.len(), want.blocks.len());
            for (got, want) in got.blocks.iter().zip(&want.blocks) {
                assert!(got.bytes == want.bytes);
                assert!((got.at - want.at - later).abs() <= MS / 2);
            }
        }
    };
    same(
        &join(&dir, Some(&segment.init()), &pieces).expect("joined"),
        0,
    );

    // The description in front of the first piece, or of every one.
    let mut led = pieces.clone();
    led[0] = [segment.init(), led[0].clone()].concat();
    same(&join(&dir, None, &led).expect("joined"), 0);
    let all: Vec<_> = pieces
        .iter()
        .map(|piece| [segment.init(), piece.clone()].concat())
        .collect();
    same(&join(&dir, None, &all).expect("joined"), 0);

    // An empty piece, and a stream that has run for an hour.
    let mut late: Vec<_> = segment
        .clusters()
        .iter()
        .map(|cluster| piece(cluster, 3_600_000))
        .collect();
    late.insert(1, Vec::new());
    same(
        &join(&dir, Some(&segment.init()), &late).expect("joined"),
        0,
    );
}

/// The pieces of a stream are clusters, and what is missing at the end of one
/// can be whole blocks.
#[test]
fn a_piece_that_is_cut_short_is_refused_wherever_that_is() {
    let dir = support::scratch("webm-cut-piece");
    let segment = Segment::fixture("webm/av.webm");
    let init = segment.init();
    let pieces: Vec<_> = segment.clusters().iter().map(|c| piece(c, 0)).collect();
    let led = |piece: &[u8]| [&init[..], piece].concat();
    let refused = |init: Option<&[u8]>, pieces: &[Vec<u8>], bad: &str, what: &str| {
        let error = join(&dir, init, pieces).err();
        let error = error.unwrap_or_else(|| panic!("{what} was taken"));
        assert!(
            matches!(error, MediaError::InputUnreadable { .. }),
            "{what}: {error}"
        );
        assert!(error.to_string().contains(bad), "{what}: {error}");
        assert!(!dir.join("out.webm").exists(), "{what}: an output is left");
    };
    for number in 0..pieces.len() {
        let bad = format!("{number}.piece");
        for len in 1..pieces[number].len() {
            let mut cut = pieces.clone();
            cut[number].truncate(len);
            refused(Some(&init), &cut, &bad, &format!("{len} bytes of {number}"));
        }
        // The same with a description in front of every piece.
        let all: Vec<_> = pieces.iter().map(|piece| led(piece)).collect();
        for len in (init.len() + 1..all[number].len()).step_by(7) {
            let mut cut = all.clone();
            cut[number].truncate(len);
            refused(None, &cut, &bad, &format!("{len} bytes of {number}, led"));
        }
    }
}

/// The start of a file that is served in pieces says how long the whole is.
#[test]
fn the_size_a_stream_states_is_not_that_of_a_piece() {
    let dir = support::scratch("webm-stated");
    let whole = Segment::fixture("webm/av.webm").whole();
    let segment = Segment::of(&whole);
    let clusters: Vec<_> = segment.clusters().iter().map(|c| piece(c, 0)).collect();
    let media: usize = clusters.iter().map(Vec::len).sum();
    let start = &whole[..whole.len() - media];
    let want = times(&read(&webm("av.webm")));
    let joined = |init, pieces: &[Vec<u8>]| times(&join(&dir, init, pieces).expect("joined"));
    assert_eq!(joined(Some(start), &clusters), want);
    let all: Vec<_> = clusters.iter().map(|c| [start, c].concat()).collect();
    assert_eq!(joined(None, &all), want);

    // One that is a file of its own is held to its size.
    let mut files: Vec<_> = (0..clusters.len())
        .map(|number| {
            let mut one = segment.clone();
            let mut at = 0;
            one.parts.retain(|(id, _)| {
                at += usize::from(*id == ids::CLUSTER);
                *id != ids::CLUSTER || at == number + 1
            });
            one.whole()
        })
        .collect();
    assert_eq!(joined(None, &files), want);
    let len = files[1].len() - clusters[1].len();
    files[1].truncate(len);
    let error = join(&dir, None, &files).expect_err("refused");
    assert!(error.to_string().contains("cut short"), "{error}");
}

/// When the blocks of both tracks are shown, in milliseconds.
fn times(tracks: &[Track]) -> [Vec<i64>; 2] {
    let of = |track: &Track| track.blocks.iter().map(|block| block.at / MS).collect();
    [of(&tracks[0]), of(&tracks[1])]
}

#[test]
fn a_clock_that_breaks_between_pieces_is_mended_for_both_tracks() {
    let dir = support::scratch("webm-clock");
    let segment = Segment::fixture("webm/av.webm");
    let init = segment.init();
    let clusters = segment.clusters();
    let straight: Vec<_> = clusters.iter().map(|c| piece(c, 0)).collect();
    let want = times(&join(&dir, Some(&init), &straight).expect("joined"));

    // A clock that starts again with the second piece, and one that leaps by
    // an hour, are closed up.
    for leap in [None, Some(3_600_000)] {
        let pieces: Vec<_> = clusters
            .iter()
            .enumerate()
            .map(|(n, cluster)| match (n, leap) {
                (0, _) => piece(cluster, 0),
                (_, Some(leap)) => piece(cluster, leap),
                (_, None) => piece(cluster, -cluster_time(clusters[1])),
            })
            .collect();
        let got = times(&join(&dir, Some(&init), &pieces).expect("joined"));
        for (got, want) in got.iter().zip(&want) {
            assert_eq!(got.len(), want.len());
            let off: Vec<_> = got.iter().zip(want).map(|(a, b)| a - b).collect();
            assert!(off.iter().all(|off| off.abs() <= 25), "{leap:?}: {off:?}");
        }
        // The distance between the two is the same in every piece.
        let apart = |times: &[Vec<i64>; 2]| {
            let picture = times[0].last().expect("pictures");
            picture - times[1].last().expect("sound")
        };
        assert!((apart(&got) - apart(&want)).abs() <= 1, "{leap:?}");
    }

    // A piece that is missing leaves a hole of its length.
    let mut holed = straight.clone();
    holed.remove(1);
    let got = times(&join(&dir, Some(&init), &holed).expect("joined"));
    assert_eq!(got[0].last(), want[0].last());

    // The same inside one file can't be told from damage.
    let mut whole = segment.clone();
    let again = whole.parts.clone();
    whole.parts.extend(again);
    let path = dir.join("again.webm");
    fs::write(&path, whole.whole()).expect("write");
    let error = run(remux(
        &path,
        vec![vp9(), opus()],
        &dir.join("again.mkv"),
        Container::Mkv,
    ))
    .expect_err("refused");
    assert!(
        error.to_string().contains("start again part-way"),
        "{error}"
    );
}

fn cluster_time(cluster: &[u8]) -> i64 {
    let mut parts = Children::new(cluster).flatten();
    let time = parts
        .find(|part| part.id == ids::TIMESTAMP)
        .expect("a time");
    let time = cutlass_matroska::ebml::uint(time.id, time.data).expect("a number");
    i64::try_from(time).expect("small")
}

/// The error of a remux of these bytes.
fn refused(dir: &Path, name: &str, bytes: &[u8]) -> MediaError {
    let path = dir.join(name);
    fs::write(&path, bytes).expect("write");
    let out = dir.join("out.mkv");
    let error = run(remux(&path, vec![vp9(), opus()], &out, Container::Mkv));
    let error = error.err().unwrap_or_else(|| panic!("{name} was taken"));
    assert!(!out.exists(), "{name}: an output is left");
    let left = support::listing(dir);
    assert!(left.iter().all(|name| !name.ends_with(".part")), "{left:?}");
    error
}

/// A `ContentEncodings` with one step of this kind.
fn encodings(kind: u64, inside: &[(u32, &[u8])]) -> Vec<u8> {
    let mut one = Vec::new();
    put_uint(&mut one, ids::CONTENT_ENCODING_TYPE, kind);
    for (id, contents) in inside {
        put_master(&mut one, *id, contents);
    }
    let mut out = Vec::new();
    put_master(&mut out, ids::CONTENT_ENCODING, &one);
    out
}

#[test]
fn an_encrypted_file_is_protected_and_not_touched() {
    let dir = support::scratch("webm-encrypted");
    let mut algorithm = Vec::new();
    put_uint(&mut algorithm, 0x47E1, 5);
    put_bytes(&mut algorithm, 0x47E2, &[7; 16]);
    let locked = encodings(1, &[(ids::CONTENT_ENCRYPTION, &algorithm)]);
    // Encrypted and then packed: that it is encrypted counts.
    let mut packed = encodings(0, &[(ids::CONTENT_COMPRESSION, &[])]);
    packed.extend(&locked);
    for (name, encodings) in [("locked", &locked), ("packed", &packed)] {
        for container in [Container::WebM, Container::Mkv] {
            let mut segment = Segment::fixture("webm/av.webm");
            segment.change_tracks(|entry| put_master(entry, ids::CONTENT_ENCODINGS, encodings));
            let path = dir.join(format!("{name}.webm"));
            fs::write(&path, segment.whole()).expect("write");
            let out = dir.join("out");
            let streams = vec![vp9(), opus()];
            let error = run(remux(&path, streams, &out, container)).expect_err("refused");
            assert!(
                matches!(&error, MediaError::Protected { .. }),
                "{name}: {error}"
            );
            assert!(!out.exists());
        }
    }

    // Packed alone is not protected, and not read either.
    let mut segment = Segment::fixture("webm/av.webm");
    let zlib = encodings(0, &[(ids::CONTENT_COMPRESSION, &[])]);
    segment.change_tracks(|entry| put_master(entry, ids::CONTENT_ENCODINGS, &zlib));
    let error = refused(&dir, "zlib.webm", &segment.whole());
    assert!(matches!(error, MediaError::InputUnfit { .. }), "{error}");
    assert!(error.to_string().contains("packed"), "{error}");
}

#[test]
fn a_bad_input_is_named_and_leaves_nothing() {
    let dir = support::scratch("webm-bad");
    let whole = fs::read(webm("av.webm")).expect("the fixture");
    let twice = whole.repeat(2);
    let mut damaged = whole.clone();
    // The size of the segment stays, and its contents end early.
    damaged.truncate(whole.len() / 2);
    for (name, bytes, is_damage, words) in [
        ("cut", &damaged[..], true, "cut short"),
        ("twice", &twice, false, "several files"),
        ("empty", b"", true, "neither"),
        (
            "page",
            b"<!doctype html><title>Sorry</title>",
            true,
            "neither",
        ),
        ("ogg", b"OggS\0\x02 and more of it here", true, "cut short"),
    ] {
        let error = refused(&dir, name, bytes);
        let unreadable = matches!(error, MediaError::InputUnreadable { .. });
        let unfit = matches!(error, MediaError::InputUnfit { .. });
        assert_eq!(
            (unreadable, unfit),
            (is_damage, !is_damage),
            "{name}: {error}"
        );
        assert!(error.to_string().contains(words), "{name}: {error}");
        assert!(error.to_string().contains(name), "{error}");
    }

    // A piece without the one that describes it.
    let segment = Segment::fixture("webm/av.webm");
    let pieces: Vec<_> = segment.clusters().iter().map(|c| piece(c, 0)).collect();
    let error = join(&dir, None, &pieces).expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("describes the stream is missing"),
        "{error}"
    );
    // A piece that is none, and one of another stream.
    let mut strange = pieces.clone();
    strange[1] = b"<html>not found</html>".to_vec();
    let error = join(&dir, Some(&segment.init()), &strange).expect_err("refused");
    assert!(error.to_string().contains("1.piece"), "{error}");
    let other = Segment::fixture("webm/vp9.webm");
    strange[1] = [other.init(), pieces[1].clone()].concat();
    let error = join(&dir, Some(&segment.init()), &strange).expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("otherwise than the pieces before"),
        "{error}"
    );

    // What is in the file counts, not what it is said to hold.
    let op = merge(
        (webm("vp9.webm"), vp9()),
        (webm("av1.webm"), opus()),
        &dir.join("x"),
        Container::WebM,
    );
    let error = run(op).expect_err("refused");
    assert!(error.to_string().contains("no audio track"), "{error}");
    let missing = remux(
        &dir.join("nowhere"),
        vec![vp9()],
        &dir.join("x"),
        Container::WebM,
    );
    assert!(matches!(run(missing), Err(MediaError::InputMissing { .. })));
}

#[test]
fn an_input_may_be_the_other_kind_of_file() {
    let dir = support::scratch("webm-named");
    // An MP4 that is said to be a WebM file, and the other way round.
    let out = dir.join("out.mkv");
    let op = merge(
        (fixture("av1.mp4"), av1()),
        (webm("opus.webm"), opus()),
        &out,
        Container::WebM,
    );
    run(op).expect("read for what it is");
    assert_eq!(read(&out)[0].codec(), "V_AV1");
    let op = merge(
        (webm("av1.webm"), stream(VideoCodec::Av1, Container::Mp4)),
        (webm("opus.webm"), opus()),
        &out,
        Container::WebM,
    );
    run(op).expect("read for what it is");
    // One that holds what the output can't.
    let op = merge(
        (fixture("h264.mp4"), av1()),
        (webm("opus.webm"), opus()),
        &out,
        Container::WebM,
    );
    let error = run(op).expect_err("refused");
    assert!(matches!(error, MediaError::InputUnfit { .. }), "{error}");
    assert!(
        error.to_string().contains("which WebM can't hold"),
        "{error}"
    );
}

#[test]
fn the_operations_word_on_a_language_counts() {
    let dir = support::scratch("webm-language");
    let texts = |track: &Track| {
        [ids::LANGUAGE, ids::LANGUAGE_BCP47].map(|id| {
            let text = track.element(&[id])?;
            Some(String::from_utf8(text).expect("text"))
        })
    };
    let some = |text: &str| Some(text.to_owned());
    for (said, container, wanted, told) in [
        (None, Container::WebM, [some("fra"), None], some("fr")),
        (Some("de"), Container::WebM, [some("deu"), None], some("de")),
        (
            Some("pt-BR"),
            Container::Mkv,
            [some("por"), some("pt-BR")],
            some("pt-BR"),
        ),
    ] {
        let out = dir.join("out");
        let sound = match said {
            Some(tag) => opus().with_language(tag),
            None => opus(),
        };
        let op = merge(
            (webm("vp9.webm"), vp9()),
            (webm("opus.webm"), sound),
            &out,
            container,
        );
        let output = run(op).expect("merged");
        assert_eq!(texts(&read(&out)[1]), wanted);
        assert_eq!(output.streams[1].language, told);
    }
}

/// A picture track without lengths of its own, with times that vary.
#[test]
fn a_length_nobody_states_is_not_made_up() {
    let dir = support::scratch("webm-lengths");
    let mut segment = Segment::fixture("webm/vp9.webm");
    segment.change_tracks(without_a_usual_length);
    let path = dir.join("in.webm");
    fs::write(&path, segment.whole()).expect("write");
    let out = dir.join("out.webm");
    run(remux(&path, vec![vp9()], &out, Container::WebM)).expect("remuxed");
    let (got, want) = (read(&out), read(&path));
    assert!(want[0].blocks.iter().any(|block| block.lasts.is_none()));
    same_blocks(&got[0], &want[0], 0);
}

/// A file with these packets of the one track that a fixture has, at these
/// milliseconds. No block says how long it lasts, and the last says how much of
/// it is not to be heard.
fn silent_at_the_end(name: &str, times: &[i16], silent: i64) -> Segment {
    let mut segment = Segment::fixture(&format!("webm/{name}"));
    let packets = read(&webm(name))[0].blocks.clone();
    assert_eq!(packets.len(), times.len());
    let mut cluster = Vec::new();
    put_uint(&mut cluster, ids::TIMESTAMP, 0);
    for (number, (packet, at)) in packets.iter().zip(times).enumerate() {
        let is_last = number + 1 == packets.len();
        let mut block = vec![0x81];
        block.extend(at.to_be_bytes());
        block.push(if is_last { 0 } else { 0x80 });
        block.extend(&packet.bytes);
        if is_last {
            let mut group = Vec::new();
            put_bytes(&mut group, ids::BLOCK, &block);
            put_bytes(&mut group, ids::DISCARD_PADDING, &silent.to_be_bytes());
            put_master(&mut cluster, ids::BLOCK_GROUP, &group);
        } else {
            put_bytes(&mut cluster, ids::SIMPLE_BLOCK, &block);
        }
    }
    segment.parts.retain(|(id, _)| *id != ids::CLUSTER);
    segment.parts.push((ids::CLUSTER, cluster));
    segment.change_tracks(without_a_usual_length);
    segment
}

fn without_a_usual_length(entry: &mut Vec<u8>) {
    let mut without = Vec::new();
    for part in Children::new(entry).flatten() {
        if part.id != ids::DEFAULT_DURATION {
            put_bytes(&mut without, part.id, part.data);
        }
    }
    *entry = without;
}

/// Packets of Vorbis are of two lengths, and none says of which.
fn uneven_vorbis() -> Segment {
    let blocks = &read(&webm("vorbis.webm"))[0].blocks;
    let times = blocks.iter().map(|block| block.at / MS);
    let second = blocks[1].at / MS;
    let times = times.map(|at| (at - second + 3).max(0));
    let times: Vec<_> = times.map(|at| i16::try_from(at).expect("small")).collect();
    // 720 samples.
    silent_at_the_end("vorbis.webm", &times, 15 * MS)
}

#[test]
fn what_is_silent_at_the_end_of_vorbis_is_taken_off_its_last_packet() {
    let dir = support::scratch("webm-vorbis-end");
    let (path, out) = (dir.join("in.webm"), dir.join("out"));
    fs::write(&path, uneven_vorbis().indexed()).expect("write");
    let want = discards(&path);
    assert_eq!(want.iter().flatten().count(), 1);
    for container in [Container::WebM, Container::Mkv] {
        run(remux(&path, vec![vorbis()], &out, container)).expect("remuxed");
        assert_eq!(discards(&out), want);
        same_blocks(&read(&out)[0], &read(&path)[0], 0);
    }
}

/// The packets of the fixture with nothing said of their lengths but by
/// themselves.
fn opus_without_lengths() -> Segment {
    let times: Vec<i16> = (0..).step_by(20).take(51).collect();
    // 648 samples.
    silent_at_the_end("opus.webm", &times, 13_500_000)
}

/// Whether the file has an index, or a size for its clusters.
#[test]
fn what_is_silent_at_the_end_of_opus_stays_so() {
    let dir = support::scratch("webm-opus-end");
    let (path, out) = (dir.join("in.webm"), dir.join("out"));
    let segment = opus_without_lengths();
    fs::write(&path, segment.whole()).expect("write");
    let want = discards(&path);
    assert_eq!(want.last(), Some(&Some(13_500_000)));
    let mut live = segment.init();
    put_id(&mut live, ids::CLUSTER);
    live.extend(UNKNOWN_SIZE);
    live.extend(segment.clusters()[0]);
    for (name, bytes) in [
        ("indexed", segment.indexed()),
        ("plain", segment.whole()),
        ("live", live),
    ] {
        fs::write(&path, bytes).expect("write");
        for container in [Container::WebM, Container::Mkv] {
            run(remux(&path, vec![opus()], &out, container)).expect("remuxed");
            assert_eq!(discards(&out), want, "{name}");
            let last = read(&out)[0].blocks.last().and_then(|block| block.lasts);
            assert!(matches!(last, Some(6_000_000 | 7_000_000)), "{name}");
        }
    }
}

/// Every piece may end with something that is not to be heard: Opus says so of
/// any packet, and of other sound only the end of the file counts.
#[test]
fn what_is_silent_at_the_end_of_a_piece_stays_so() {
    let dir = support::scratch("webm-piece-end");
    let out = dir.join("out");
    for (segment, desc, step) in [
        (opus_without_lengths(), opus(), 1020),
        (uneven_vorbis(), vorbis(), 1000),
    ] {
        let init = dir.join("init");
        fs::write(&init, segment.init()).expect("write");
        let pieces: Vec<_> = (0..3)
            .map(|number| {
                let path = dir.join(number.to_string());
                fs::write(&path, piece(segment.clusters()[0], number * step)).expect("write");
                path
            })
            .collect();
        run(MediaOp::JoinSegments {
            init: Some(init),
            segments: pieces,
            streams: vec![desc.clone()],
            out: Output::new(&out, Container::WebM),
        })
        .expect("joined");
        let path = dir.join("one");
        fs::write(&path, segment.whole()).expect("write");
        let one = discards(&path);
        let mut want = one.repeat(3);
        if desc == vorbis() {
            let last = want.len() - one.len();
            want[..last].fill(None);
        }
        assert_eq!(discards(&out), want, "{desc:?}");
    }
}

/// A file whose sound is over in its first cluster, with 5 ms at its end that
/// are not to be heard. Behind the second of the fixture come so many more
/// pictures of so many bytes, one a second.
fn sound_that_is_over(pictures: u64, size: usize) -> Segment {
    let mut segment = Segment::fixture("webm/av.webm");
    let clusters = segment.clusters().into_iter().map(<[u8]>::to_vec);
    let mut clusters: Vec<_> = clusters.collect();
    let (last, rest) = clusters.split_last_mut().expect("clusters");
    // The last block of sound in the first of them says so, and those behind
    // it have none.
    let is_sound = |part: &[u8]| part.first() == Some(&0x82);
    for cluster in rest[1..].iter_mut().chain([last]) {
        let mut inside = Vec::new();
        for part in Children::new(cluster).flatten() {
            let block = match part.id {
                ids::BLOCK_GROUP => Children::new(part.data).flatten().next(),
                _ => Some(part),
            };
            if !block.is_some_and(|block| is_sound(block.data)) {
                put_bytes(&mut inside, part.id, part.data);
            }
        }
        *cluster = inside;
    }
    let parts: Vec<_> = Children::new(&rest[0])
        .flatten()
        .map(|part| (part.id, part.data.to_vec()))
        .collect();
    let end = parts.iter().rposition(|(_, block)| is_sound(block));
    let mut first = Vec::new();
    for (number, (id, contents)) in parts.iter().enumerate() {
        if Some(number) == end {
            let mut group = Vec::new();
            put_bytes(&mut group, ids::BLOCK, contents);
            put_bytes(&mut group, ids::DISCARD_PADDING, &(5 * MS).to_be_bytes());
            put_master(&mut first, ids::BLOCK_GROUP, &group);
        } else {
            put_bytes(&mut first, *id, contents);
        }
    }
    rest[0] = first;
    segment.parts.retain(|(id, _)| *id != ids::CLUSTER);
    let clusters = clusters.into_iter().map(|cluster| (ids::CLUSTER, cluster));
    segment.parts.extend(clusters);
    segment.change_tracks(without_a_usual_length);
    let mut block = vec![0x81, 0, 0, 0x80];
    block.extend(&read(&webm("av.webm"))[0].blocks[0].bytes);
    block.resize(size.max(block.len()), 0);
    for second in 1..=pictures {
        let mut cluster = Vec::new();
        put_uint(&mut cluster, ids::TIMESTAMP, second * 1000);
        put_bytes(&mut cluster, ids::SIMPLE_BLOCK, &block);
        segment.parts.push((ids::CLUSTER, cluster));
    }
    segment
}

/// The sound may be over long before the picture is.
#[test]
fn the_end_of_the_sound_is_found_before_the_last_cluster() {
    let dir = support::scratch("webm-early-end");
    let (path, out) = (dir.join("in.webm"), dir.join("out.webm"));
    for pictures in [0, 100] {
        let segment = sound_that_is_over(pictures, 0);
        for bytes in [segment.indexed(), segment.whole()] {
            fs::write(&path, bytes).expect("write");
            assert_eq!(discards(&path).iter().flatten().count(), 1);
            run(remux(&path, vec![vp9(), opus()], &out, Container::WebM)).expect("remuxed");
            let found: Vec<_> = discards(&out).into_iter().flatten().collect();
            assert_eq!(found, [5 * MS], "{pictures}");
        }
    }
}

/// The last of the sound does not wait for the end of the picture: a player that
/// reads straight on would miss it. The writer holds 64 MB for it at most.
#[test]
fn sound_that_is_over_stays_in_its_place() {
    let dir = support::scratch("webm-long-after");
    let (path, out) = (dir.join("in.webm"), dir.join("out.webm"));
    fs::write(&path, sound_that_is_over(80, 1 << 20).whole()).expect("write");
    run(remux(&path, vec![vp9(), opus()], &out, Container::WebM)).expect("remuxed");
    let found: Vec<_> = discards(&out).into_iter().flatten().collect();
    assert_eq!(found, [5 * MS]);
    // The tracks of the blocks in the order they lie in.
    let segment = Segment::of(&fs::read(&out).expect("read"));
    let mut order = Vec::new();
    for cluster in segment.clusters() {
        for part in Children::new(cluster).flatten() {
            let block = match part.id {
                ids::BLOCK_GROUP => Children::new(part.data).flatten().next(),
                ids::SIMPLE_BLOCK => Some(part),
                _ => None,
            };
            order.extend(block.map(|block| block.data[0] & 0x7F));
        }
    }
    let last = order.iter().rposition(|track| *track == 2).expect("sound");
    // Behind it are the rest of the second it is in, and the 80.
    assert!(order.len() - last > 81, "{last} of {}", order.len());
    for path in [path, out] {
        fs::remove_file(path).expect("remove");
    }
}

/// What a recorder writes that does not know how long it will go on: a segment
/// and clusters without a size.
#[test]
fn a_live_file_without_sizes_is_read_to_its_end() {
    let dir = support::scratch("webm-live");
    let segment = Segment::fixture("webm/av.webm");
    let mut bytes = segment.init();
    for cluster in segment.clusters() {
        put_id(&mut bytes, ids::CLUSTER);
        bytes.extend(UNKNOWN_SIZE);
        bytes.extend(cluster);
    }
    let path = dir.join("live.webm");
    fs::write(&path, bytes).expect("write");
    let out = dir.join("out.webm");
    run(remux(&path, vec![vp9(), opus()], &out, Container::WebM)).expect("remuxed");
    let want = read(&webm("av.webm"));
    for (got, want) in read(&out).iter().zip(&want) {
        assert_eq!(got.blocks.len(), want.blocks.len());
        for (got, want) in got.blocks.iter().zip(&want.blocks) {
            assert!(got.bytes == want.bytes);
            assert!((got.at - want.at).abs() <= MS / 2);
        }
    }
    assert!(support::webm::cues(&out) >= 1);
}

/// Several packets in one block, of which the file gives a time to the first.
#[test]
fn packets_that_share_a_block_get_a_time_each() {
    let dir = support::scratch("webm-laced");
    let mut segment = Segment::fixture("webm/opus.webm");
    let packets = read(&webm("opus.webm"))[0].blocks.clone();
    let mut cluster = Vec::new();
    put_uint(&mut cluster, ids::TIMESTAMP, 0);
    for (number, pair) in packets.as_chunks::<2>().0.iter().enumerate() {
        let mut block = vec![0x81];
        let at = i16::try_from(number * 40).expect("small");
        block.extend(at.to_be_bytes());
        // Sizes in the way of Xiph: one more packet than the 1, and how long
        // the first of them is.
        block.extend([0x82, 1]);
        let mut size = pair[0].bytes.len();
        while size >= 255 {
            block.push(255);
            size -= 255;
        }
        block.push(u8::try_from(size).expect("small"));
        block.extend(&pair[0].bytes);
        block.extend(&pair[1].bytes);
        put_bytes(&mut cluster, ids::SIMPLE_BLOCK, &block);
    }
    segment.parts.retain(|(id, _)| *id != ids::CLUSTER);
    segment.parts.push((ids::CLUSTER, cluster));
    let path = dir.join("laced.webm");
    fs::write(&path, segment.whole()).expect("write");
    let out = dir.join("out.webm");
    run(remux(&path, vec![opus()], &out, Container::WebM)).expect("remuxed");
    let got = &read(&out)[0].blocks;
    assert_eq!(got.len(), packets.len() / 2 * 2);
    for (number, (got, want)) in got.iter().zip(&packets).enumerate() {
        assert!(got.bytes == want.bytes, "{number}");
        let at = i64::try_from(number).expect("small") * 20 * MS;
        assert_eq!(got.at, at, "{number}");
    }
}

/// The same packets with the last three in one block, which says how long they
/// are together, if at all, and what of them is not to be heard. In front of
/// them are three more that share a block, of which the same is said, if that
/// is wanted.
fn opus_that_shares(lengths: Option<u64>, is_silent_inside: bool) -> Segment {
    let mut segment = opus_without_lengths();
    let packets = read(&webm("opus.webm"))[0].blocks.clone();
    let mut cluster = Vec::new();
    put_uint(&mut cluster, ids::TIMESTAMP, 0);
    let single = |cluster: &mut Vec<u8>, number: usize| {
        let at = i16::try_from(number * 20).expect("small");
        let block = [
            &[0x81][..],
            &at.to_be_bytes(),
            &[0x80],
            &packets[number].bytes,
        ]
        .concat();
        put_bytes(cluster, ids::SIMPLE_BLOCK, &block);
    };
    let shared = |cluster: &mut Vec<u8>, number: usize| {
        let at = i16::try_from(number * 20).expect("small");
        let three = &packets[number..number + 3];
        // Sizes in the way of Xiph.
        let mut block = [&[0x81][..], &at.to_be_bytes(), &[0x02, 2]].concat();
        for packet in &three[..2] {
            block.push(u8::try_from(packet.bytes.len()).expect("small"));
        }
        three.iter().for_each(|packet| block.extend(&packet.bytes));
        let mut group = Vec::new();
        put_bytes(&mut group, ids::BLOCK, &block);
        if let Some(length) = lengths {
            put_uint(&mut group, ids::BLOCK_DURATION, length);
        }
        let silent = 13_500_000i64.to_be_bytes();
        put_bytes(&mut group, ids::DISCARD_PADDING, &silent);
        put_master(cluster, ids::BLOCK_GROUP, &group);
    };
    (0..20).for_each(|number| single(&mut cluster, number));
    if is_silent_inside {
        shared(&mut cluster, 20);
    } else {
        (20..23).for_each(|number| single(&mut cluster, number));
    }
    (23..48).for_each(|number| single(&mut cluster, number));
    shared(&mut cluster, 48);
    segment.parts.retain(|(id, _)| *id != ids::CLUSTER);
    segment.parts.push((ids::CLUSTER, cluster));
    segment
}

/// Only the last of the packets that share a block ends with something that is
/// not to be heard, and the others are whole.
#[test]
fn what_is_silent_in_a_shared_block_is_taken_off_its_last_packet() {
    let dir = support::scratch("webm-shared-end");
    let (path, out) = (dir.join("in.webm"), dir.join("out"));
    for (lengths, is_silent_inside) in [(None, false), (Some(46), false), (Some(46), true)] {
        let segment = opus_that_shares(lengths, is_silent_inside);
        fs::write(&path, segment.whole()).expect("write");
        for container in [Container::WebM, Container::Mkv] {
            run(remux(&path, vec![opus()], &out, container)).expect("remuxed");
            let got = &read(&out)[0].blocks;
            assert_eq!(got.len(), 51);
            for (number, got) in (0..).zip(got) {
                assert_eq!(got.at, number * 20 * MS, "{lengths:?}, {number}");
            }
            let found = discards(&out).into_iter().enumerate();
            let found = found.filter_map(|(number, silent)| Some((number, silent?)));
            let found: Vec<_> = found.collect();
            assert_eq!(found.last(), Some(&(50, 13_500_000)), "{lengths:?}");
            // In the middle the length of the block says it, to a millisecond.
            match (&found[..found.len() - 1], is_silent_inside) {
                ([], false) => {}
                ([(22, silent)], true) => assert!((silent - 13_500_000).abs() <= MS),
                (other, _) => panic!("{lengths:?}: {other:?}"),
            }
        }
    }
}

/// Packets that do not even say themselves how long they are, behind a time
/// that is far out. What is guessed for each adds up.
#[test]
fn packets_that_share_a_block_far_out_are_damage() {
    let dir = support::scratch("webm-far-out");
    let mut segment = Segment::fixture("webm/opus.webm");
    let first = read(&webm("opus.webm"))[0].blocks[0].bytes.clone();
    let mut block = vec![0x81, 0, 0, 0x80];
    block.extend(first);
    // Ten packets of one byte each.
    let mut lace = vec![0x81, 0, 0, 0x84, 9];
    lace.extend([0xFF; 10]);
    segment.parts.retain(|(id, _)| *id != ids::CLUSTER);
    for (time, block) in [(0, block), ((1 << 61) / 1_000_000, lace)] {
        let mut cluster = Vec::new();
        put_uint(&mut cluster, ids::TIMESTAMP, time);
        put_bytes(&mut cluster, ids::SIMPLE_BLOCK, &block);
        segment.parts.push((ids::CLUSTER, cluster));
    }
    segment.change_tracks(without_a_usual_length);
    let (path, out) = (dir.join("in.webm"), dir.join("out"));
    fs::write(&path, segment.whole()).expect("write");
    let error = run(remux(&path, vec![opus()], &out, Container::WebM));
    let error = error.expect_err("taken");
    assert!(
        matches!(error, MediaError::InputUnreadable { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("out of all bounds"), "{error}");
}

mod ffmpeg {
    //! What ffmpeg and ffprobe make of the outputs, and outputs made from
    //! what ffmpeg's encoders write.

    use std::process::Command;

    use super::*;
    use crate::support::ffmpeg::{made, program};

    /// Runs one of the programs, and wants no word of warning from it.
    fn asked(name: &str, arguments: &str, file: &Path, rest: &str) -> String {
        let output = Command::new(program(name))
            .args(["-v", "warning"])
            .args(arguments.split_whitespace())
            .arg(file)
            .args(rest.split_whitespace())
            .output()
            .expect("run it");
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && said.is_empty(),
            "{name} {arguments} {}: {said}",
            file.display()
        );
        String::from_utf8(output.stdout).expect("text")
    }

    /// When each packet of the first picture or sound track is shown.
    fn packets(file: &Path, kind: &str) -> Vec<f64> {
        let arguments =
            format!("-select_streams {kind}:0 -show_entries packet=pts_time -of csv=p=0");
        let text = asked("ffprobe", &arguments, file, "");
        let times = text.lines().map(|line| line.trim_end_matches(','));
        times.map(|time| time.parse().expect("a time")).collect()
    }

    /// Some entries of the first picture track, or of the whole file.
    fn entries(file: &Path, kind: &str, entries: &str) -> String {
        let arguments = format!("-select_streams {kind}:0 -show_entries {entries} -of csv=p=0");
        asked("ffprobe", &arguments, file, "").trim().to_owned()
    }

    /// The pictures or the sound that come out of a file, as a hash.
    fn decoded(file: &Path, kind: &str) -> String {
        asked(
            "ffmpeg",
            "-nostdin -i",
            file,
            &format!("-map 0:{kind}:0 -f md5 -"),
        )
    }

    const PICTURES: &str = "-f lavfi -i testsrc=size=160x120:rate=30";
    const TONE: &str = "-f lavfi -i sine=frequency=440:sample_rate=48000";

    const VP9: &str = "-c:v libvpx-vp9 -b:v 0 -crf 50 -deadline realtime -cpu-used 8 -g 60";

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn merges_are_read_without_a_warning_and_keep_every_packet() {
        let dir = support::scratch("webm-ffmpeg");
        let make = |arguments: &str, name: &str| {
            let to = dir.join(name);
            made(arguments, &to);
            to
        };
        let vp9_file = make(&format!("{PICTURES} -t 5 {VP9}"), "vp9.webm");
        let vp8_file = make(
            &format!("{PICTURES} -t 5 -c:v libvpx -b:v 200k"),
            "vp8.webm",
        );
        let av1_file = make(
            &format!("{PICTURES} -t 5 -c:v libsvtav1 -preset 10 -svtav1-params lp=1"),
            "av1.webm",
        );
        let h264_file = make(&format!("{PICTURES} -t 5 -c:v libx264 -bf 3"), "h264.mp4");
        let hevc_file = make(
            &format!("{PICTURES} -t 5 -c:v libx265 -tag:v hvc1 -x265-params log-level=error"),
            "hevc.mp4",
        );
        let opus_file = make(&format!("{TONE} -t 5 -c:a libopus"), "opus.webm");
        let vorbis_file = make(
            &format!("{TONE} -t 5 -c:a vorbis -strict -2 -ac 2"),
            "vorbis.webm",
        );
        let aac_file = make(&format!("{TONE} -t 5 -c:a aac"), "aac.m4a");
        let (webm, mkv) = (Container::WebM, Container::Mkv);
        let mp4 = |codec: VideoCodec| stream(codec, Container::Mp4);
        for (number, (video, desc, audio, sound, container)) in [
            (&vp9_file, vp9(), &opus_file, opus(), webm),
            (&vp8_file, vp8(), &vorbis_file, vorbis(), webm),
            (&av1_file, av1(), &opus_file, opus(), webm),
            (&h264_file, mp4(VideoCodec::H264), &opus_file, opus(), mkv),
            (&hevc_file, mp4(VideoCodec::Hevc), &opus_file, opus(), mkv),
            (&vp9_file, vp9(), &aac_file, aac(Container::M4a), mkv),
        ]
        .into_iter()
        .enumerate()
        {
            let out = dir.join(format!("{number}.{}", container.extension()));
            run(merge((video, desc), (audio, sound), &out, container)).expect("merged");
            for (kind, from) in [("v", video), ("a", audio)] {
                let (got, want) = (packets(&out, kind), packets(from, kind));
                assert_eq!(got.len(), want.len(), "{number} {kind}");
                for (got, want) in got.iter().zip(&want) {
                    assert!(
                        (got - want).abs() <= 0.001_01,
                        "{number} {kind}: {got} {want}"
                    );
                }
                assert_eq!(decoded(&out, kind), decoded(from, kind), "{number} {kind}");
            }
            // What is heard first is heard when the first picture is shown.
            let start = |kind| {
                let text = asked(
                    "ffprobe",
                    &format!(
                        "-select_streams {kind}:0 -show_entries frame=pts_time -read_intervals %+0.2 -of csv=p=0"
                    ),
                    &out,
                    "",
                );
                let first = text.lines().next().expect("a frame");
                first.trim_end_matches(',').parse::<f64>().expect("a time")
            };
            let apart = start("v") - start("a");
            assert!(apart.abs() < 0.02, "{number}: {apart} s apart");
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn ten_minutes_can_be_sought_in() {
        let dir = support::scratch("webm-seek");
        let (video, audio) = (dir.join("v.webm"), dir.join("a.webm"));
        // The pictures are of another brightness every second.
        let pictures =
            "-f lavfi -i color=size=64x48:rate=10,geq=lum='16+mod(floor(T),200)':cb=128:cr=128";
        made(&format!("{pictures} -t 600 {VP9} -crf 10"), &video);
        made(&format!("{TONE} -t 600 -c:a libopus -b:a 16k"), &audio);
        let out = dir.join("out.webm");
        run(merge(
            (&video, vp9()),
            (&audio, opus()),
            &out,
            Container::WebM,
        ))
        .expect("merged");
        for at in [1, 299, 300, 598] {
            let frame = |file: &Path| {
                let output = Command::new(program("ffmpeg"))
                    .args(["-v", "error", "-nostdin", "-copyts", "-ss", &at.to_string()])
                    .arg("-i")
                    .arg(file)
                    .args([
                        "-frames:v",
                        "1",
                        "-pix_fmt",
                        "yuv420p",
                        "-f",
                        "rawvideo",
                        "-",
                    ])
                    .output()
                    .expect("run ffmpeg");
                assert!(output.stderr.is_empty());
                output.stdout
            };
            let got = frame(&out);
            assert_eq!(got, frame(&video), "at {at} s");
            let lightness = i64::from(got[0]) - 16;
            assert!((lightness - at % 200).abs() <= 3, "at {at} s: {lightness}");
        }
        // The last packet a reader finds when it goes there by the index.
        let near = asked(
            "ffprobe",
            "-select_streams v:0 -show_entries packet=pts_time -read_intervals 300%+#1 -of csv=p=0",
            &out,
            "",
        );
        let near: f64 = near.trim().trim_end_matches(',').parse().expect("a time");
        assert!((290.0..=300.0).contains(&near), "{near}");
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn the_same_sound_comes_out_to_the_last_sample() {
        let dir = support::scratch("webm-decoded");
        let (path, out) = (dir.join("in.webm"), dir.join("out"));
        for (segment, desc) in [
            (opus_without_lengths(), opus()),
            (uneven_vorbis(), vorbis()),
        ] {
            for bytes in [segment.whole(), segment.indexed()] {
                fs::write(&path, bytes).expect("write");
                let want = decoded(&path, "a");
                for container in [Container::WebM, Container::Mkv] {
                    run(remux(&path, vec![desc.clone()], &out, container)).expect("remuxed");
                    assert_eq!(decoded(&out, "a"), want, "{desc:?} into {container}");
                }
            }
        }
    }

    /// ffmpeg takes what is silent at the end of a shared block off each of its
    /// packets, so here only the output is asked.
    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn packets_that_shared_a_block_are_heard_to_the_last_sample() {
        let dir = support::scratch("webm-shared-decoded");
        let (path, out) = (dir.join("in.webm"), dir.join("out"));
        for lengths in [None, Some(46)] {
            fs::write(&path, opus_that_shares(lengths, false).whole()).expect("write");
            for container in [Container::WebM, Container::Mkv] {
                run(remux(&path, vec![opus()], &out, container)).expect("remuxed");
                assert_eq!(decoded(&out, "a"), decoded(&webm("opus.webm"), "a"));
            }
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn how_a_picture_is_shown_goes_along() {
        let dir = support::scratch("webm-look");
        let shown = "stream=width,height,sample_aspect_ratio,color_range,color_space,color_transfer,color_primaries:stream_side_data=side_data_type,rotation,max_content,max_average,red_x,red_y,green_x,green_y,blue_x,blue_y,white_point_x,white_point_y,min_luminance,max_luminance";
        // From WebM, all of it at once.
        for name in ["webm/vp9.webm", "webm/rotated.webm"] {
            let out = dir.join("out.mkv");
            run(remux(&fixture(name), vec![vp9()], &out, Container::Mkv)).expect("remuxed");
            let want = entries(&fixture(name), "v", shown);
            assert!(want.contains("smpte2084") && want.contains("3:2"), "{want}");
            assert_eq!(entries(&out, "v", shown), want, "{name}");
        }

        // The light of every picture in HDR10+.
        let (from, out) = (dir.join("plus.webm"), dir.join("plus"));
        fs::write(&from, hdr10_plus().whole()).expect("write");
        let light = |path: &Path| {
            let entry = "frame_side_data=side_data_type";
            let text = entries(path, "v", entry);
            text.matches("HDR10+").count()
        };
        assert_eq!(light(&from), 25);
        for container in [Container::WebM, Container::Mkv] {
            run(remux(&from, vec![vp9()], &out, container)).expect("remuxed");
            assert_eq!(light(&out), 25, "{container}");
        }
        let sound = (fixture("aac.m4a"), aac(Container::M4a));
        run(merge((&from, vp9()), sound, &out, Container::Mkv)).expect("merged");
        assert_eq!(light(&out), 25);

        // One that is see-through, which the decoder has to be asked for.
        for container in [Container::WebM, Container::Mkv] {
            let out = dir.join("alpha");
            let from = fixture("webm/alpha.webm");
            run(remux(&from, vec![vp9()], &out, container)).expect("remuxed");
            let decoder = "-nostdin -c:v libvpx-vp9 -i";
            let see = |path: &Path| asked("ffmpeg", decoder, path, "-pix_fmt yuva420p -f md5 -");
            assert_eq!(see(&out), see(&from), "{container}");
        }

        // From MP4, against what ffmpeg makes of the same file.
        let (once, hdr) = (dir.join("once.mp4"), dir.join("hdr.mp4"));
        made(
            &format!(
                "{PICTURES},setsar=3/2,format=yuv420p10le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv -t 1 -c:v libx265 -pix_fmt yuv420p10le -tag:v hvc1 -x265-params log-level=error:hdr10=1:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400"
            ),
            &once,
        );
        // Encoded again, for only then ffmpeg tells the container as well.
        let again = "-c:v libx265 -tag:v hvc1 -x265-params log-level=error";
        made(&format!("-i {} {again}", once.display()), &hdr);
        let plain = dir.join("plain.mp4");
        made(&format!("{PICTURES} -t 1 -c:v libx264"), &plain);
        let turned = |options: &str, name: &str| {
            let to = dir.join(name);
            let from = plain.display();
            made(&format!("{options} -i {from} -c copy"), &to);
            to
        };
        let files = [
            (hdr, stream(VideoCodec::Hevc, Container::Mp4)),
            (
                turned("-display_rotation 90", "90.mp4"),
                h264(Container::Mp4),
            ),
            (
                turned("-display_rotation 180", "180.mp4"),
                h264(Container::Mp4),
            ),
            (
                turned("-display_rotation -90", "270.mp4"),
                h264(Container::Mp4),
            ),
            (turned("-display_hflip", "h.mp4"), h264(Container::Mp4)),
            (turned("-display_vflip", "v.mp4"), h264(Container::Mp4)),
            (
                turned("-display_hflip -display_rotation 90", "h90.mp4"),
                h264(Container::Mp4),
            ),
            (plain.clone(), h264(Container::Mp4)),
        ];
        let matrix = |file: &Path| {
            let entry = "stream=width:stream_side_data=displaymatrix";
            entries(file, "v", entry)
        };
        for (from, desc) in files {
            let (out, theirs) = (dir.join("out.mkv"), dir.join("theirs.mkv"));
            run(remux(&from, vec![desc], &out, Container::Mkv)).expect("remuxed");
            made(&format!("-i {} -c copy", from.display()), &theirs);
            let name = from.display();
            assert_eq!(
                entries(&out, "v", shown),
                entries(&theirs, "v", shown),
                "{name}"
            );
            assert_eq!(matrix(&out), matrix(&theirs), "{name}");
        }
        let theirs = entries(&dir.join("hdr.mp4"), "v", shown);
        assert!(
            theirs.contains("1000") && theirs.contains("smpte2084"),
            "{theirs}"
        );
    }
}
