//! Telling a running operation to stop.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

/// A switch that tells a running operation to stop.
///
/// Clones share one switch: keep one, hand the other to
/// [`MediaRouter::run`](crate::MediaRouter::run), and call
/// [`cancel`](Self::cancel) from any thread. Once cancelled, a token stays
/// cancelled.
///
/// A backend checks [`is_cancelled`](Self::is_cancelled) between steps of
/// its own work, or waits on [`cancelled`](Self::cancelled) next to
/// something it is waiting for anyway, such as a process it started.
///
/// Written here with the standard library only, so the crate needs no async
/// runtime and the token works under any of them.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    cancelled: AtomicBool,
    waiters: Mutex<Waiters>,
}

/// The futures waiting for the cancel, each under the id it was given on
/// its first poll.
#[derive(Debug, Default)]
struct Waiters {
    next_id: u64,
    wakers: Vec<(u64, Waker)>,
}

impl Shared {
    /// A panic while the list was held cannot leave it half-changed (every
    /// change is one push, one assignment or one removal), so a poisoned
    /// lock is still good.
    fn waiters(&self) -> MutexGuard<'_, Waiters> {
        self.waiters.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks for the stop and wakes everything waiting on
    /// [`cancelled`](Self::cancelled). Calling it again does nothing.
    pub fn cancel(&self) {
        // The flag is set while the list is held. A waiter checks the flag
        // while holding the list too, so it either sees the flag or is in
        // the list taken here: it cannot miss the wake.
        let wakers = {
            let mut waiters = self.shared.waiters();
            self.shared.cancelled.store(true, Ordering::SeqCst);
            std::mem::take(&mut waiters.wakers)
        };
        for (_, waker) in wakers {
            waker.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves when the token is cancelled; at once if it already is.
    ///
    /// The future owns its share of the token, so it can outlive the
    /// `CancelToken` it came from.
    pub fn cancelled(&self) -> Cancelled {
        Cancelled {
            shared: Arc::clone(&self.shared),
            id: None,
        }
    }
}

/// The future [`CancelToken::cancelled`] returns.
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Cancelled {
    shared: Arc<Shared>,
    /// Where this future's waker sits in the list, once it has been polled.
    id: Option<u64>,
}

impl Future for Cancelled {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        if this.shared.cancelled.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        // No waker is cloned or dropped while the list is held. Both run the
        // executor's code, and dropping one may drop another wait on this
        // token, which locks the list. So the new waker is made before the
        // lock is taken, and the one it replaces goes after it is released.
        let waker = cx.waker().clone();
        let replaced = {
            let mut waiters = this.shared.waiters();
            // Asked again with the list held, so that a cancel cannot fall
            // between the answer and the place in the list; see `cancel`.
            // Leaving here releases the list first, then the unused waker.
            if this.shared.cancelled.load(Ordering::SeqCst) {
                return Poll::Ready(());
            }
            let known = this.id.and_then(|id| {
                waiters
                    .wakers
                    .iter_mut()
                    .find(|(waiting, _)| *waiting == id)
            });
            match known {
                Some((_, old)) => Some(std::mem::replace(old, waker)),
                None => {
                    let id = waiters.next_id;
                    waiters.next_id += 1;
                    waiters.wakers.push((id, waker));
                    this.id = Some(id);
                    None
                }
            }
        };
        drop(replaced);
        Poll::Pending
    }
}

impl Drop for Cancelled {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        // The waker is taken out of the list here and dropped only once the
        // list is free again. Dropping a waker runs the executor's code, and
        // that may drop another wait on this token, which locks the list.
        let waker = {
            let mut waiters = self.shared.waiters();
            let at = waiters
                .wakers
                .iter()
                .position(|(waiting, _)| *waiting == id);
            at.map(|at| waiters.wakers.remove(at))
        };
        drop(waker);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        pin::pin,
        sync::{atomic::AtomicUsize, mpsc},
        task::Wake,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    /// A waker that counts how often it is woken.
    #[derive(Default)]
    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Count {
        fn woken(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn waiting(token: &CancelToken) -> usize {
        token.shared.waiters().wakers.len()
    }

    /// A waker that owns a wait on a token, as the waker of a task does
    /// when the task is waiting for the cancel: when the last copy of the
    /// waker goes, the wait is dropped with it.
    struct OwnsAWait {
        _wait: Pin<Box<Cancelled>>,
    }

    // It is here for what happens when it is dropped, which the standard
    // library's waker that does nothing cannot show.
    #[allow(clippy::manual_noop_waker)]
    impl Wake for OwnsAWait {
        fn wake(self: Arc<Self>) {}
    }

    impl OwnsAWait {
        /// The waker, owning a wait on `token` that is already in the list.
        fn on(token: &CancelToken) -> Waker {
            let mut wait = Box::pin(token.cancelled());
            let idle = Waker::from(Arc::new(Count::default()));
            assert!(
                wait.as_mut()
                    .poll(&mut Context::from_waker(&idle))
                    .is_pending()
            );
            Waker::from(Arc::new(Self { _wait: wait }))
        }
    }

    /// Runs `work` on a thread of its own and fails if it does not finish:
    /// a lock taken twice by one thread hangs or aborts, it does not return.
    fn finishes(work: impl FnOnce() + Send + 'static) {
        let (done, wait) = mpsc::channel();
        thread::spawn(move || {
            work();
            let _ = done.send(());
        });
        wait.recv_timeout(Duration::from_secs(5))
            .expect("did not finish: a waker was dropped while the list was held");
    }

    #[test]
    fn a_new_token_is_not_cancelled() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
        // Again changes nothing.
        token.cancel();
        assert!(token.is_cancelled());
    }

    #[test]
    fn clones_share_one_switch() {
        let ours = CancelToken::new();
        let theirs = ours.clone();
        assert!(!theirs.is_cancelled());
        ours.cancel();
        assert!(theirs.is_cancelled());
        assert!(theirs.clone().is_cancelled());
    }

    #[test]
    fn waiting_ends_when_the_token_is_cancelled() {
        let token = CancelToken::new();
        let count = Arc::new(Count::default());
        let waker = Waker::from(Arc::clone(&count));
        let mut cx = Context::from_waker(&waker);

        let mut cancelled = pin!(token.cancelled());
        assert_eq!(cancelled.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(count.woken(), 0);

        token.clone().cancel();
        assert_eq!(count.woken(), 1);
        assert_eq!(cancelled.as_mut().poll(&mut cx), Poll::Ready(()));
        // And it stays over.
        assert_eq!(cancelled.as_mut().poll(&mut cx), Poll::Ready(()));
    }

    #[test]
    fn waiting_on_a_cancelled_token_ends_at_once() {
        let token = CancelToken::new();
        token.cancel();
        let waker = Waker::from(Arc::new(Count::default()));
        let mut cx = Context::from_waker(&waker);
        assert_eq!(pin!(token.cancelled()).poll(&mut cx), Poll::Ready(()));
        assert_eq!(waiting(&token), 0);
    }

    #[test]
    fn every_waiter_is_woken_once() {
        let token = CancelToken::new();
        let counts: Vec<Arc<Count>> = (0..5).map(|_| Arc::default()).collect();
        let mut futures: Vec<Pin<Box<Cancelled>>> =
            counts.iter().map(|_| Box::pin(token.cancelled())).collect();
        for (future, count) in futures.iter_mut().zip(&counts) {
            let waker = Waker::from(Arc::clone(count));
            assert!(
                future
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
        }
        assert_eq!(waiting(&token), 5);

        token.cancel();
        assert!(counts.iter().all(|count| count.woken() == 1));
        assert_eq!(waiting(&token), 0);
    }

    #[test]
    fn polling_again_keeps_one_place_and_the_newest_waker() {
        let token = CancelToken::new();
        let first = Arc::new(Count::default());
        let second = Arc::new(Count::default());
        let mut cancelled = pin!(token.cancelled());

        for _ in 0..3 {
            let waker = Waker::from(Arc::clone(&first));
            assert!(
                cancelled
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
        }
        let waker = Waker::from(Arc::clone(&second));
        assert!(
            cancelled
                .as_mut()
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
        );
        assert_eq!(waiting(&token), 1);

        token.cancel();
        assert_eq!((first.woken(), second.woken()), (0, 1));
    }

    #[test]
    fn a_dropped_waiter_leaves_the_list() {
        let token = CancelToken::new();
        let count = Arc::new(Count::default());
        let waker = Waker::from(Arc::clone(&count));
        {
            let mut cancelled = pin!(token.cancelled());
            assert!(
                cancelled
                    .as_mut()
                    .poll(&mut Context::from_waker(&waker))
                    .is_pending()
            );
            assert_eq!(waiting(&token), 1);
        }
        assert_eq!(waiting(&token), 0);
        token.cancel();
        assert_eq!(count.woken(), 0);
    }

    #[test]
    fn the_wait_outlives_the_token_it_came_from() {
        let token = CancelToken::new();
        let other = token.clone();
        let mut cancelled = Box::pin(token.cancelled());
        drop(token);
        let waker = Waker::from(Arc::new(Count::default()));
        let mut cx = Context::from_waker(&waker);
        assert!(cancelled.as_mut().poll(&mut cx).is_pending());
        other.cancel();
        assert!(cancelled.as_mut().poll(&mut cx).is_ready());
    }

    #[test]
    fn a_cancel_from_another_thread_wakes_a_sleeping_waiter() {
        /// Wakes by unparking the thread that waits.
        struct Unpark(thread::Thread);

        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }

        let token = CancelToken::new();
        let remote = token.clone();
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            remote.cancel();
        });

        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut cancelled = pin!(token.cancelled());
        let deadline = Instant::now() + Duration::from_secs(10);
        while cancelled.as_mut().poll(&mut cx).is_pending() {
            assert!(Instant::now() < deadline, "the cancel never arrived");
            thread::park_timeout(Duration::from_secs(10));
        }
        assert!(token.is_cancelled());
        canceller.join().expect("canceller");
    }

    #[test]
    fn dropping_a_wait_drops_its_waker_outside_the_list() {
        finishes(|| {
            let token = CancelToken::new();
            let mut outer = Box::pin(token.cancelled());
            {
                // The list ends up with the only copy of this waker.
                let waker = OwnsAWait::on(&token);
                assert!(
                    outer
                        .as_mut()
                        .poll(&mut Context::from_waker(&waker))
                        .is_pending()
                );
            }
            assert_eq!(waiting(&token), 2);
            // Removing the outer wait drops that waker, and with it the
            // wait it owns, which removes itself from the same list.
            drop(outer);
            assert_eq!(waiting(&token), 0);
        });
    }

    #[test]
    fn a_replaced_waker_is_dropped_outside_the_list() {
        finishes(|| {
            let token = CancelToken::new();
            let mut outer = Box::pin(token.cancelled());
            {
                // The list ends up with the only copy of this waker.
                let waker = OwnsAWait::on(&token);
                assert!(
                    outer
                        .as_mut()
                        .poll(&mut Context::from_waker(&waker))
                        .is_pending()
                );
            }
            assert_eq!(waiting(&token), 2);
            // A poll with another waker replaces that one, which drops it
            // and the wait it owns.
            let count = Arc::new(Count::default());
            let other = Waker::from(Arc::clone(&count));
            assert!(
                outer
                    .as_mut()
                    .poll(&mut Context::from_waker(&other))
                    .is_pending()
            );
            assert_eq!(waiting(&token), 1);
            token.cancel();
            assert_eq!(count.woken(), 1);
        });
    }
}
