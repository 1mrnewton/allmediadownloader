//! Stopping a run that is under way.
//!
//! The inputs are made here, large enough for a merge to take a while:
//! the fixtures' own samples, repeated many times over, written with
//! Cutlass's writer. The run is stopped from the progress sink once it
//! reports that a quarter of the work is done, so the stop always lands in
//! the middle, wherever the machine is fast or slow. That it stops there and
//! then is seen by how much more it writes, and not by how long it takes.

mod support;

use std::{
    fs::File,
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

use allmedia_media::{
    CancelToken, Container, Input, MediaBackend, MediaError, MediaOp, Output, Progress,
};
use allmedia_media_cutlass::CutlassBackend;

use support::{
    aac, h264,
    ts::{self, Pieces},
};

/// The share of the work after which a run is stopped.
const STOP_AT: f32 = 0.25;

/// How much a run may still write after it was stopped. A stop is seen between
/// two samples, so that is what it has in hand: the 256 KiB that it writes at a
/// time, and the sample that it is at. What was left to write is many times
/// more.
const IN_HAND: u64 = 2 * 256 * 1024;

/// How many times over the fixtures are repeated for the first try, and
/// how often that is doubled when a run still finishes before it reports
/// a quarter done.
const FIRST_TIMES: u32 = 4000;
const TRIES: u32 = 5;

/// A merge of the two fixtures grown `times` over, in a new folder.
fn large_merge(name: &str, times: u32) -> (PathBuf, MediaOp) {
    let dir = support::scratch(name);
    support::grow("h264.mp4", times, &dir.join("video.mp4"));
    support::grow("aac.m4a", times, &dir.join("audio.m4a"));
    let op = MediaOp::Merge {
        video: Input::new(dir.join("video.mp4"), vec![h264(Container::Mp4)]),
        audio: vec![Input::new(dir.join("audio.m4a"), vec![aac(Container::M4a)])],
        subtitles: vec![],
        out: Output::new(dir.join("out.mp4"), Container::Mp4),
    };
    (dir, op)
}

/// The temporary file that a run in `dir` is writing to, unless it is done
/// with it. Open, it can still be asked for its length after it was deleted.
fn temporary(dir: &Path, inputs: &[&str]) -> Option<File> {
    let mut names = support::listing(dir).into_iter();
    let name = names.find(|name| name != "out.mp4" && !inputs.contains(&name.as_str()))?;
    File::open(dir.join(name)).ok()
}

fn length(file: &File) -> u64 {
    file.metadata().expect("the length of the file").len()
}

/// What a sink saw of a run.
#[derive(Default)]
struct Seen {
    reports: Vec<f32>,
    /// What had been written when it was stopped.
    stopped: Option<(File, u64)>,
}

fn fraction(progress: Progress) -> f32 {
    match progress {
        Progress::Fraction(done) => done,
        Progress::Bytes(_) => panic!("the backend knows the size of its work"),
    }
}

/// A join of a transport stream, its three pieces `times` over, in a new
/// folder. The clock starts again with every round.
fn long_join(name: &str, times: u32) -> (PathBuf, MediaOp) {
    let dir = support::scratch(name);
    let three = Pieces::of("h264").write(&dir);
    let segments = (0..times).flat_map(|_| three.clone()).collect();
    let op = ts::join(segments, &dir, Container::Mp4);
    (dir, op)
}

#[test]
fn a_cancel_in_the_middle_of_a_merge_stops_it_and_leaves_nothing() {
    stops_and_leaves(FIRST_TIMES, &["audio.m4a", "video.mp4"], |times| {
        large_merge("cancel-merge", times)
    });
}

#[test]
fn a_cancel_in_the_middle_of_a_transport_stream_stops_it_and_leaves_nothing() {
    stops_and_leaves(2000, &["piece-0.ts", "piece-1.ts", "piece-2.ts"], |times| {
        long_join("cancel-ts", times)
    });
}

/// Cancels a run once it is a quarter done. `make` makes one of a size.
fn stops_and_leaves(first: u32, inputs: &[&str], make: impl Fn(u32) -> (PathBuf, MediaOp)) {
    let mut times = first;
    for attempt in 1..=TRIES {
        let (dir, op) = make(times);
        let cancel = CancelToken::new();
        let seen = Mutex::new(Seen::default());
        let sink = |progress: Progress| {
            let mut seen = seen.lock().expect("lock");
            let done = fraction(progress);
            seen.reports.push(done);
            if done >= STOP_AT
                && seen.stopped.is_none()
                && let Some(file) = temporary(&dir, inputs)
            {
                cancel.cancel();
                let written = length(&file);
                seen.stopped = Some((file, written));
            }
        };
        let result = support::block_on(CutlassBackend::new().run(op, &sink, cancel.clone()));
        let seen = seen.into_inner().expect("lock");

        let (Err(error), Some((file, written))) = (&result, seen.stopped) else {
            // The machine was faster than the reports, and all was written
            // when the stop came: try a larger input.
            assert!(result.is_ok(), "{result:?}");
            assert!(attempt < TRIES, "no run could be stopped");
            times *= 2;
            continue;
        };
        assert!(
            matches!(error, MediaError::Cancelled),
            "expected the cancelled error, got {error:?}"
        );
        let more = length(&file) - written;
        assert!(more <= IN_HAND, "{more} bytes more after {written}");
        drop(file);
        // It was in the middle: a good part done, and not all of it.
        let last = seen.reports.last().copied().expect("a report");
        assert!((STOP_AT..1.0).contains(&last), "stopped at {last}");
        // Neither the output nor the temporary file is left.
        assert_eq!(support::listing(&dir), inputs);
        return;
    }
}

/// Wakes by unparking the thread that waits.
struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Waits until a run that was dropped is over, and says whether it was stopped:
/// only the two inputs are left. Otherwise all was written before that, and the
/// output is there too. A minute only ends a hang.
fn was_stopped(dir: &Path) -> bool {
    let hangs = Instant::now() + support::PATIENCE;
    loop {
        let left = support::listing(dir);
        if left == ["audio.m4a", "video.mp4"] {
            return true;
        }
        if left == ["audio.m4a", "out.mp4", "video.mp4"] {
            return false;
        }
        assert!(Instant::now() < hangs, "left behind after 60 s: {left:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn dropping_the_run_in_the_middle_of_a_merge_leaves_nothing() {
    let mut times = FIRST_TIMES;
    for attempt in 1..=TRIES {
        let (dir, op) = large_merge("drop-merge", times);
        let inputs = ["audio.m4a", "video.mp4"];
        let latest = Mutex::new(0.0f32);
        let sink = |progress: Progress| *latest.lock().expect("lock") = fraction(progress);
        let backend = CutlassBackend::new();
        let dropped = {
            let waker = Waker::from(Arc::new(Unpark(thread::current())));
            let mut cx = Context::from_waker(&waker);
            let mut run = pin!(backend.run(op, &sink, CancelToken::new()));
            let deadline = Instant::now() + support::PATIENCE;
            loop {
                if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                    break Err(result);
                }
                // The temporary file is there while the run is.
                if *latest.lock().expect("lock") >= STOP_AT
                    && let Some(file) = temporary(&dir, &inputs)
                {
                    break Ok(file);
                }
                assert!(Instant::now() < deadline, "the run did not get going");
                thread::park_timeout(Duration::from_millis(50));
            }
            // The run is dropped here, unfinished.
        };
        let written = match dropped {
            Ok(file) => {
                let written = length(&file);
                was_stopped(&dir).then_some((file, written))
            }
            Err(result) => {
                assert!(result.is_ok(), "{result:?}");
                None
            }
        };
        let Some((file, written)) = written else {
            assert!(attempt < TRIES, "no run was slow enough to drop");
            times *= 2;
            continue;
        };
        let more = length(&file) - written;
        assert!(more <= IN_HAND, "{more} bytes more after {written}");
        return;
    }
}

#[test]
fn a_cancel_before_the_start_writes_nothing() {
    let dir = support::scratch("cancel-first");
    let op = MediaOp::Remux {
        input: Input::new(
            support::place("av.frag.mp4", &dir).expect("place"),
            vec![h264(Container::Mp4), aac(Container::Mp4)],
        ),
        out: Output::new(dir.join("out.mp4"), Container::Mp4),
    };
    let cancel = CancelToken::new();
    cancel.cancel();
    let result =
        support::block_on(CutlassBackend::new().run(op, &allmedia_media::NoProgress, cancel));
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert_eq!(support::listing(&dir), ["av.frag.mp4"]);
}
