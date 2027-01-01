//! Where copied AAC starts, by a click at a known sample.
//!
//! Encoders put silence in front of their sound, and every file has its own way
//! to say how much, or none. ffmpeg goes by what a file says. Apple's decoder
//! takes the silence to be 2112 samples long unless it is told in a way it
//! heeds, and most encoders make it 1024: then the sound comes 1088 samples too
//! early, or 2112 where nothing of it was to be left out.
//!
//! The files are fixtures, so Apple's tools are asked on a Mac without ffmpeg
//! too. Where there is neither, what is said in the boxes is looked at.

mod support;

use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
};

use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaBackend, MediaOp, NoProgress, Output,
    StreamDesc, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::Status;
use allmedia_media_parity::audio::{
    decode, decode_by_apple, flash, has_apples, make, play_by_apple,
};

use support::Folder;

const RATE: f64 = 44_100.0;

/// The sample of the click, and of the flash, in what the fixtures were made of.
const CLICK: usize = 17_640;

/// The silence that ffmpeg's encoder starts with, which is heard where a file
/// does not say that it is none of the sound.
const LEAD: usize = 1024;

/// What Apple's decoder leaves out of sound that says nothing.
const GUESS: usize = 2112;

/// How far a click may be from its place, in samples. That is far less than a
/// frame of AAC, which has 1024: a start that is wrong is off by about that.
const TOLERANCE: usize = 32;

struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut work = pin!(work);
    loop {
        if let Poll::Ready(done) = work.as_mut().poll(&mut context) {
            return done;
        }
        thread::park();
    }
}

fn run(op: MediaOp) {
    let done = block_on(CutlassBackend::new().run(op, &NoProgress, CancelToken::new()));
    done.expect("copied");
}

fn fixture(name: &str) -> PathBuf {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"));
    crates
        .join("../allmedia-media-cutlass/tests/fixtures/click")
        .join(name)
}

fn aac(container: Container) -> StreamDesc {
    StreamDesc::audio(AudioCodec::Aac).in_container(container)
}

fn h264(container: Container) -> StreamDesc {
    StreamDesc::video(VideoCodec::H264).in_container(container)
}

/// The sound of a fixture, on its own.
fn alone(name: &str, out: &Path) -> MediaOp {
    let kind = match out.extension() {
        Some(kind) if kind == "m4a" => Container::M4a,
        _ => Container::Mp4,
    };
    MediaOp::Remux {
        input: Input::new(fixture(name), vec![aac(Container::Mp4)]),
        out: Output::new(out, kind),
    }
}

/// The same with the picture that has the flash.
fn merged(name: &str, out: &Path) -> MediaOp {
    MediaOp::Merge {
        video: Input::new(fixture("flash.mp4"), vec![h264(Container::Mp4)]),
        audio: vec![Input::new(fixture(name), vec![aac(Container::Mp4)])],
        subtitles: vec![],
        out: Output::new(out, Container::Mp4),
    }
}

fn joined(out: &Path) -> MediaOp {
    MediaOp::JoinSegments {
        init: None,
        segments: vec![fixture("both.ts")],
        streams: vec![h264(Container::Ts), aac(Container::Ts)],
        out: Output::new(out, Container::Mp4),
    }
}

/// What the last track of a file, which is the sound here, says of itself: the
/// sample that is played first if it has an edit, and how many samples before
/// one are needed to decode it, if there is a group that says so.
fn said(file: &Path) -> (Option<u32>, Option<i16>) {
    let bytes = fs::read(file).expect("read");
    let track = bytes.windows(4).rposition(|at| at == b"trak");
    let track = &bytes[track.expect("a track")..];
    let behind = |mark: &[u8]| {
        let at = track.windows(mark.len()).position(|at| at == mark)?;
        Some(&track[at + mark.len()..])
    };
    // One entry of four bytes each: how long, and from where.
    let edit = behind(b"elst\0\0\0\0\0\0\0\x01").map(|rest| {
        let start = rest[4..8].try_into().expect("four bytes");
        u32::from_be_bytes(start)
    });
    let group = behind(b"sgpd\x01\0\0\0roll\0\0\0\x02\0\0\0\x01");
    assert_eq!(
        group.is_some(),
        behind(b"sbgp\0\0\0\0roll\0\0\0\x01").is_some()
    );
    (
        edit,
        group.map(|rest| i16::from_be_bytes([rest[0], rest[1]])),
    )
}

/// A copy, and what has to be true of it.
struct Case {
    what: &'static str,
    op: fn(&Path) -> MediaOp,
    kind: &'static str,
    /// What is played first, if an edit says so. It then has the group as well.
    edit: Option<usize>,
    /// The sample the click is at, in ffmpeg and in Apple's decoder.
    place: [usize; 2],
    /// The sample the flash is at, if there is one.
    flash: Option<usize>,
}

