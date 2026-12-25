//! One run: the work on a thread of its own, and the future that waits for
//! it.
//!
//! The work waits for a process, which blocks, and the crate has no async
//! runtime to hand that to. So it gets a thread. The thread leaves its
//! progress and its result where the future finds them, and wakes it. The
//! sink for progress is borrowed from the caller and cannot go to the
//! thread; it is called while the future is polled, and at no other time.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use allmedia_media::{CancelToken, Cancelled, MediaError, MediaOutput, Progress, ProgressSink};

use crate::{NAME, process::Stopper};

type Outcome = Result<MediaOutput, MediaError>;

/// The least time between two reports.
const BETWEEN_REPORTS: Duration = Duration::from_millis(100);

/// As far as progress goes before the output is in its place.
const ALMOST: f64 = 0.99;

/// What the work and the future share.
#[derive(Debug, Default)]
pub(crate) struct Control {
    slot: Mutex<Slot>,
    pub(crate) stopper: Arc<Stopper>,
}

#[derive(Debug, Default)]
struct Slot {
    /// The newest report the future has not passed on.
    news: Option<Progress>,
    last: f64,
    last_at: Option<Instant>,
    done: Option<Outcome>,
    waker: Option<Waker>,
}

impl Control {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the slot, and wakes the future when there is something for
    /// it. The waker runs the caller's code, so the lock is not held.
    fn update(&self, change: impl FnOnce(&mut Slot) -> bool) {
        let mut slot = self.slot();
        let waker = if change(&mut slot) {
            slot.waker.take()
        } else {
            None
        };
        drop(slot);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn fraction(&self, done: f64) {
        let done = done.min(ALMOST);
        #[allow(clippy::cast_possible_truncation)]
        self.report(done, Progress::fraction(done as f32));
    }

    pub(crate) fn bytes(&self, done: u64) {
        #[allow(clippy::cast_precision_loss)]
        self.report(done as f64, Progress::Bytes(done));
    }

    /// Passes a report on when it is ahead of the last one and not right on
    /// its heels. One run uses one unit only.
    fn report(&self, done: f64, progress: Progress) {
        self.update(|slot| {
            let soon = slot
                .last_at
                .is_some_and(|last| last.elapsed() < BETWEEN_REPORTS);
            if soon || done.is_nan() || done <= slot.last {
                return false;
            }
            slot.last = done;
            slot.last_at = Some(Instant::now());
            slot.news = Some(progress);
            true
        });
    }
}

/// Posts a result when the work ends, however it ends: after a panic the
/// future would wait for ever.
struct Post(Arc<Control>, Option<Outcome>);

impl Post {
    fn with(mut self, outcome: Outcome) {
        self.1 = Some(outcome);
    }
}

impl Drop for Post {
    fn drop(&mut self) {
        let outcome = self
            .1
            .take()
            .unwrap_or_else(|| Err(MediaError::backend(NAME, "the work broke off")));
        self.0.update(|slot| {
            slot.done = Some(outcome);
            true
        });
    }
}

/// Starts `work` on a thread of its own. The future resolves when the work
/// has ended and has cleaned up after itself. A cancel stops the work, and
/// so does dropping the future.
pub(crate) fn start<'a>(
    work: impl FnOnce(&Arc<Control>) -> Outcome + Send + 'static,
    sink: &'a dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<Running<'a>, MediaError> {
    let control = Arc::new(Control::default());
    let post = Post(Arc::clone(&control), None);
    thread::Builder::new()
        .name("allmedia-ffmpeg".into())
        .spawn(move || {
            let outcome = work(&post.0);
            post.with(outcome);
        })
        .map_err(|error| MediaError::backend(NAME, format!("can't start a thread: {error}")))?;
    Ok(Running {
        control,
        sink,
        cancelled: Some(Box::pin(cancel.cancelled())),
    })
}

pub(crate) struct Running<'a> {
    control: Arc<Control>,
    sink: &'a dyn ProgressSink,
    /// `None` once it has come.
    cancelled: Option<Pin<Box<Cancelled>>>,
}

