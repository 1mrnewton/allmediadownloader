//! When the next look for an update is due. It is told the time and never asks
//! for it, so it can be tested.
//!
//! By the clock on the wall: that goes on while the computer sleeps, and timers
//! don't.

use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The pause after the first look that fails. It doubles with each one after
/// that, up to a day: an app that was started without a network finds its
/// update soon after there is one.
const FIRST_PAUSE: Duration = Duration::from_secs(5 * 60);

/// No pause is longer, whatever a server says.
const LONGEST_PAUSE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Default)]
pub(super) struct Pace {
    last: Option<Last>,
    /// How many looks have failed, one after the other.
    failed: u32,
}

#[derive(Clone, Copy, Debug)]
struct Last {
    at: SystemTime,
    /// How long after that is the next one.
    pause: Duration,
    /// How long the server wants to be left alone.
    asked: Duration,
}

impl Pace {
    /// Whether to look by itself now.
    pub(super) fn is_due(&self, now: SystemTime) -> bool {
        self.last.is_none_or(|last| last.is_over(last.pause, now))
    }

    /// Whether the server has asked not to be asked again yet, by nobody.
    pub(super) fn is_left_alone(&self, now: SystemTime) -> bool {
        self.last.is_some_and(|last| !last.is_over(last.asked, now))
    }

    pub(super) fn has_looked(&mut self, now: SystemTime) {
        self.failed = 0;
        self.last = Some(Last {
            at: now,
            pause: DAY,
            asked: Duration::ZERO,
        });
    }

    /// `asked` is the wait that the server wants, if it has said one.
    pub(super) fn has_failed(&mut self, now: SystemTime, asked: Option<Duration>) {
        let pause = FIRST_PAUSE.saturating_mul(2_u32.saturating_pow(self.failed));
        self.failed = self.failed.saturating_add(1);
        let asked = asked.unwrap_or_default().min(LONGEST_PAUSE);
        self.last = Some(Last {
            at: now,
            pause: pause.min(DAY).max(asked),
            asked,
        });
    }
}

impl Last {
    /// Somebody may have set the clock back: then nothing is known of how long
    /// it was.
    fn is_over(&self, pause: Duration, now: SystemTime) -> bool {
        now.duration_since(self.at)
            .map_or(true, |so_far| so_far >= pause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn noon() -> SystemTime {
        SystemTime::UNIX_EPOCH + 20_000 * DAY
    }

    #[test]
    fn it_looks_at_once_and_then_once_a_day() {
        let mut pace = Pace::default();
        assert!(pace.is_due(noon()));
        pace.has_looked(noon());
        assert!(!pace.is_due(noon()));
        assert!(!pace.is_due(noon() + DAY - MINUTE));
        assert!(pace.is_due(noon() + DAY));
        // By hand, in between.
        assert!(!pace.is_left_alone(noon()));
        // The clock was wrong, and is set right.
        assert!(pace.is_due(noon() - MINUTE));
    }

    #[test]
    fn after_a_failure_it_looks_sooner_but_ever_later() {
        let mut pace = Pace::default();
        let mut now = noon();
        for minutes in [5, 10, 20, 40, 80, 160, 320, 640, 1280, 1440, 1440] {
            pace.has_failed(now, None);
            assert!(!pace.is_due(now + minutes * MINUTE - MINUTE));
            now += minutes * MINUTE;
            assert!(pace.is_due(now), "{minutes}");
        }
        pace.has_looked(now);
        pace.has_failed(now, None);
        assert!(pace.is_due(now + 5 * MINUTE));
    }

    #[test]
    fn a_server_that_asks_for_a_wait_gets_it() {
        let mut pace = Pace::default();
        pace.has_failed(noon(), Some(2 * DAY));
        let just_before = noon() + 2 * DAY - MINUTE;
        assert!(!pace.is_due(just_before) && pace.is_left_alone(just_before));
        let after = noon() + 2 * DAY;
        assert!(pace.is_due(after) && !pace.is_left_alone(after));
        // A short wait does not make the pause shorter.
        pace.has_failed(after, Some(MINUTE));
        assert!(!pace.is_left_alone(after + MINUTE) && !pace.is_due(after + MINUTE));
        // Nor is a wait without an end one.
        pace.has_failed(after, Some(Duration::MAX));
        assert!(pace.is_due(after + 7 * DAY) && !pace.is_left_alone(after + 7 * DAY));
    }
}
