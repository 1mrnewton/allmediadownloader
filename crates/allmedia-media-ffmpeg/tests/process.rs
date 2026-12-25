//! What becomes of the process, the files and the future when things go
//! well and when they do not, with a program that stands in for ffmpeg.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp, MediaOutput,
    NoProgress, Output, Progress, ProgressSink, StreamDesc, VideoCodec,
};
use support::{StandIn, block_on, names, poll_for, scratch, wait_until};

/// How long a stop may take.
const AT_ONCE: Duration = Duration::from_secs(1);

const VIDEO: &str = "[info]   Stream #0:0: Video: h264 (Main), yuv420p, 160x120, 25 fps\n";

fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = u32::try_from(body.len() + 8).expect("small");
    [&size.to_be_bytes(), &name[..], body].concat()
}

/// As much of an MP4 file as the backend looks at.
fn mp4() -> Vec<u8> {
    let entries = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &boxed(b"avc1", &[0; 40])].concat();
    let table = boxed(b"stbl", &boxed(b"stsd", &entries));
    let track = boxed(b"trak", &boxed(b"mdia", &boxed(b"minf", &table)));
    [boxed(b"moov", &track), boxed(b"mdat", &[7; 200])].concat()
}

fn h264() -> StreamDesc {
    StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4)
}

/// A stand-in, an input and a folder for the output.
struct Scene {
    stand_in: StandIn,
    input: PathBuf,
    out: PathBuf,
}

impl Scene {
    /// `duration` is what the program says of the input's length.
    fn new(name: &str, work: &str, duration: &str) -> Self {
        let root = scratch(name);
        let stand_in = StandIn::new(root.join("bin"), &format!("look=look\nwork={work}"));
        let look = format!(
            "[info] Input #0, mov,mp4, from 'file:x':\n\
             [info]   Duration: {duration}, start: 0.000000, bitrate: 1 kb/s\n{VIDEO}"
        );
        fs::write(stand_in.folder.join("look"), look).expect("say what it sees");
        let input = root.join("in.mp4");
        fs::write(&input, mp4()).expect("an input");
        let out = root.join("out");
        fs::create_dir(&out).expect("a folder for the output");
        Self {
            stand_in,
            input,
            out,
        }
    }

    fn output(&self) -> PathBuf {
        self.out.join("clip.mkv")
    }

    fn remux(&self) -> MediaOp {
        MediaOp::Remux {
            input: Input::new(&self.input, vec![h264()]),
            out: Output::new(self.output(), Container::Mkv),
        }
    }

    fn run(&self, op: MediaOp, progress: &dyn ProgressSink) -> Result<MediaOutput, MediaError> {
        let backend = self.stand_in.backend();
        block_on(backend.run(op, progress, CancelToken::new()))
    }

    fn fails(&self) -> MediaError {
        let error = self
            .run(self.remux(), &NoProgress)
            .expect_err("the stand-in fails");
        assert_eq!(names(&self.out), [""; 0], "after {error}");
        error
    }
}

#[test]
fn a_run_that_goes_well() {
    let scene = Scene::new("well", "", "00:00:03.00");
    fs::write(scene.output(), "an earlier file").expect("write");
    let seen = Mutex::new(Vec::new());
    let sink = |progress| seen.lock().expect("lock").push(progress);
    let done = scene.run(scene.remux(), &sink).expect("done");
    assert_eq!(done.path, scene.output());
    assert_eq!(done.container, Container::Mkv);
    assert_eq!(done.streams, [h264().in_container(Container::Mkv)]);
    assert_eq!(names(&scene.out), ["clip.mkv"]);
    assert_eq!(fs::read(scene.output()).expect("read"), b"all of it");

    let seen = seen.into_inner().expect("lock");
    assert!(!seen.is_empty());
    let mut last = 0.0;
    for progress in seen {
        let Progress::Fraction(done) = progress else {
            panic!("the length is known, and yet {progress:?}");
        };
        assert!(done > last && done < 1.0, "{done} after {last}");
        last = done;
    }
}

#[test]
fn bytes_when_the_length_is_not_known() {
    let scene = Scene::new("no-length", "", "N/A");
    let seen = Mutex::new(Vec::new());
    let sink = |progress| seen.lock().expect("lock").push(progress);
    scene.run(scene.remux(), &sink).expect("done");
    let seen = seen.into_inner().expect("lock");
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|p| matches!(p, Progress::Bytes(1..=300))),
        "{seen:?}"
    );
}

