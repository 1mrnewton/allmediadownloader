//! A clock that goes on when the test says so.

use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_core::Clock;
use tokio::sync::{oneshot, watch};

/// Seconds that the clock on the wall is ahead of UTC at a time.
type Zone = fn(i64) -> i32;

#[derive(Debug, Clone)]
pub(crate) struct Fed(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    at: Mutex<At>,
    zone: Zone,
    /// How often somebody has gone to sleep by it.
    sleeps: watch::Sender<u64>,
}

#[derive(Debug)]
struct At {
    /// What the clock shows, in Unix seconds.
    shows: i64,
    /// The seconds that have really passed.
    passed: i64,
    /// When to wake whoever went to sleep last, in seconds that have passed.
    alarm: Option<(i64, oneshot::Sender<()>)>,
}

impl Fed {
    pub(crate) fn new(shows: i64, zone: Zone) -> Self {
        Self(Arc::new(Inner {
            at: Mutex::new(At {
                shows,
                passed: 0,
                alarm: None,
            }),
            zone,
            sleeps: watch::Sender::new(0),
        }))
    }

    pub(crate) fn shows(&self) -> i64 {
        self.0.at.lock().unwrap().shows
    }

    /// Somebody sets the clock; no time passes.
    pub(crate) fn set(&self, shows: i64) {
        self.0.at.lock().unwrap().shows = shows;
    }

    /// Lets this many seconds pass, and has everybody woken in time. When it
    /// returns the core has looked at the clock for the last time that it
    /// wanted to; the next answer it gives comes after what it did then.
    pub(crate) async fn pass(&self, seconds: i64) {
        let end = self.0.at.lock().unwrap().passed + seconds;
        loop {
            let mut sleeps = self.0.sleeps.subscribe();
            sleeps.borrow_and_update();
            {
                let mut at = self.0.at.lock().unwrap();
                let due = at
                    .alarm
                    .take_if(|(due, wake)| *due <= end && !wake.is_closed());
                let to = due.as_ref().map_or(end, |(due, _)| *due);
                at.shows += to - at.passed;
                at.passed = to;
                let Some((_, wake)) = due else {
                    return;
                };
                // Nobody may be listening any more by now.
                if wake.send(()).is_err() {
                    continue;
                }
            }
            let slept = tokio::time::timeout(super::LONGEST_WAIT, sleeps.changed()).await;
            slept
                .expect("the core doesn't ask for the time again")
                .unwrap();
        }
    }

    /// Goes on until the clock shows this.
    pub(crate) async fn pass_to(&self, shows: i64) {
        self.pass(shows - self.shows()).await;
    }
}

impl Clock for Fed {
    fn now(&self) -> i64 {
        self.shows()
    }

    fn offset(&self, at: i64) -> i32 {
        (self.0.zone)(at)
    }

    fn sleep(&self, time: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (wake, woken) = oneshot::channel();
        let mut at = self.0.at.lock().unwrap();
        at.alarm = Some((at.passed + i64::try_from(time.as_secs()).unwrap(), wake));
        drop(at);
        self.0.sleeps.send_modify(|n| *n += 1);
        Box::pin(async {
            let _ = woken.await;
        })
    }
}
