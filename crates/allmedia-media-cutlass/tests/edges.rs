//! The runs that are not the plain case: pieces missing, inputs that are
//! not what the operation says, outputs that are already there, and what a
//! caller sees while a run is under way.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp, Output, Progress,
    StreamDesc, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use cutlass_isobmff::{
    CodecId, IsoBmffMux, Mux, MuxOptions, Packet, SampleFormat, StreamParams, Timescale,
};

use support::{INIT, SEGMENTS, aac, fixture, h264, listing, place, read, read_pieces, stream};

const MP4: Container = Container::Mp4;
const M4A: Container = Container::M4a;

fn remux(input: PathBuf, out: PathBuf) -> MediaOp {
    MediaOp::Remux {
        input: Input::new(input, vec![h264(MP4), aac(MP4)]),
        out: Output::new(out, MP4),
    }
}

/// A join of the HLS fixture's init piece and the named segments.
fn join(dir: &Path, segments: &[&str]) -> MediaOp {
    MediaOp::JoinSegments {
        init: Some(place(INIT, dir).expect("place")),
        segments: segments
            .iter()
            .map(|name| place(name, dir).expect("place"))
            .collect(),
        streams: vec![h264(MP4), aac(MP4)],
        out: Output::new(dir.join("out.mp4"), MP4),
    }
}

fn pieces(segments: &[&str]) -> Vec<PathBuf> {
    std::iter::once(INIT)
        .chain(segments.iter().copied())
        .map(fixture)
        .collect()
}

/// The reason of an unreadable input, with the file it names.
fn unreadable(error: &MediaError) -> (&Path, &str) {
    match error {
        MediaError::InputUnreadable { path, reason } => (path.as_path(), reason.as_str()),
        other => panic!("expected an unreadable input, got {other:?}"),
    }
}

/// Either of the two.
fn refusal(error: &MediaError) -> (&Path, &str) {
    match error {
        MediaError::InputUnfit { .. } => unfit(error),
        _ => unreadable(error),
    }
}

/// The reason why an input that is not damaged was refused, with the file it
/// names.
fn unfit(error: &MediaError) -> (&Path, &str) {
    match error {
        MediaError::InputUnfit { path, reason, .. } => (path.as_path(), reason.as_str()),
        other => panic!("expected an unfit input, got {other:?}"),
    }
}

#[test]
fn a_missing_piece_leaves_a_hole_and_the_rest_keeps_its_time() {
    let dir = support::scratch("hole");
    let kept = [SEGMENTS[0], SEGMENTS[2]];
    let output = support::run(join(&dir, &kept)).expect("joined");
    support::plain_layout(&output.path, b"isom").expect("a plain file");

    let got = read(&output.path).expect("read back");
    let want = read_pieces(&pieces(&kept)).expect("read the pieces");
    let whole = read_pieces(&pieces(&SEGMENTS)).expect("read all pieces");
    assert_eq!(got.tracks.len(), 2);
    // The stream starts late by the same stretch with or without the hole.
    let late_by = whole
        .tracks
        .iter()
        .filter_map(|track| track.shown().into_iter().reduce(f64::min))
        .fold(f64::INFINITY, f64::min);

    for (got, want) in got.tracks.iter().zip(&want.tracks) {
        assert!(got.samples.len() < 45, "a piece is missing");
        assert_eq!(got.samples.len(), want.samples.len());
        let mut clock = 0;
        let mut stretched = 0;
        for (got, want) in got.samples.iter().zip(&want.samples) {
            assert_eq!(got.payload, want.payload);
            assert_eq!(got.dts, clock, "decode times follow on");
            clock += i64::from(got.duration);
            assert!(got.duration >= want.duration);
            stretched += usize::from(got.duration > want.duration);
        }
        assert_eq!(stretched, 1, "one sample is held across the hole");
        // Every sample that is there is shown when the whole stream would
        // have shown it.
        for (got, want) in got.shown().into_iter().zip(want.shown()) {
            assert!(
                (got - (want - late_by)).abs() < 0.0005,
                "shown at {got}, expected {}",
                want - late_by
            );
        }
    }
    assert_eq!(listing(&dir).last().map(String::as_str), Some("seg2.m4s"));
    assert_eq!(listing(&dir).len(), 4, "{:?}", listing(&dir));
}