#[test]
fn a_cancel_ends_the_process() {
    let scene = Scene::new("cancel", "hang", "00:00:03.00");
    let backend = scene.stand_in.backend();
    let cancel = CancelToken::new();
    let cancelled_at = thread::scope(|scope| {
        let canceller = scope.spawn(|| {
            wait_until("the program is at work", || scene.stand_in.has_hung());
            assert_eq!(names(&scene.out).len(), 1, "a temporary file");
            let now = Instant::now();
            cancel.cancel();
            now
        });
        let error = block_on(backend.run(scene.remux(), &NoProgress, cancel.clone()))
            .expect_err("cancelled");
        let ended = Instant::now();
        assert!(error.is_cancelled(), "{error}");
        ended - canceller.join().expect("joined")
    });
    assert!(cancelled_at < AT_ONCE, "it took {cancelled_at:?}");
    assert_eq!(names(&scene.out), [""; 0]);
    assert!(!scene.stand_in.is_alive());
}

#[test]
fn dropping_the_future_ends_the_process() {
    let scene = Scene::new("drop", "hang", "00:00:03.00");
    fs::write(scene.output(), "an earlier file").expect("write");
    let backend = scene.stand_in.backend();
    let mut run = backend.run(scene.remux(), &NoProgress, CancelToken::new());
    while !scene.stand_in.has_hung() {
        poll_for(&mut run, Duration::from_millis(10)).expect_err("it hangs");
    }
    drop(run);
    let dropped = Instant::now();
    wait_until("the temporary file is gone", || {
        names(&scene.out) == ["clip.mkv"]
    });
    assert!(dropped.elapsed() < AT_ONCE);
    assert!(!scene.stand_in.is_alive());
    assert_eq!(fs::read(scene.output()).expect("read"), b"an earlier file");
}

#[test]
fn a_future_that_is_never_polled_starts_nothing() {
    let scene = Scene::new("unpolled", "hang", "00:00:03.00");
    let backend = scene.stand_in.backend();
    let starts = scene.stand_in.starts().len();
    drop(backend.run(scene.remux(), &NoProgress, CancelToken::new()));
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = block_on(backend.run(scene.remux(), &NoProgress, cancel)).expect_err("cancelled");
    assert!(error.is_cancelled());
    assert_eq!(scene.stand_in.starts().len(), starts);
    assert_eq!(names(&scene.out), [""; 0]);
}

#[test]
fn a_flood_of_messages_does_not_hang_the_run() {
    for (name, work) in [("flood", "flood"), ("flood-line", "flood-without-lines")] {
        let scene = Scene::new(name, work, "00:00:03.00");
        let MediaError::Backend { backend, message } = scene.fails() else {
            panic!("another error");
        };
        assert_eq!(backend, "ffmpeg");
        assert!(message.ends_with("and this is the last of it"), "{message}");
        assert!(message.len() < 8 * 1024, "{} bytes", message.len());
        assert!(message.lines().count() <= 12, "{message}");
    }
}

#[test]
fn the_error_is_what_the_program_said() {
    let scene = Scene::new("fail", "fail", "00:00:03.00");
    assert_eq!(
        scene.fails().to_string(),
        "ffmpeg failed: Could not write header\nConversion failed!"
    );
}

#[test]
fn a_full_disk_is_the_file_systems_error() {
    let scene = Scene::new("full", "full-disk", "00:00:03.00");
    match scene.fails() {
        MediaError::Io { path, source } => {
            assert_eq!(path, scene.output());
            assert_eq!(source.kind(), std::io::ErrorKind::StorageFull);
        }
        other => panic!("another error: {other}"),
    }
}

/// What ffmpeg 8.1 says when it stops at a damaged header of an AAC frame.
fn damage(stream: usize) -> String {
    let invalid = "Invalid data found when processing input";
    format!(
        "[aac_adtstoasc @ 0x1] [error] Error parsing ADTS frame header!\n\
         [mp4 @ 0x2] [error] Error applying bitstream filters to an output packet for stream \
         #{stream}: {invalid}\n\
         [aost#0:{stream}/copy @ 0x3] [error] Error submitting a packet to the muxer: {invalid}\n\
         [out#0/mp4 @ 0x4] [error] Error muxing a packet\n\
         [out#0/mp4 @ 0x4] [error] Task finished with error code: -1094995529 ({invalid})\n"
    )
}

#[track_caller]
fn is_damaged(error: &MediaError, input: &Path) {
    match error {
        MediaError::InputUnreadable { path, reason } => {
            assert_eq!(path, input);
            assert_eq!(reason, "it is damaged");
        }
        other => panic!("another error: {other}"),
    }
}

