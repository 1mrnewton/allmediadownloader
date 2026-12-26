//! What the schedule says at a moment, and when to ask it again.

use std::time::Duration;

use allmedia_settings::{Moment, Slot, next_change, slot_at};

use super::Clock;

/// How long the schedule is believed at the most, in seconds. The computer can
/// sleep, and its clock can be set, without anybody saying so.
const LOOK_AGAIN: i64 = 2 * 60;

/// Whether downloads may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    /// At any time: there is no schedule, or it is off.
    Always,
    /// It is one of the times, with a limit of its own in bytes per second.
    Open { limit: Option<u64> },
    /// It is none of them.
    Closed {
        /// When the next one begins, in Unix seconds. `None`: there is none.
        opens_at: Option<i64>,
    },
}

/// What counts now, and how long until this is to be asked again.
pub(super) fn read(slots: &[Slot], clock: &dyn Clock) -> (Now, Duration) {
    let now = clock.now();
    let moment = Moment::at(now, clock.offset(now));
    let what = match slot_at(slots, moment) {
        Some(slot) => Now::Open {
            limit: slot.limit.map(|kbs| u64::from(kbs) * 1024),
        },
        None => Now::Closed {
            opens_at: next_start(slots, clock, now),
        },
    };
    // At full minutes, because that is when clocks are put forward or back:
    // so a change to summer time is seen in the second in which it comes.
    let again = LOOK_AGAIN - now.rem_euclid(LOOK_AGAIN);
    let change = next(slots, clock, now);
    let wait = change.map_or(again, |at| again.min(at - now)).max(1);
    (what, Duration::from_secs(wait.unsigned_abs()))
}

/// When another row counts than at `at`, or none, or when local clocks are put
/// forward or back before that: what comes next is then to be found out from
/// there. `None`: what counts at `at` always does.
fn next(slots: &[Slot], clock: &dyn Clock, at: i64) -> Option<i64> {
    let offset = clock.offset(at);
    let wait = next_change(slots, Moment::at(at, offset))?;
    let change = at.saturating_add(i64::try_from(wait.as_secs()).unwrap_or(i64::MAX));
    if clock.offset(change) == offset {
        return Some(change);
    }
    // They are set somewhere in here.
    let (mut before, mut after) = (at, change);
    while after - before > 1 {
        let middle = before + (after - before) / 2;
        match clock.offset(middle) == offset {
            true => before = middle,
            false => after = middle,
        }
    }
    Some(after)
}