#[test]
fn pieces_from_the_middle_of_a_stream_start_at_zero() {
    let dir = support::scratch("middle");
    let kept = [SEGMENTS[1], SEGMENTS[2]];
    let output = support::run(join(&dir, &kept)).expect("joined");
    let got = read(&output.path).expect("read back");
    let want = read_pieces(&pieces(&kept)).expect("read the pieces");

    let first = |track: &support::Track| track.shown().into_iter().fold(f64::INFINITY, f64::min);
    // In the stream these pieces start 0.4 s in.
    let late_by = want.tracks.iter().map(first).fold(f64::INFINITY, f64::min);
    assert!(late_by > 0.3, "{late_by}");
    let starts = got.tracks.iter().map(first).fold(f64::INFINITY, f64::min);
    assert!(starts.abs() < 0.0005, "the file starts at {starts}");
    // Picture and sound keep their distance.
    for (got, want) in got.tracks.iter().zip(&want.tracks) {
        assert_eq!(got.samples.len(), want.samples.len());
        assert_eq!(got.samples[0].dts, 0);
        for (got, want) in got.shown().into_iter().zip(want.shown()) {
            assert!((got - (want - late_by)).abs() < 0.0005, "{got} {want}");
        }
        for (got, want) in got.samples.iter().zip(&want.samples) {
            assert_eq!(got.payload, want.payload);
            assert_eq!(got.duration, want.duration);
        }
    }
}

