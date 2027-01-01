//! Stopping a run that is under way.
//!
//! The inputs are made here, large enough for a merge to take a while:
//! the fixtures' own samples, repeated many times over, written with
//! Cutlass's writer. The run is stopped at its first report that a quarter of
//! the work is done, by its own thread, which stands at that place meanwhile.
//! So the stop always lands in the middle, and no other thread has to get its
//! turn in time. That the run ends there and then is seen by how much more it
//! writes, and not by how long it takes.

mod support;

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    task::{Context, Poll, Wake, Waker},
    thread,
    time::{Duration, Instant},
};

use allmedia_media::{
    BoxFuture, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp, MediaOutput,
    Output, Progress,
};
use allmedia_media_cutlass::CutlassBackend;

use support::{
    aac, h264,
    ts::{self, Pieces},
};

/// The share of the work after which a run is stopped.
const STOP_AT: f32 = 0.25;

/// How much a run may still write after it was stopped. It reports when it has
/// read from an input, and looks for a stop before it reads the next sample.
/// In between it writes what it has in hand: the 256 KiB that it writes at a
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

type Outcome = Result<MediaOutput, MediaError>;

/// How a run is stopped.
#[derive(Clone, Copy)]
enum Stop {
    Cancel,
    Drop,
}

/// A run that is polled by its own thread. The backend wakes whoever waits for
/// a run from the thread that does the work, at every report and at the end,
/// and this waker polls the run right there. What is done about a report is
/// therefore done while the run stands at the place that it reported.
struct Run {
    /// `None` once it has ended or was dropped.
    going: Mutex<Option<BoxFuture<'static, Outcome>>>,
    /// The last report.
    latest: Arc<Mutex<f32>>,
    stop: Stop,
    cancel: CancelToken,
    dir: PathBuf,
    inputs: &'static [&'static str],
    /// The file that it was writing to when it was stopped, and how much was in
    /// it.
    stopped: Mutex<Option<(File, u64)>>,
    /// Told how it ended, or `None` when it was dropped.
    ended: mpsc::Sender<Option<Outcome>>,
}

impl Run {
    /// Polls it, and says whether it goes on.
    fn poll(self: &Arc<Self>, going: &mut Option<BoxFuture<'static, Outcome>>) -> bool {
        let Some(run) = going else { return false };
        let waker = Waker::from(Arc::clone(self));
        let Poll::Ready(outcome) = run.as_mut().poll(&mut Context::from_waker(&waker)) else {
            return true;
        };
        *going = None;
        self.ended.send(Some(outcome)).ok();
        false
    }
}

impl Wake for Run {
    fn wake(self: Arc<Self>) {
        let mut going = self.going.lock().expect("lock");
        if !self.poll(&mut going) || *self.latest.lock().expect("lock") < STOP_AT {
            return;
        }
        let mut stopped = self.stopped.lock().expect("lock");
        if stopped.is_none()
            && let Some(file) = temporary(&self.dir, self.inputs)
        {
            let written = length(&file);
            *stopped = Some((file, written));
            match self.stop {
                Stop::Cancel => self.cancel.cancel(),
                Stop::Drop => {
                    *going = None;
                    self.ended.send(None).ok();
                }
            }
        }
    }
}

/// A run that was stopped in the middle.
struct Stopped {
    dir: PathBuf,
    /// How it ended; `None` for one that was dropped.
    outcome: Option<Outcome>,
    /// The file that it was writing to, and how much was in it at the stop.
    file: File,
    written: u64,
    /// Its last report.
    last: f32,
}

impl Stopped {
    /// That it went no further than what it had in hand.
    fn assert_no_more(&self) {
        let (more, written) = (length(&self.file) - self.written, self.written);
        assert!(more <= IN_HAND, "{more} bytes more after {written}");
        // It was in the middle: a good part done, and not all of it.
        let last = self.last;
        assert!((STOP_AT..1.0).contains(&last), "stopped at {last}");
    }
}

/// Stops a run once it is a quarter done. `make` makes one of a size out of
/// `inputs`, and `first` is the size for the first try.
fn stopped(
    stop: Stop,
    first: u32,
    inputs: &'static [&'static str],
    make: impl Fn(u32) -> (PathBuf, MediaOp),
) -> Stopped {
    let mut times = first;
    for _ in 0..TRIES {
        let (dir, op) = make(times);
        let cancel = CancelToken::new();
        let latest = Arc::new(Mutex::new(0.0));
        let going: BoxFuture<'static, Outcome> = Box::pin({
            let (cancel, latest) = (cancel.clone(), Arc::clone(&latest));
            async move {
                let sink = |progress| *latest.lock().expect("lock") = fraction(progress);
                CutlassBackend::new().run(op, &sink, cancel).await
            }
        });
        let (ended, end) = mpsc::channel();
        let run = Arc::new(Run {
            going: Mutex::new(Some(going)),
            latest,
            stop,
            cancel,
            dir: dir.clone(),
            inputs,
            stopped: Mutex::new(None),
            ended,
        });
        // This starts it. The rest is up to its own thread.
        run.poll(&mut run.going.lock().expect("lock"));
        let outcome = end
            .recv_timeout(support::PATIENCE)
            .expect("no end of the run in 60 s: it hangs");
        let last = *run.latest.lock().expect("lock");
        if let Some((file, written)) = run.stopped.lock().expect("lock").take() {
            return Stopped {
                dir,
                outcome,
                file,
                written,
                last,
            };
        }
        // It was through before its next report was due: a larger input.
        assert!(matches!(outcome, Some(Ok(_))), "{outcome:?}");
        times *= 2;
    }
    panic!("no run could be stopped");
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

/// The inputs of [`large_merge`] and of [`long_join`].
const TWO: &[&str] = &["audio.m4a", "video.mp4"];
const PIECES: &[&str] = &["piece-0.ts", "piece-1.ts", "piece-2.ts"];

#[test]
fn a_cancel_in_the_middle_of_a_merge_stops_it_and_leaves_nothing() {
    let run = stopped(Stop::Cancel, FIRST_TIMES, TWO, |times| {
        large_merge("cancel-merge", times)
    });
    was_cancelled(&run, TWO);
}

#[test]
fn a_cancel_in_the_middle_of_a_transport_stream_stops_it_and_leaves_nothing() {
    let run = stopped(Stop::Cancel, 2000, PIECES, |times| {
        long_join("cancel-ts", times)
    });
    was_cancelled(&run, PIECES);
}

fn was_cancelled(run: &Stopped, inputs: &[&str]) {
    let outcome = &run.outcome;
    assert!(
        matches!(outcome, Some(Err(MediaError::Cancelled))),
        "expected the cancelled error, got {outcome:?}"
    );
    run.assert_no_more();
    // Neither the output nor the temporary file is left.
    assert_eq!(support::listing(&run.dir), inputs);
}

#[test]
fn dropping_the_run_in_the_middle_of_a_merge_leaves_nothing() {
    let run = stopped(Stop::Drop, FIRST_TIMES, TWO, |times| {
        large_merge("drop-merge", times)
    });
    assert!(run.outcome.is_none(), "{:?}", run.outcome);
    // Nobody waits for it any more, and it ends by itself. A minute only ends a
    // hang.
    let hangs = Instant::now() + support::PATIENCE;
    loop {
        let left = support::listing(&run.dir);
        if left == TWO {
            break;
        }
        assert!(!left.iter().any(|name| name == "out.mp4"), "it went on");
        assert!(Instant::now() < hangs, "left behind after 60 s: {left:?}");
        thread::sleep(Duration::from_millis(5));
    }
    run.assert_no_more();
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