impl Future for Running<'_> {
    type Output = Outcome;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Outcome> {
        if let Some(cancelled) = &mut self.cancelled
            && cancelled.as_mut().poll(cx).is_ready()
        {
            self.cancelled = None;
            // The result still comes from the work: by then the process and
            // the temporary file are gone.
            self.control.stopper.stop();
        }
        let waker = cx.waker().clone();
        let mut slot = self.control.slot();
        let (news, done) = (slot.news.take(), slot.done.take());
        let old = match done {
            Some(_) => None,
            None => slot.waker.replace(waker),
        };
        drop(slot);
        drop(old);
        if let Some(news) = news {
            self.sink.report(news);
        }
        done.map_or(Poll::Pending, Poll::Ready)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // Does nothing when the work is over.
        self.control.stopper.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::{pin::pin, sync::mpsc, task::Wake, thread::Thread};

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
            assert!(!left.is_zero(), "the future was not woken");
            thread::park_timeout(left);
        }
    }

    fn output() -> MediaOutput {
        MediaOutput::new("/out", Container::Mp4, vec![])
    }

    /// Work that goes on until it is stopped, and says when it was.
    fn endless(stopped: mpsc::Sender<()>) -> impl FnOnce(&Arc<Control>) -> Outcome {
        move |control| {
            while !control.stopper.is_stopped() {
                thread::sleep(Duration::from_millis(1));
            }
            let _ = stopped.send(());
            Err(MediaError::Cancelled)
        }
    }

    const PATIENCE: Duration = Duration::from_secs(20);

    #[test]
    fn the_result_arrives() {
        let running = start(|_| Ok(output()), &NoProgress, &CancelToken::new());
        assert_eq!(block_on(running.expect("started")).expect("ok"), output());
    }

    #[test]
    fn progress_goes_forward_and_not_too_often() {
        let seen = Mutex::new(Vec::new());
        let sink = |progress| seen.lock().expect("lock").push(progress);
        let work = |control: &Arc<Control>| {
            for n in 0..300_u32 {
                control.fraction(f64::from(n) / 250.0);
                control.fraction(f64::NAN);
                control.fraction(0.0);
                thread::sleep(Duration::from_millis(1));
            }
            Ok(output())
        };
        block_on(start(work, &sink, &CancelToken::new()).expect("started")).expect("ok");
        let seen = seen.into_inner().expect("lock");
        let fractions: Vec<f32> = seen
            .iter()
            .map(|progress| match progress {
                Progress::Fraction(done) => *done,
                Progress::Bytes(_) => panic!("another unit"),
            })
            .collect();
        assert!((1..=30).contains(&fractions.len()), "{fractions:?}");
        assert!(fractions.is_sorted(), "{fractions:?}");
        assert!(fractions.iter().all(|done| *done < 1.0), "{fractions:?}");
    }

    #[test]
    fn a_cancel_stops_the_work() {
        let (tell, stopped) = mpsc::channel();
        let cancel = CancelToken::new();
        let running = start(endless(tell), &NoProgress, &cancel).expect("started");
        let canceller = cancel.clone();
        let other = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            canceller.cancel();
        });
        assert!(block_on(running).expect_err("cancelled").is_cancelled());
        stopped.recv_timeout(PATIENCE).expect("the work ended");
        other.join().expect("joined");
    }

    #[test]
    fn dropping_the_future_stops_the_work() {
        let (tell, stopped) = mpsc::channel();
        let running = start(endless(tell), &NoProgress, &CancelToken::new()).expect("started");
        drop(running);
        stopped.recv_timeout(PATIENCE).expect("the work ended");
    }

    #[test]
    fn a_result_wins_over_a_late_cancel() {
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let work = move |control: &Arc<Control>| {
            assert!(control.stopper.commit());
            token.cancel();
            thread::sleep(Duration::from_millis(20));
            assert!(!control.stopper.is_stopped());
            Ok(output())
        };
        let running = start(work, &NoProgress, &cancel).expect("started");
        assert!(block_on(running).is_ok());
    }

    #[test]
    fn work_that_panics_is_an_error() {
        let running = start(
            |_| std::panic::resume_unwind(Box::new("broken")),
            &NoProgress,
            &CancelToken::new(),
        );
        let error = block_on(running.expect("started")).expect_err("no result");
        assert_eq!(error.to_string(), "ffmpeg failed: the work broke off");
    }
}
