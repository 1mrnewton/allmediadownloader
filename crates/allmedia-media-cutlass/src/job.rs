//! One run: the work on a thread of its own, and the future that waits for
//! it.
//!
//! Copying a file is blocking work, and `run` must not block whoever polls
//! it, so the work gets a thread. The crate has no async runtime to lean
//! on, and needs none: the thread and the future share one slot behind a
//! mutex. The thread puts its progress and, at the end, its result there
//! and wakes the future; the future hands the progress to the caller's
//! sink and returns the result.
//!
//! The sink is borrowed for the length of the run and cannot move to the
//! thread, which is why progress takes this way round: the sink is only
//! ever called while the future is being polled.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
    thread,
};

use allmedia_media::{CancelToken, MediaError, MediaOutput, Progress, ProgressSink};

use crate::NAME;

type Outcome = Result<MediaOutput, MediaError>;

/// What the thread and the future share.
#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    /// Set when the future is dropped before the work is done. Nobody is
    /// waiting any more, so the work stops as it does for a cancel.
    abandoned: AtomicBool,
}

#[derive(Default)]
struct Slot {
    /// The newest progress the future has not passed on yet.
    progress: Option<Progress>,
    done: Option<Outcome>,
    waker: Option<Waker>,
}

impl Shared {
    /// Every change to the slot is one assignment, so a poisoned lock still
    /// guards a sound value.
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the slot, then wakes the future with the lock released.
    fn update(&self, change: impl FnOnce(&mut Slot)) {
        let waker = {
            let mut slot = self.slot();
            change(&mut slot);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// The work's side of a run: where it asks whether to stop and says how far
/// it is.
pub(crate) struct Control {
    shared: Arc<Shared>,
    cancel: CancelToken,
}

impl Control {
    /// Whether the work should stop: the caller cancelled, or dropped the
    /// future.
    pub(crate) fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.shared.abandoned.load(Ordering::SeqCst)
    }

    pub(crate) fn report(&self, progress: Progress) {
        self.shared.update(|slot| slot.progress = Some(progress));
    }

    /// A control nobody stops and nobody listens to, for tests of the
    /// parts that take one.
    #[cfg(test)]
    pub(crate) fn idle() -> Self {
        Self {
            shared: Arc::new(Shared::default()),
            cancel: CancelToken::new(),
        }
    }
}

/// Puts a result in the slot when the work ends, however it ends. A panic
/// in the work would otherwise leave the future waiting for ever.
struct Finish {
    shared: Arc<Shared>,
    posted: bool,
}

impl Finish {
    fn with(mut self, outcome: Outcome) {
        self.posted = true;
        self.shared.update(|slot| slot.done = Some(outcome));
    }
}

impl Drop for Finish {
    fn drop(&mut self) {
        if self.posted {
            return;
        }
        self.shared.update(|slot| {
            slot.done = Some(Err(MediaError::backend(
                NAME,
                "the work stopped without a result",
            )));
        });
    }
}

/// Starts `work` on a thread of its own and returns the future that waits
/// for it. Progress the work reports reaches `sink` while that future is
/// polled.
pub(crate) fn start<'a>(
    work: impl FnOnce(&Control) -> Outcome + Send + 'static,
    sink: &'a dyn ProgressSink,
    cancel: CancelToken,
) -> Result<Running<'a>, MediaError> {
    let shared = Arc::new(Shared::default());
    let control = Control {
        shared: Arc::clone(&shared),
        cancel,
    };
    let finish = Finish {
        shared: Arc::clone(&shared),
        posted: false,
    };
    thread::Builder::new()
        .name("allmedia-media-cutlass".into())
        .spawn(move || {
            let outcome = work(&control);
            finish.with(outcome);
        })
        .map_err(|error| MediaError::backend(NAME, format!("could not start a thread: {error}")))?;
    Ok(Running {
        shared,
        sink,
        finished: false,
    })
}

/// A run in progress. Resolves with the work's result once the work has
/// ended and cleaned up after itself; dropping it earlier stops the work.
pub(crate) struct Running<'a> {
    shared: Arc<Shared>,
    sink: &'a dyn ProgressSink,
    finished: bool,
}