#[test]
fn a_single_input_that_is_damaged_is_named() {
    let scene = Scene::new("damaged", "say", "00:00:03.00");
    let said = scene.stand_in.folder.join("said");
    let all = damage(0);
    // Both lines, and each alone.
    let lines: Vec<&str> = all.lines().collect();
    for text in [&all, lines[0], lines[1]] {
        fs::write(&said, format!("{text}\n")).expect("write");
        is_damaged(&scene.fails(), &scene.input);
    }
    // A full disk is the reason when there is one.
    fs::write(&said, all + "[error] No space left on device\n").expect("write");
    let error = scene.fails();
    assert!(matches!(error, MediaError::Io { .. }), "{error}");
}

#[test]
fn the_damaged_one_of_two_inputs_is_named() {
    let scene = Scene::new("damaged-of-two", "say", "00:00:03.00");
    let look = scene.stand_in.folder.join("look");
    let mut text = fs::read_to_string(&look).expect("read");
    text.push_str(
        "[info] Input #1, mov,mp4, from 'file:y':\n\
         [info]   Duration: 00:00:03.00, start: 0.000000, bitrate: 1 kb/s\n\
         [info]   Stream #1:0: Audio: aac (LC), 44100 Hz, mono, fltp\n",
    );
    fs::write(&look, text).expect("write");
    let second = scene.input.with_file_name("a.m4a");
    fs::write(&second, mp4()).expect("write");
    let fails = |said: &str| {
        fs::write(scene.stand_in.folder.join("said"), said).expect("write");
        let aac = StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a);
        let op = MediaOp::Merge {
            video: Input::new(&scene.input, vec![h264()]),
            audio: vec![Input::new(&second, vec![aac])],
            subtitles: vec![],
            out: Output::new(scene.output(), Container::Mkv),
        };
        let error = scene.run(op, &NoProgress).expect_err("the stand-in fails");
        assert_eq!(names(&scene.out), [""; 0], "after {error}");
        error
    };
    is_damaged(&fails(&damage(0)), &scene.input);
    is_damaged(&fails(&damage(1)), &second);
    // No stream is named, but a file is.
    let adts = "[aac_adtstoasc @ 0x1] [error] Error parsing ADTS frame header!\n";
    let named = format!(
        "[warning] file:{}: corrupt input packet in stream 0\n{adts}",
        second.display()
    );
    is_damaged(&fails(&named), &second);
    // Nothing says which of them it is.
    let error = fails(adts);
    assert_eq!(
        error.to_string(),
        "ffmpeg failed: Error parsing ADTS frame header!"
    );
}

#[test]
fn success_is_not_taken_on_trust() {
    // Half a file with exit status 0, and none at all.
    let scene = Scene::new("short", "cut-short", "00:00:03.00");
    match scene.fails() {
        MediaError::InputUnreadable { path, reason } => {
            assert_eq!(path, scene.input);
            assert_eq!(reason, "it is cut short");
        }
        other => panic!("another error: {other}"),
    }
    let scene = Scene::new("nothing", "write-nothing", "00:00:03.00");
    assert_eq!(scene.fails().to_string(), "ffmpeg failed: it wrote nothing");
}

#[test]
fn a_process_left_behind_does_not_hold_the_run() {
    let scene = Scene::new("left", "leave-a-child", "00:00:03.00");
    let started = Instant::now();
    scene.run(scene.remux(), &NoProgress).expect("done");
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(names(&scene.out), ["clip.mkv"]);
}

#[test]
fn a_program_that_is_gone_is_an_error() {
    let scene = Scene::new("gone", "", "00:00:03.00");
    let backend = scene.stand_in.backend();
    fs::remove_file(scene.stand_in.program()).expect("uninstalled");
    let error = block_on(backend.run(scene.remux(), &NoProgress, CancelToken::new()))
        .expect_err("there is no program");
    let text = error.to_string();
    assert!(text.starts_with("ffmpeg failed: can't run "), "{text}");
    assert_eq!(names(&scene.out), [""; 0]);
}

