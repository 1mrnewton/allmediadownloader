//! Leaving the app without losing a download.
//!
//! There are three ways out: the Quit action, the window's close button, and
//! a quit that comes from the system (the Dock, logging out). All of them
//! save through one [`LastSave`], and only the first one does the work.

use std::{
    pin::pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use allmedia_core::CoreHandle;
use tracing::{error, info};

/// The longest a way out waits for the core. The core gives its downloads 5
/// seconds to stop, then saves what it has.
pub(crate) const QUIT_WAIT: Duration = Duration::from_secs(7);

/// The save that comes before the app ends.
#[derive(Debug)]
pub(crate) struct LastSave {
    core: CoreHandle,
    wait: Duration,
    /// Whether the core managed. Set once it has, or was given up on.
    saved: OnceLock<bool>,
}

impl LastSave {
    /// `wait` is [`QUIT_WAIT`] everywhere but in tests.
    pub(crate) fn new(core: CoreHandle, wait: Duration) -> Self {
        Self {
            core,
            wait,
            saved: OnceLock::new(),
        }
    }

    /// Has the core pause every download, save and stop, and waits for that,
    /// blocking the thread. Says whether the core managed in time.
    ///
    /// Our own quit is followed by the system's hook, so this is called twice
    /// on most ways out. A call that comes while another one waits gets the
    /// answer with it; a later one gets it at once, also when the core was
    /// given up on: nobody waits twice.
    pub(crate) fn run(&self) -> bool {
        *self.saved.get_or_init(|| {
            info!("quitting");
            match wait_for(self.core.shutdown(), self.wait) {
                Some(Ok(())) => {
                    info!("every download is saved");
                    true
                }
                // It stops only when asked, and that was just now.
                Some(Err(_)) => {
                    error!("quit without a last save: the core had stopped by itself");
                    false
                }
                None => {
                    error!(waited = ?self.wait, "quit before every download was saved");
                    false
                }
            }
        })
    }
}

/// Polls a future on this thread until it is done, or gives up on it after
/// `wait`. Good for futures that need no runtime under them, like the answers
/// of the core, which runs on threads of its own.
fn wait_for<T>(future: impl Future<Output = T>, wait: Duration) -> Option<T> {
    struct Unpark(Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let until = Instant::now() + wait;
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return Some(value);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        // May return early for no reason; then the loop goes round again.
        thread::park_timeout(left);
    }
}