impl Future for Running<'_> {
    type Output = Outcome;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Outcome> {
        // The waker is made before the lock is taken and an old one dropped
        // after it is released: both run the executor's code.
        let waker = cx.waker().clone();
        let (progress, done, replaced) = {
            let mut slot = self.shared.slot();
            let progress = slot.progress.take();
            let done = slot.done.take();
            let replaced = match done {
                Some(_) => slot.waker.take(),
                None => slot.waker.replace(waker),
            };
            (progress, done, replaced)
        };
        drop(replaced);
        if let Some(progress) = progress {
            self.sink.report(progress);
        }
        match done {
            Some(outcome) => {
                self.finished = true;
                Poll::Ready(outcome)
            }
            None => Poll::Pending,
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.shared.abandoned.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::{Mutex, mpsc},
        task::Wake,
        thread::Thread,
        time::{Duration, Instant},
    };

    use allmedia_media::{Container, NoProgress};

    use super::*;

    struct Unpark(Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut future = pin!(future);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the run did not finish in time");
            thread::park_timeout(left);
        }
    }

    fn output() -> MediaOutput {
        MediaOutput::new("/dl/out.mp4", Container::Mp4, vec![])
    }

    #[test]
    fn the_result_of_the_work_is_the_result_of_the_run() {
        let running = start(|_| Ok(output()), &NoProgress, CancelToken::new()).expect("started");
        assert_eq!(block_on(running).expect("done"), output());

        let failing = start(
            |_| Err(MediaError::backend(NAME, "no")),
            &NoProgress,
            CancelToken::new(),
        )
        .expect("started");
        let error = block_on(failing).expect_err("failed");
        assert_eq!(error.to_string(), "cutlass failed: no");
    }

    #[test]
    fn progress_reaches_the_sink_on_the_polling_thread() {
        let polling = thread::current().id();
        let seen = Mutex::new(Vec::new());
        let sink = |progress: Progress| {
            assert_eq!(thread::current().id(), polling);
            seen.lock().expect("lock").push(progress);
        };
        let (go, wait) = mpsc::channel::<()>();
        let running = start(
            move |control| {
                control.report(Progress::Fraction(0.5));
                // Wait until that report has been taken, so the next one
                // does not replace it.
                wait.recv().ok();
                control.report(Progress::Fraction(0.75));
                Ok(output())
            },
            &sink,
            CancelToken::new(),
        )
        .expect("started");

        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut running = pin!(running);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if running.as_mut().poll(&mut cx).is_ready() {
                break;
            }
            if !seen.lock().expect("lock").is_empty() {
                go.send(()).ok();
            }
            assert!(Instant::now() < deadline, "the run did not finish in time");
            thread::park_timeout(Duration::from_millis(50));
        }
        assert_eq!(
            *seen.lock().expect("lock"),
            [Progress::Fraction(0.5), Progress::Fraction(0.75)]
        );
    }

    #[test]
    fn the_work_sees_a_cancel() {
        let cancel = CancelToken::new();
        let (started, has_started) = mpsc::channel();
        let running = start(
            move |control| {
                started.send(()).ok();
                while !control.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(MediaError::Cancelled)
            },
            &NoProgress,
            cancel.clone(),
        )
        .expect("started");
        has_started
            .recv_timeout(Duration::from_secs(20))
            .expect("the work started");
        cancel.cancel();
        assert!(block_on(running).expect_err("cancelled").is_cancelled());
    }

    #[test]
    fn dropping_the_run_stops_the_work() {
        let (stopped, has_stopped) = mpsc::channel();
        let running = start(
            move |control| {
                while !control.stopped() {
                    thread::sleep(Duration::from_millis(1));
                }
                stopped.send(()).ok();
                Err(MediaError::Cancelled)
            },
            &NoProgress,
            CancelToken::new(),
        )
        .expect("started");
        drop(running);
        has_stopped
            .recv_timeout(Duration::from_secs(20))
            .expect("the work stopped");
    }

    #[test]
    fn work_that_panics_ends_the_run_with_an_error() {
        let running = start(
            |_| panic!("the work fell over"),
            &NoProgress,
            CancelToken::new(),
        )
        .expect("started");
        let error = block_on(running).expect_err("failed");
        assert_eq!(
            error.to_string(),
            "cutlass failed: the work stopped without a result"
        );
    }
}
