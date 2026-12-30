//! Stopping a run that is under way.
//!
//! The inputs are made here, large enough for a merge to take a while:
//! the fixtures' own samples, repeated many times over, written with
//! Cutlass's writer. The run is stopped from the progress sink once it
//! reports that a quarter of the work is done, so the stop always lands in
//! the middle, wherever the machine is fast or slow.

mod support;

use std::{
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

/// How long a stop may take to come back. A stop is seen between two
/// samples; this leaves room for a loaded machine.
const PROMPT: Duration = Duration::from_secs(2);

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

/// What a sink saw of a run.
#[derive(Default)]
struct Seen {
    reports: Vec<f32>,
    stopped_at: Option<Instant>,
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
            if done >= STOP_AT && seen.stopped_at.is_none() {
                seen.stopped_at = Some(Instant::now());
                cancel.cancel();
            }
        };
        let result = support::block_on(CutlassBackend::new().run(op, &sink, cancel.clone()));
        let returned = Instant::now();
        let seen = seen.into_inner().expect("lock");

        let Some(stopped_at) = seen.stopped_at else {
            // The machine was faster than the reports: try a larger input.
            assert!(result.is_ok(), "{result:?}");
            assert!(attempt < TRIES, "no run was slow enough to stop");
            times *= 2;
            continue;
        };
        let error = result.expect_err("a stopped run does not succeed");
        assert!(
            matches!(error, MediaError::Cancelled),
            "expected the cancelled error, got {error:?}"
        );
        let took = returned.duration_since(stopped_at);
        assert!(took < PROMPT, "the stop took {took:?}");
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

/// Waits until `dir` holds only the two inputs again.
fn settles(dir: &Path) -> bool {
    let deadline = Instant::now() + PROMPT;
    while Instant::now() < deadline {
        if support::listing(dir) == ["audio.m4a", "video.mp4"] {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn dropping_the_run_in_the_middle_of_a_merge_leaves_nothing() {
    let mut times = FIRST_TIMES;
    for attempt in 1..=TRIES {
        let (dir, op) = large_merge("drop-merge", times);
        let latest = Mutex::new(0.0f32);
        let sink = |progress: Progress| *latest.lock().expect("lock") = fraction(progress);
        let backend = CutlassBackend::new();
        let finished = {
            let waker = Waker::from(Arc::new(Unpark(thread::current())));
            let mut cx = Context::from_waker(&waker);
            let mut run = pin!(backend.run(op, &sink, CancelToken::new()));
            let deadline = Instant::now() + support::PATIENCE;
            loop {
                if let Poll::Ready(result) = run.as_mut().poll(&mut cx) {
                    break Some(result);
                }
                if *latest.lock().expect("lock") >= STOP_AT {
                    // The temporary file is there while the run is.
                    assert_eq!(support::listing(&dir).len(), 3);
                    break None;
                }
                assert!(Instant::now() < deadline, "the run did not get going");
                thread::park_timeout(Duration::from_millis(50));
            }
            // The run is dropped here, unfinished.
        };
        if let Some(result) = finished {
            assert!(result.is_ok(), "{result:?}");
            assert!(attempt < TRIES, "no run was slow enough to drop");
            times *= 2;
            continue;
        }
        assert!(settles(&dir), "left behind: {:?}", support::listing(&dir));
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
