//! The clock that the schedule goes by. Tests bring one that they can set.

use std::{
    fmt::Debug,
    pin::Pin,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_store::local_offset;

/// What the schedule asks for the time ([`crate::CoreConfig::clock`]).
pub trait Clock: Debug + Send + Sync {
    /// The time now, in Unix seconds.
    fn now(&self) -> i64;

    /// How many seconds local clocks are ahead of UTC at `at`, given in Unix
    /// seconds: summer time counts when it is, or will be, in force.
    fn offset(&self, at: i64) -> i32;

    /// Ends when this much time has passed. It may end later, as when the
    /// computer slept meanwhile.
    fn sleep(&self, time: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// The computer's clock, with its time zone.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        // Before 1970, a clock is wrong by so much that no schedule helps.
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
    }

    fn offset(&self, at: i64) -> i32 {
        // Without an answer the schedule goes by UTC.
        local_offset(at).unwrap_or(0)
    }

    fn sleep(&self, time: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep(time))
    }
}