const CASES: [Case; 8] = [
    Case {
        what: "edit, alone",
        op: |out| alone("edited.m4a", out),
        kind: "m4a",
        edit: Some(LEAD),
        place: [CLICK; 2],
        flash: None,
    },
    Case {
        what: "edit, with a picture",
        op: |out| merged("edited.m4a", out),
        kind: "mp4",
        edit: Some(LEAD),
        place: [CLICK; 2],
        flash: Some(CLICK),
    },
    Case {
        what: "Apple's note, alone",
        op: |out| alone("noted.m4a", out),
        kind: "m4a",
        // It has the note again.
        edit: None,
        place: [CLICK; 2],
        flash: None,
    },
    Case {
        what: "Apple's note, alone in an MP4",
        op: |out| alone("noted.m4a", out),
        kind: "mp4",
        edit: Some(GUESS),
        place: [CLICK; 2],
        flash: None,
    },
    Case {
        what: "Apple's note, with a picture",
        op: |out| merged("noted.m4a", out),
        kind: "mp4",
        edit: Some(GUESS),
        place: [CLICK; 2],
        flash: Some(CLICK),
    },
    Case {
        what: "fragments, alone",
        op: |out| alone("fragments.mp4", out),
        kind: "m4a",
        // They say nothing of their start, and nor does the copy. Each player
        // does with it what it does with the fragments.
        edit: None,
        place: [CLICK + LEAD, CLICK + LEAD - GUESS],
        flash: None,
    },
    Case {
        what: "fragments, with a picture",
        op: |out| merged("fragments.mp4", out),
        kind: "mp4",
        edit: Some(0),
        place: [CLICK + LEAD; 2],
        flash: Some(CLICK),
    },
    Case {
        what: "MPEG-TS with a picture",
        op: joined,
        kind: "mp4",
        edit: Some(0),
        // The picture waits for the silence, so the two are together.
        place: [CLICK + LEAD; 2],
        flash: Some(CLICK + LEAD),
    },
];

fn near(what: &str, who: &str, got: usize, wanted: usize) {
    println!("{what}: the click is at {got} in {who}, and {wanted} is right");
    assert!(
        got.abs_diff(wanted) <= TOLERANCE,
        "{what}: the click is at {got} in {who}, not at {wanted}"
    );
}

#[test]
fn a_copied_click_is_where_it_was() {
    let folder = Folder::new("start");
    let ffmpeg = support::ffmpeg();
    let program = match ffmpeg.status() {
        Status::Ready(tool) => Some(&tool.program),
        status => {
            println!("not asked: {status}");
            None
        }
    };
    let spare = folder.0.join("spare.au");
    for (number, case) in CASES.iter().enumerate() {
        let out = folder.0.join(format!("{number}.{}", case.kind));
        run((case.op)(&out));
        let marked = case.edit.map(|_| -1);
        let edit = case.edit.map(|start| u32::try_from(start).expect("small"));
        assert_eq!(said(&out), (edit, marked), "{}", case.what);

        let [stated, heard] = case.place;
        if let Some(program) = program {
            let sound = decode(program, &out).expect("decoded without a warning");
            near(case.what, "ffmpeg", sound.loudest(), stated);
            if let Some(wanted) = case.flash {
                let got = flash(program, &out).expect("a picture");
                let wanted = wanted as f64 / RATE;
                assert!((got - wanted).abs() < 0.001, "{}: {got}", case.what);
            }
        }
        if has_apples() {
            let sound = decode_by_apple(&out, &spare).expect("decoded");
            near(case.what, "Apple's decoder", sound.loudest(), heard);
            let sound = play_by_apple(&out, &spare).expect("played");
            near(case.what, "Apple's player", sound.loudest(), heard);
        }
    }
}

/// The places above are those of the inputs.
#[test]
fn the_clicks_of_the_fixtures_are_where_they_are_taken_to_be() {
    let folder = Folder::new("start-inputs");
    let ffmpeg = support::ffmpeg();
    let spare = folder.0.join("spare.au");
    for (name, [stated, heard]) in [
        ("edited.m4a", [CLICK; 2]),
        ("noted.m4a", [CLICK; 2]),
        ("fragments.mp4", [CLICK + LEAD, CLICK + LEAD - GUESS]),
    ] {
        if let Status::Ready(tool) = ffmpeg.status() {
            let sound = decode(&tool.program, &fixture(name)).expect("decoded");
            near(name, "ffmpeg", sound.loudest(), stated);
        }
        if has_apples() {
            let sound = decode_by_apple(&fixture(name), &spare).expect("decoded");
            near(name, "Apple's decoder", sound.loudest(), heard);
        }
    }
}

/// Sound that starts after its picture has an edit that leaves nothing out, and
/// one in front of it that waits.
#[test]
fn a_click_in_sound_that_starts_late_is_late_by_that() {
    let folder = Folder::new("start-late");
    let ffmpeg = support::ffmpeg();
    let Status::Ready(tool) = ffmpeg.status() else {
        println!("skipped: {}", ffmpeg.status());
        return;
    };
    let input = folder.0.join("in.ts");
    let [picture, sound] = ["flash.mp4", "edited.m4a"].map(fixture);
    let args = format!(
        "-i {} -itsoffset 0.5 -i {} -c copy",
        picture.display(),
        sound.display()
    );
    make(&tool.program, &args, &input).expect("made");
    let out = folder.0.join("out.mp4");
    run(MediaOp::Remux {
        input: Input::new(&input, vec![h264(Container::Ts), aac(Container::Ts)]),
        out: Output::new(&out, Container::Mp4),
    });
    assert_eq!(said(&out).1, Some(-1));
    if has_apples() {
        let sound = play_by_apple(&out, &folder.0.join("spare.au")).expect("played");
        let wanted = CLICK + (0.5 * RATE) as usize;
        // The times of a transport stream are rounded, and so is the wait.
        near("late", "Apple's player", sound.loudest(), wanted);
    }
}