#[test]
fn a_stream_of_hundreds_of_pieces_is_joined() {
    let dir = support::scratch("many-pieces");
    let init = place(INIT, &dir).expect("place");
    // The same three pieces a hundred times over. Their clock starts again
    // each time, which a stream does when a broadcast restarts; the copy
    // closes each restart up.
    let segments: Vec<PathBuf> = (0..300)
        .map(|number| {
            let to = dir.join(format!("piece-{number:03}.m4s"));
            fs::copy(fixture(SEGMENTS[number % 3]), &to).expect("copy");
            to
        })
        .collect();
    let op = MediaOp::JoinSegments {
        init: Some(init.clone()),
        segments: segments.clone(),
        streams: vec![h264(MP4), aac(MP4)],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let output = support::run(op).expect("joined");
    support::plain_layout(&output.path, b"isom").expect("a plain file");

    let got = read(&output.path).expect("read back");
    let mut all = vec![init];
    all.extend(segments);
    let want = read_pieces(&all).expect("read the pieces");
    assert_eq!(got.video().samples.len(), 25 * 100);
    assert_eq!(got.audio().samples.len(), 45 * 100);
    for (got, want) in got.tracks.iter().zip(&want.tracks) {
        assert_eq!(got.samples.len(), want.samples.len());
        let mut clock = 0;
        for (got, want) in got.samples.iter().zip(&want.samples) {
            assert_eq!(got.payload, want.payload);
            assert_eq!(got.dts, clock);
            clock += i64::from(got.duration);
        }
    }
    // Each round is as long as its sound, 1.0232 s; the picture is held for
    // the bit it is shorter, or the two would drift apart.
    let round = want.audio().samples[..45]
        .iter()
        .map(|sample| f64::from(sample.duration) / 44_100.0)
        .sum::<f64>();
    let length = got.ends();
    assert!((length - 100.0 * round).abs() < 0.1, "{length}");
    for number in 0..100 {
        let shown = |track: &support::Track, each: usize| track.shown()[number * each];
        let apart = shown(got.video(), 25) - shown(got.audio(), 45);
        let wanted = shown(want.video(), 25) - shown(want.audio(), 45);
        assert!((apart - wanted).abs() < 0.0005, "round {number}: {apart}");
    }
    assert_eq!(listing(&dir).len(), 302);
}

#[test]
fn a_piece_that_would_hide_the_next_one_is_named() {
    // Its last box is open-ended, or is an index after which nothing is read.
    // The demuxer would end there without a word.
    let bytes = fs::read(fixture(SEGMENTS[1])).expect("read");
    let open_ended = open_ended(&bytes);
    let indexed = [&bytes[..], INDEX].concat();
    for (name, bytes, wanted) in [
        (
            "open-ended",
            &open_ended,
            "does not end where the file does",
        ),
        ("indexed", &indexed, "\"mfra\""),
    ] {
        let dir = support::scratch(&format!("piece-{name}"));
        let op = join(&dir, &SEGMENTS);
        let middle = dir.join("seg1.m4s");
        fs::write(&middle, bytes).expect("write");
        let before = listing(&dir);
        let error = support::run(op).expect_err("refused");
        let (path, reason) = refusal(&error);
        assert!(reason.contains(wanted), "{name}: {reason}");
        assert_eq!(path, middle, "{name}: {reason}");
        assert_eq!(listing(&dir), before, "{name}");
    }
}

/// Joins these files, the first of them as the piece that describes the
/// stream when `described` says so, and checks that file number `wrong` is
/// refused by name, with nothing left in the folder. Returns the reason.
fn refused(name: &str, files: &[Vec<u8>], described: bool, wrong: usize) -> String {
    let dir = support::scratch(name);
    let paths: Vec<PathBuf> = (0..files.len())
        .map(|number| dir.join(format!("{number}.mp4")))
        .collect();
    for (path, bytes) in paths.iter().zip(files) {
        fs::write(path, bytes).expect("write");
    }
    let before = listing(&dir);
    let (init, segments) = paths.split_at(usize::from(described));
    let op = MediaOp::JoinSegments {
        init: init.first().cloned(),
        segments: segments.to_vec(),
        streams: vec![h264(MP4), aac(MP4)],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let error = match support::run(op) {
        Err(error) => error,
        Ok(output) => {
            let got = read(&output.path).expect("read back");
            panic!("{name}: joined, {} pictures", got.video().samples.len());
        }
    };
    let (path, reason) = refusal(&error);
    assert_eq!(path, paths[wrong], "{name}: {reason}");
    assert_eq!(listing(&dir), before, "{name}");
    reason.to_owned()
}

/// An index of fragments, which a whole file ends with.
const INDEX: &[u8] = b"\0\0\0\x08mfra";

/// Makes the last box of a file one that goes on to the end.
fn open_ended(file: &[u8]) -> Vec<u8> {
    let mdat = file.windows(4).rposition(|w| w == b"mdat").expect("media") - 4;
    let mut file = file.to_vec();
    file[mdat..mdat + 4].fill(0);
    file
}

#[test]
fn a_file_that_hides_every_one_after_it_is_named() {
    let stream = stream(4, |_| true);
    let whole = |piece: &[u8]| [&stream.init[..], piece].concat();
    let indexed = |file: &[u8]| [file, INDEX].concat();
    let from_first = |first: Vec<u8>| [&[first][..], &stream.pieces[1..]].concat();
    let with_middle = |middle: &[u8]| {
        let (before, after) = stream.pieces.split_at(2);
        let init = [stream.init.clone()];
        [&init[..], before, &[middle.to_vec()], after].concat()
    };
    let border = "does not end where the file does";
    let index = "\"mfra\"";

    // The first file has media of its own, and nothing after it is come to.
    let first = whole(&stream.pieces[0]);
    let all: Vec<_> = stream.pieces.iter().map(|p| indexed(&whole(p))).collect();
    let mut open_init = stream.pieces.clone();
    open_init.insert(0, [&stream.init[..], b"\0\0\0\0free"].concat());
    for (what, files, wrong, wanted) in [
        ("first-indexed", from_first(indexed(&first)), 0, index),
        ("first-open", from_first(open_ended(&first)), 0, border),
        ("all-indexed", all, 0, index),
        ("init-open", open_init, 0, border),
        // A file in the middle without a fragment.
        ("middle-index", with_middle(INDEX), 3, index),
        ("middle-free", with_middle(b"\0\0\0\0free1234"), 3, border),
        ("middle-mdat", with_middle(b"\0\0\0\0mdat1234"), 3, border),
    ] {
        for described in [false, true] {
            let name = format!("hides-{what}-{described}");
            let reason = refused(&name, &files, described, wrong);
            assert!(reason.contains(wanted), "{name}: {reason}");
        }
    }
}

#[test]
fn fragments_that_go_on_after_an_index_are_not_dropped() {
    // Two downloads of one stream, end to end in one file.
    let stream = stream(2, |_| true);
    let dir = support::scratch("index-inside");
    let input = dir.join("twice.mp4");
    let [first, second] = [&stream.pieces[0][..], &stream.pieces[1]];
    let whole = [&stream.init[..], first, INDEX];
    fs::write(&input, [&whole.concat()[..], second].concat()).expect("write");
    let error = support::run(remux(input.clone(), dir.join("out.mp4"))).expect_err("refused");
    let (path, reason) = unfit(&error);
    assert_eq!(path, input);
    assert!(reason.contains("\"mfra\""), "{reason}");
    assert_eq!(listing(&dir), ["twice.mp4"]);

    // At the end an index hides nothing.
    fs::write(&input, [&whole.concat()[..], b"\0\0\0\x08free"].concat()).expect("write");
    let output = support::run(remux(input, dir.join("out.mp4"))).expect("remuxed");
    let got = read(&output.path).expect("read back");
    assert_eq!(got.video().samples.len(), 12);
}

#[test]
fn whole_files_that_are_not_in_fragments_are_not_joined_in_part() {
    let plain = fs::read(fixture("av.mp4")).expect("read");
    let stream = stream(2, |_| true);
    let mixed = [&[plain.clone()][..], &stream.pieces].concat();
    let whole = [&stream.init[..], &stream.pieces[0]].concat();
    for (what, files) in [
        ("fragments-after", mixed),
        ("whole-after", vec![plain.clone(), whole]),
        ("plain-after", vec![plain.clone(), plain]),
    ] {
        for described in [false, true] {
            let reason = refused(&format!("plain-{what}-{described}"), &files, described, 0);
            assert!(reason.contains("not in fragments"), "{what}: {reason}");
        }
    }
}

#[test]
fn a_piece_that_is_cut_short_or_damaged_is_the_one_named() {
    let stream = stream(4, |_| true);
    let whole = [&stream.init[..], &stream.pieces[0]].concat();
    let from_first = |first: &[u8]| [&[first.to_vec()][..], &stream.pieces[1..]].concat();
    let from_init = |init: &[u8]| [&[init.to_vec()][..], &stream.pieces].concat();
    for described in [false, true] {
        // The first file, in its media, in what describes that, and in what
        // describes the stream.
        for less in [1, 50, 700, stream.pieces[0].len() - 40] {
            let name = format!("cut-first-{less}-{described}");
            let files = from_first(&whole[..whole.len() - less]);
            let reason = refused(&name, &files, described, 0);
            assert!(reason.contains("cut short"), "{name}: {reason}");
        }
        for less in [1, 50] {
            let name = format!("cut-init-{less}-{described}");
            let files = from_init(&stream.init[..stream.init.len() - less]);
            let reason = refused(&name, &files, described, 0);
            assert!(reason.contains("cut short"), "{name}: {reason}");
        }
        // A later one, first the same way, then with a number of samples
        // that its description has no room for.
        let mut files = from_init(&stream.init);
        let piece = files[3].len();
        files[3].truncate(piece - 50);
        let name = format!("cut-later-{described}");
        let reason = refused(&name, &files, described, 3);
        assert!(reason.contains("cut short"), "{name}: {reason}");

        let mut files = from_init(&stream.init);
        let run = files[3].windows(4).position(|w| w == b"trun").expect("one");
        files[3][run + 8..run + 12].copy_from_slice(&1000u32.to_be_bytes());
        refused(&format!("damaged-later-{described}"), &files, described, 3);
    }
}

#[test]
fn pieces_without_the_piece_that_describes_them_are_unreadable() {
    let dir = support::scratch("bare-pieces");
    let seg0 = place(SEGMENTS[0], &dir).expect("place");
    let seg1 = place(SEGMENTS[1], &dir).expect("place");
    let op = MediaOp::JoinSegments {
        init: None,
        segments: vec![seg0.clone(), seg1],
        streams: vec![h264(MP4), aac(MP4)],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let error = support::run(op).expect_err("unreadable");
    let (path, reason) = unreadable(&error);
    assert_eq!(path, seg0);
    assert_eq!(
        reason,
        "it is a piece of a stream, and the piece that describes the stream is missing"
    );
    assert_eq!(listing(&dir), ["seg0.m4s", "seg1.m4s"]);
}

#[test]
fn a_piece_that_is_not_there_is_named() {
    let dir = support::scratch("piece-missing");
    let mut op = join(&dir, &SEGMENTS);
    let gone = dir.join("seg1.m4s");
    fs::remove_file(&gone).expect("remove");
    let before = listing(&dir);
    let error = support::run(op.clone()).expect_err("missing");
    assert!(
        matches!(&error, MediaError::InputMissing { path } if *path == gone),
        "{error:?}"
    );
    assert_eq!(listing(&dir), before);

    // The same for the second file of a merge.
    if let MediaOp::JoinSegments { out, .. } = &mut op {
        *out = Output::new(dir.join("merged.mp4"), MP4);
    }
    let merge = MediaOp::Merge {
        video: Input::new(place("h264.mp4", &dir).expect("place"), vec![h264(MP4)]),
        audio: vec![Input::new(dir.join("nowhere.m4a"), vec![aac(M4A)])],
        subtitles: vec![],
        out: Output::new(dir.join("merged.mp4"), MP4),
    };
    let error = support::run(merge).expect_err("missing");
    assert!(
        matches!(&error, MediaError::InputMissing { path } if *path == dir.join("nowhere.m4a")),
        "{error:?}"
    );
    assert!(!dir.join("merged.mp4").exists());
}

#[test]
fn a_file_that_is_cut_short_is_unreadable_and_nothing_is_written() {
    for (name, keep) in [
        ("av.frag.mp4", 6000),
        ("av.mp4", 6000),
        ("av.frag.mp4", 700),
    ] {
        let dir = support::scratch("cut-short");
        let input = dir.join(name);
        let bytes = fs::read(fixture(name)).expect("read");
        fs::write(&input, &bytes[..keep]).expect("write");
        let error = support::run(remux(input.clone(), dir.join("out.mp4"))).expect_err("cut short");
        let (path, reason) = unreadable(&error);
        assert_eq!(path, input, "{name} at {keep}");
        assert!(
            reason.contains("cut short") || reason.contains("no index"),
            "{name} at {keep}: {reason}"
        );
        assert_eq!(listing(&dir), [name], "{name} at {keep}");
    }
}

#[test]
fn what_comes_after_the_last_box_of_a_whole_file_is_passed_over() {
    let text = [&[0; 4][..], b"served from the cache\n"].concat();
    let long = b"served from the cache\n".repeat(200);
    for (name, rest) in [
        ("av.mp4", &[0; 4][..]),
        ("av.mp4", b"\r\n"),
        ("av.mp4", &text),
        ("av.mp4", &long),
        ("av.mp4", b"\x7f\xff\xff\xfffree"),
        ("av.frag.mp4", &[0; 3]),
        ("av.frag.mp4", b"\0\0\x01"),
        ("av.frag.mp4", &text),
        ("av.frag.mp4", &long[..1024]),
    ] {
        let dir = support::scratch("scrap");
        let input = dir.join(name);
        let bytes = fs::read(fixture(name)).expect("read");
        fs::write(&input, [&bytes[..], rest].concat()).expect("write");
        let output = support::run(remux(input, dir.join("out.mp4")))
            .unwrap_or_else(|error| panic!("{name} and {rest:x?}: {error}"));
        let (got, want) = (read(&output.path).unwrap(), read(&fixture(name)).unwrap());
        assert_eq!(got.video().samples.len(), want.video().samples.len());
        assert_eq!(got.audio().samples.len(), want.audio().samples.len());
    }

    // Zeros after the last piece of a stream.
    let dir = support::scratch("scrap-pieces");
    let op = join(&dir, &SEGMENTS);
    let last = dir.join("seg2.m4s");
    let bytes = fs::read(&last).expect("read");
    fs::write(&last, [&bytes[..], &[0; 6]].concat()).expect("write");
    let output = support::run(op).expect("joined");
    let got = read(&output.path).expect("read back");
    let want = read_pieces(&pieces(&SEGMENTS)).expect("read");
    assert_eq!(got.video().samples.len(), want.video().samples.len());
}

#[test]
fn a_box_that_is_cut_off_is_not_passed_over() {
    let bytes = fs::read(fixture("av.frag.mp4")).expect("read");
    let find = |kind: &[u8; 4]| bytes.windows(4).rposition(|w| w == kind).expect("one") - 4;
    let (moof, mdat) = (find(b"moof"), find(b"mdat"));
    // In the name of a fragment and behind it, before its media, and in that.
    for keep in [moof + 6, moof + 8, moof + 60, mdat, mdat + 3, mdat + 30] {
        let dir = support::scratch("cut-box");
        let input = dir.join("av.mp4");
        fs::write(&input, &bytes[..keep]).expect("write");
        let error = support::run(remux(input, dir.join("out.mp4"))).expect_err("cut short");
        let (_, reason) = unreadable(&error);
        assert!(reason.contains("cut short"), "at {keep}: {reason}");
    }
}

#[test]
fn a_file_that_is_not_mp4_is_unreadable() {
    let dir = support::scratch("not-mp4");
    let input = dir.join("page.mp4");
    fs::write(&input, "<!doctype html><title>Sign in</title>".repeat(20)).expect("write");
    let error = support::run(remux(input.clone(), dir.join("out.mp4"))).expect_err("not MP4");
    assert_eq!(
        unreadable(&error),
        (input.as_path(), "it is not an MP4 file")
    );
    assert_eq!(
        error.to_string(),
        format!("can't read {}: it is not an MP4 file", input.display())
    );

    let empty = dir.join("empty.mp4");
    fs::write(&empty, b"").expect("write");
    let error = support::run(remux(empty.clone(), dir.join("out.mp4"))).expect_err("empty");
    assert_eq!(unreadable(&error).0, empty);
    assert_eq!(listing(&dir), ["empty.mp4", "page.mp4"]);
}

#[test]
fn an_input_that_lacks_what_the_operation_says_is_unfit() {
    let dir = support::scratch("mislabelled");
    let sound = place("aac.m4a", &dir).expect("place");
    let picture = place("h264.mp4", &dir).expect("place");
    // The "video" file holds only sound.
    let merge = MediaOp::Merge {
        video: Input::new(sound.clone(), vec![h264(MP4)]),
        audio: vec![Input::new(sound.clone(), vec![aac(M4A)])],
        subtitles: vec![],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let error = support::run(merge).expect_err("no video");
    assert_eq!(unfit(&error), (sound.as_path(), "it has no video track"));

    // There is no sound to take out of a silent file.
    let extract = MediaOp::ExtractAudio {
        input: Input::new(picture.clone(), vec![h264(MP4), aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
        convert: None,
    };
    let error = support::run(extract).expect_err("no audio");
    assert_eq!(unfit(&error), (picture.as_path(), "it has no audio track"));
    assert_eq!(listing(&dir), ["aac.m4a", "h264.mp4"]);
}

/// Writes an MP4 file with one sound track of four silent frames, with
/// Cutlass's writer.
fn sound_file(path: &Path, codec: CodecId, settings: &[u8]) {
    let mut mux = IsoBmffMux::new(
        fs::File::create(path).expect("create"),
        MuxOptions::default(),
    );
    let mut params = StreamParams::audio(
        codec,
        Timescale(44_100),
        44_100,
        2,
        16,
        SampleFormat::Unknown,
    );
    params.extradata = settings.to_vec();
    let id = mux.add_stream(&params).expect("add the track");
    for frame in 0..4 {
        mux.write_packet(&Packet {
            track_id: id,
            payload: vec![0xFF, 0xFB, 0x90, 0x00],
            dts: frame * 1152,
            pts: frame * 1152,
            duration: 1152,
            timescale: Timescale(44_100),
            keyframe: true,
        })
        .expect("write a frame");
    }
    mux.finish().expect("finish");
}

#[test]
fn a_codec_that_is_not_copied_is_named() {
    let dir = support::scratch("other-codec");
    // Sound that is MP3, in an "mp4a" track that says so.
    let input = dir.join("mp3-inside.mp4");
    sound_file(&input, CodecId::Mp3, &[0]);
    let op = MediaOp::Remux {
        input: Input::new(input.clone(), vec![aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
    };
    let error = support::run(op).expect_err("MP3 is not copied");
    assert_eq!(
        unfit(&error),
        (
            input.as_path(),
            "its audio is MP3 (\"mp4a\"), which can't be copied yet"
        )
    );
    let holds = [StreamDesc::audio(AudioCodec::Mp3).in_container(MP4)];
    assert!(
        matches!(&error, MediaError::InputUnfit { holds: there, .. } if *there == holds),
        "{error:?}"
    );

    // An "mp4a" track that does not say what it is: it may be anything.
    let silent = dir.join("says-nothing.mp4");
    sound_file(&silent, CodecId::Aac, &[]);
    let op = MediaOp::Remux {
        input: Input::new(silent.clone(), vec![aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
    };
    let error = support::run(op).expect_err("nothing to go by");
    assert_eq!(
        unfit(&error),
        (
            silent.as_path(),
            "its audio (\"mp4a\") comes without the settings a player needs to decode it"
        )
    );
    assert_eq!(listing(&dir), ["mp3-inside.mp4", "says-nothing.mp4"]);
}

#[test]
fn protected_media_is_recognised_and_refused() {
    let dir = support::scratch("protected");
    let input = place("protected.mp4", &dir).expect("place");
    let error = support::run(remux(input.clone(), dir.join("out.mp4"))).expect_err("protected");
    assert!(
        matches!(&error, MediaError::Protected { path, mark } if *path == input && mark == "encv"),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("it is protected (DRM"),
        "{error}"
    );

    // The sound of a protected file is not taken out either.
    let extract = MediaOp::ExtractAudio {
        input: Input::new(input, vec![h264(MP4), aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
        convert: None,
    };
    let error = support::run(extract).expect_err("protected");
    assert!(matches!(error, MediaError::Protected { .. }), "{error:?}");
    assert_eq!(listing(&dir), ["protected.mp4"]);
}

#[test]
fn a_picture_stored_turned_is_not_copied_upright() {
    let dir = support::scratch("turned");
    let input = place("rotated.mp4", &dir).expect("place");
    let error = support::run(remux(input.clone(), dir.join("out.mp4"))).expect_err("turned");
    let (path, reason) = unfit(&error);
    assert_eq!(path, input);
    assert!(reason.contains("turned on its side"), "{reason}");
    assert_eq!(listing(&dir), ["rotated.mp4"]);

    // Its sound has no side to turn on.
    let extract = MediaOp::ExtractAudio {
        input: Input::new(input, vec![h264(MP4), aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
        convert: None,
    };
    let output = support::run(extract).expect("extracted");
    let got = read(&output.path).expect("read back");
    let want = read(&fixture("av.mp4")).expect("read the fixture");
    support::same_media(&got, &[want.audio()]).expect("the same sound");
}

#[test]
fn every_track_of_a_file_goes_out_with_its_language() {
    let dir = support::scratch("two-audio");
    let input = place("two-audio.mp4", &dir).expect("place");
    let output = support::run(remux(input, dir.join("out.mp4"))).expect("remuxed");
    let got = read(&output.path).expect("read back");
    let want = read(&fixture("two-audio.mp4")).expect("read the fixture");
    let expected: Vec<&support::Track> = want.tracks.iter().collect();
    assert_eq!(expected.len(), 3);
    support::same_media(&got, &expected).expect("the same three tracks");
    assert_eq!(got.tracks[2].language, *b"fra");
    assert_eq!(
        output.streams,
        [h264(MP4), aac(MP4), aac(MP4).with_language("fr")]
    );

    // Taking the audio out takes the first track only.
    let extract = MediaOp::ExtractAudio {
        input: Input::new(dir.join("two-audio.mp4"), vec![h264(MP4), aac(MP4)]),
        out: Output::new(dir.join("out.m4a"), M4A),
        convert: None,
    };
    let output = support::run(extract).expect("extracted");
    let got = read(&output.path).expect("read back");
    support::same_media(&got, &[want.audio()]).expect("the first audio track");
    assert_eq!(got.tracks[0].language, *b"und");
    assert_eq!(output.streams, [aac(M4A)]);
}

#[test]
fn the_language_an_operation_names_is_written() {
    let dir = support::scratch("language");
    let merge = MediaOp::Merge {
        video: Input::new(
            place("hevc.mp4", &dir).expect("place"),
            vec![StreamDesc::video(VideoCodec::Hevc).in_container(MP4)],
        ),
        audio: vec![Input::new(
            place("aac.m4a", &dir).expect("place"),
            vec![aac(M4A).with_language("pt-BR")],
        )],
        subtitles: vec![],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let output = support::run(merge).expect("merged");
    let got = read(&output.path).expect("read back");
    assert_eq!(got.video().language, *b"und");
    assert_eq!(got.audio().language, *b"por");
    assert_eq!(output.streams[1].language.as_deref(), Some("pt-BR"));
    assert_eq!(output.streams[0].language, None);
}

#[test]
fn an_output_that_is_there_is_replaced_and_an_input_can_be_its_own_output() {
    let dir = support::scratch("replace");
    let input = place("av.frag.mp4", &dir).expect("place");
    let out = dir.join("out.mp4");
    fs::write(&out, b"an older download").expect("write");
    support::run(remux(input.clone(), out.clone())).expect("remuxed");
    support::plain_layout(&out, b"isom").expect("the new file");
    assert_eq!(listing(&dir), ["av.frag.mp4", "out.mp4"]);

    // In place: the fragmented file becomes a plain one under its own name.
    assert!(support::mentions(&input, b"moof"));
    let before = read(&input).expect("read the input");
    support::run(remux(input.clone(), input.clone())).expect("remuxed in place");
    support::plain_layout(&input, b"isom").expect("a plain file");
    let after = read(&input).expect("read it back");
    let expected: Vec<&support::Track> = before.tracks.iter().collect();
    support::same_media(&after, &expected).expect("the same media");
    assert_eq!(listing(&dir), ["av.frag.mp4", "out.mp4"]);
}

#[test]
fn an_output_folder_that_is_not_there_is_an_error_and_is_not_made() {
    let dir = support::scratch("no-folder");
    let input = place("av.frag.mp4", &dir).expect("place");
    let out = dir.join("later").join("out.mp4");
    let error = support::run(remux(input, out.clone())).expect_err("no folder");
    assert!(
        matches!(&error, MediaError::Io { path, source }
            if *path == out && source.kind() == std::io::ErrorKind::NotFound),
        "{error:?}"
    );
    assert_eq!(listing(&dir), ["av.frag.mp4"]);
}

#[test]
fn progress_only_goes_up_and_ends_at_the_whole() {
    let dir = support::scratch("progress");
    support::grow("h264.mp4", 1500, &dir.join("video.mp4"));
    support::grow("aac.m4a", 1500, &dir.join("audio.m4a"));
    let merge = MediaOp::Merge {
        video: Input::new(dir.join("video.mp4"), vec![h264(MP4)]),
        audio: vec![Input::new(dir.join("audio.m4a"), vec![aac(M4A)])],
        subtitles: vec![],
        out: Output::new(dir.join("out.mp4"), MP4),
    };
    let reports = Mutex::new(Vec::new());
    let sink = |progress: Progress| reports.lock().expect("lock").push(progress);
    let output = support::block_on(CutlassBackend::new().run(merge, &sink, CancelToken::new()))
        .expect("merged");

    let reports: Vec<f32> = reports
        .into_inner()
        .expect("lock")
        .into_iter()
        .map(|progress| match progress {
            Progress::Fraction(done) => done,
            Progress::Bytes(_) => panic!("the backend knows the size of its work"),
        })
        .collect();
    assert!(!reports.is_empty());
    assert!(reports.iter().all(|done| (0.0..=1.0).contains(done)));
    assert!(reports.is_sorted(), "{reports:?}");
    assert_eq!(reports.last(), Some(&1.0));

    // And the larger file is whole: every sample of both inputs.
    let got = read(&output.path).expect("read back");
    assert_eq!(got.video().samples.len(), 25 * 1500);
    assert_eq!(got.audio().samples.len(), 45 * 1500);
    let video = read(&dir.join("video.mp4")).expect("read the video");
    let audio = read(&dir.join("audio.m4a")).expect("read the audio");
    support::same_media(&got, &[video.video(), audio.audio()]).expect("the same media");
    support::plain_layout(&output.path, b"isom").expect("a plain file");
}