/// When the next row begins, where none counts at `now`.
fn next_start(slots: &[Slot], clock: &dyn Clock, now: i64) -> Option<i64> {
    let is_open = |at: &i64| slot_at(slots, Moment::at(*at, clock.offset(*at))).is_some();
    // From a time without a row, only the setting of clocks leads to another
    // one. That is twice a year; the end is for a clock that makes no sense.
    std::iter::successors(Some(now), |at| next(slots, clock, *at))
        .take(10)
        .find(is_open)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        pin::Pin,
        sync::atomic::{AtomicI64, Ordering},
    };

    use allmedia_settings::{Days, Time};

    use super::*;

    const HOUR: i64 = 60 * 60;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;

    /// Clocks were put forward in Berlin on Sunday, 28 March 2027, 01:00 UTC
    /// and back on 31 October 2027, 01:00 UTC.
    const FORWARD: i64 = 1_806_195_600;
    const BACK: i64 = 1_824_944_400;

    /// Shows Berlin's time of 2027.
    #[derive(Debug)]
    struct Berlin(AtomicI64);

    impl Clock for Berlin {
        fn now(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
        fn offset(&self, at: i64) -> i32 {
            if (FORWARD..BACK).contains(&at) {
                7200
            } else {
                3600
            }
        }
        fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            Box::pin(std::future::pending())
        }
    }

    fn slot(days: Days, start: &str, stop: &str, limit: Option<u32>) -> Slot {
        Slot {
            days,
            start: Time::parse(start).unwrap(),
            stop: Time::parse(stop).unwrap(),
            limit,
        }
    }

    /// Follows the schedule for a week from `start`, looking only when it
    /// said so, and compares what counts with what the clock on the wall says
    /// at every single minute.
    fn follow(slots: &[Slot], start: i64) {
        let clock = Berlin(AtomicI64::new(start));
        let mut counts = Now::Always;
        let mut look = start;
        for minute in 0..WEEK / 60 {
            let now = start + minute * 60;
            while look <= now {
                clock.0.store(look, Ordering::SeqCst);
                let (what, wait) = read(slots, &clock);
                counts = what;
                look += i64::try_from(wait.as_secs()).unwrap();
            }
            let moment = Moment::at(now, clock.offset(now));
            let limit = slot_at(slots, moment).map(|slot| slot.limit);
            let is_right = match counts {
                Now::Always => false,
                Now::Open { limit: is } => limit == Some(is.map(|b| (b / 1024) as u32)),
                Now::Closed { .. } => limit.is_none(),
            };
            assert!(is_right, "minute {minute}: {counts:?} and not {limit:?}");
        }
    }

    #[test]
    fn whoever_looks_when_told_is_right_at_every_minute() {
        let night = slot(Days::WEEKDAYS, "22:00", "07:00", None);
        let schedules = [
            vec![night],
            // Two that touch, and one within the hour that is lost or twice.
            vec![
                slot(Days::EVERY, "01:15", "02:30", Some(5)),
                slot(Days::EVERY, "02:30", "03:10", Some(9)),
                slot(Days::WEEKENDS, "12:00", "12:01", None),
            ],
            vec![slot(Days::EVERY, "02:20", "02:40", None)],
            vec![slot(Days::EVERY, "00:00", "00:00", None)],
            vec![],
        ];
        for slots in &schedules {
            // Nobody starts an app at a full minute.
            for start in [FORWARD, BACK].map(|change| change - 5 * DAY) {
                follow(slots, start);
                follow(slots, start + 7 * HOUR + 17);
            }
        }
    }

    #[test]
    fn the_next_start_is_told_by_the_clock_of_that_day() {
        let slots = [slot(Days::EVERY, "06:00", "07:00", None)];
        let opens = |now: i64| {
            let clock = Berlin(AtomicI64::new(now));
            match read(&slots, &clock).0 {
                Now::Closed { opens_at } => opens_at.unwrap(),
                other => panic!("{other:?}"),
            }
        };
        // The evening before, 06:00 is an hour nearer than it looks, or an
        // hour farther.
        assert_eq!(opens(FORWARD - 4 * HOUR), FORWARD + 3 * HOUR);
        assert_eq!(opens(BACK - 4 * HOUR), BACK + 4 * HOUR);
        // Asked again meanwhile, it is the same.
        assert_eq!(opens(BACK - 1234), BACK + 4 * HOUR);
        assert_eq!(opens(BACK + 1234), BACK + 4 * HOUR);
        assert_eq!(
            opens(BACK + 3 * WEEK + 6 * HOUR),
            BACK + 3 * WEEK + DAY + 4 * HOUR
        );
    }

    #[test]
    fn a_start_in_the_hour_that_is_lost_or_comes_twice_is_told_as_it_comes() {
        let row = |start, stop| slot(Days::EVERY, start, stop, None);
        for (name, slots, now, opens) in [
            // At 02:00 it is 03:00, which is within this row.
            (
                "it begins in the lost hour",
                vec![row("02:30", "05:00")],
                FORWARD - 3 * HOUR,
                FORWARD,
            ),
            // The day after it is there, an hour earlier by UTC.
            (
                "all of it is lost",
                vec![row("02:20", "02:40")],
                FORWARD - HOUR,
                FORWARD + 23 * HOUR + 20 * 60,
            ),
            (
                "another one comes first",
                vec![row("02:20", "02:40"), row("03:10", "04:00")],
                FORWARD - HOUR,
                FORWARD + 10 * 60,
            ),
            // At 03:00 it is 02:00 again, which is within this row.
            (
                "it comes twice",
                vec![row("01:30", "02:10")],
                BACK - 40 * 60,
                BACK,
            ),
            (
                "it begins twice",
                vec![row("02:20", "02:40")],
                BACK - 10 * 60,
                BACK + 20 * 60,
            ),
        ] {
            let clock = Berlin(AtomicI64::new(now));
            let (what, _) = read(&slots, &clock);
            let opens_at = Some(opens);
            assert_eq!(what, Now::Closed { opens_at }, "{name}");
        }
    }
}