#[test]
fn a_missing_folder_is_not_made() {
    let scene = Scene::new("no-folder", "", "00:00:03.00");
    fs::remove_dir(&scene.out).expect("remove");
    match scene.run(scene.remux(), &NoProgress) {
        Err(MediaError::Io { path, source }) => {
            assert_eq!(path, scene.output());
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("not what was expected: {other:?}"),
    }
    assert!(!scene.out.exists());
}

#[test]
fn the_input_that_is_wrong_is_named() {
    let scene = Scene::new("named", "", "00:00:03.00");
    // It opens the first of two and not the second.
    let look = scene.stand_in.folder.join("look");
    let mut text = fs::read_to_string(&look).expect("read");
    text.push_str("[mov,mp4 @ 0x1] [error] moov atom not found\n");
    text.push_str("[error] Error opening input file file:x.\n");
    fs::write(&look, text).expect("write");
    let second = scene.input.with_file_name("a.m4a");
    fs::write(&second, mp4()).expect("write");
    let aac = StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a);
    let op = MediaOp::Merge {
        video: Input::new(&scene.input, vec![h264()]),
        audio: vec![Input::new(&second, vec![aac])],
        subtitles: vec![],
        out: Output::new(scene.output(), Container::Mkv),
    };
    match scene.run(op, &NoProgress) {
        Err(MediaError::InputUnreadable { path, reason }) => {
            assert_eq!(path, second);
            assert_eq!(reason, "moov atom not found");
        }
        other => panic!("not what was expected: {other:?}"),
    }
}

/// Writes an init piece and `count` pieces after it.
fn pieces(folder: &Path, count: usize) -> (PathBuf, Vec<PathBuf>) {
    let init = folder.join("init.mp4");
    fs::write(&init, mp4()).expect("write");
    let segments = (0..count)
        .map(|n| {
            let path = folder.join(format!("{n}.m4s"));
            let body = format!("piece number {n}");
            fs::write(&path, boxed(b"mdat", body.as_bytes())).expect("write");
            path
        })
        .collect();
    (init, segments)
}

fn join(scene: &Scene, init: PathBuf, segments: Vec<PathBuf>) -> MediaOp {
    MediaOp::JoinSegments {
        init: Some(init),
        segments,
        streams: vec![h264()],
        out: Output::new(scene.output(), Container::Mkv),
    }
}

#[test]
fn pieces_arrive_whole_and_in_order() {
    let scene = Scene::new("pieces", "copy", "N/A");
    let (init, segments) = pieces(scene.input.parent().expect("a folder"), 700);
    let mut expected = fs::read(&init).expect("read");
    for segment in &segments {
        expected.extend(fs::read(segment).expect("read"));
    }
    let seen = Mutex::new(Vec::new());
    let sink = |progress| seen.lock().expect("lock").push(progress);
    scene
        .run(join(&scene, init, segments), &sink)
        .expect("done");
    assert!(fs::read(scene.output()).expect("read") == expected);
    // Their number does not show on the command line.
    let starts = scene.stand_in.starts();
    let work = starts.last().expect("it ran");
    assert!(work.len() < 40, "{work:?}");
    assert!(work.contains(&"pipe:0".into()));
    // The length of a pipe is not known, but that of the pieces is.
    let seen = seen.into_inner().expect("lock");
    assert!(seen.iter().all(|p| matches!(p, Progress::Fraction(_))));
}

#[test]
fn pieces_nobody_read_are_an_error() {
    let scene = Scene::new("unread", "lose-interest", "N/A");
    let folder = scene.input.parent().expect("a folder").to_owned();
    let (init, segments) = pieces(&folder, 1);
    fs::write(&segments[0], boxed(b"mdat", &vec![1; 4 * 1024 * 1024])).expect("write");
    let error = scene
        .run(join(&scene, init, segments), &NoProgress)
        .expect_err("it stopped reading");
    assert!(
        error.to_string().contains("before the end of its input"),
        "{error}"
    );
    assert_eq!(names(&scene.out), [""; 0]);
}

#[test]
fn damage_among_pieces_is_not_put_on_one_of_them() {
    let scene = Scene::new("damaged-piece", "say", "N/A");
    fs::write(scene.stand_in.folder.join("said"), damage(0)).expect("write");
    let (init, segments) = pieces(scene.input.parent().expect("a folder"), 3);
    let error = scene
        .run(join(&scene, init, segments), &NoProgress)
        .expect_err("the stand-in fails");
    assert_eq!(error.path(), None);
    let text = error.to_string();
    assert!(text.contains("Error parsing ADTS frame header!"), "{text}");
    assert_eq!(names(&scene.out), [""; 0]);
}

#[test]
fn a_missing_piece_is_named() {
    let scene = Scene::new("missing-piece", "copy", "N/A");
    let (init, segments) = pieces(scene.input.parent().expect("a folder"), 5);
    fs::remove_file(&segments[3]).expect("remove");
    let missing = segments[3].clone();
    match scene.run(join(&scene, init, segments), &NoProgress) {
        Err(MediaError::InputMissing { path }) => assert_eq!(path, missing),
        other => panic!("not what was expected: {other:?}"),
    }
}
