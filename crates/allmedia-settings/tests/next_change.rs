//! `next_change` against what `slot_at` says minute by minute, and a caller
//! that sleeps by it, also when clocks are set to and from summer time.

#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use allmedia_settings::{Days, Moment, Slot, Time, next_change, slot_at};
use common::{Random, schedule};

const DAY: usize = 24 * 60;
const WEEK: usize = 7 * DAY;

/// What counts: whether downloads run, and how fast they may.
type Counts = Option<Option<u32>>;

fn counts(slots: &[Slot], now: Moment) -> Counts {
    slot_at(slots, now).map(|slot| slot.limit)
}

fn moment(minute: usize) -> Moment {
    let (day, minute) = (minute / DAY, (minute % DAY) as u16);
    Moment::new(day, Time::new(minute / 60, minute % 60).unwrap())
}

/// Asks `next_change` at these minutes and looks through a week of `slot_at`
/// for the same answer.
fn compare(slots: &[Slot], at: impl IntoIterator<Item = usize>) {
    let week: Vec<Counts> = (0..WEEK).map(|m| counts(slots, moment(m))).collect();
    for now in at {
        let change = (1..=WEEK).find(|ahead| week[(now + ahead) % WEEK] != week[now]);
        let change = change.map(|ahead| Duration::from_secs(ahead as u64 * 60));
        let found = next_change(slots, moment(now));
        assert_eq!(found, change, "at minute {now} of {slots:?}");
    }
}

#[test]
fn it_agrees_with_a_search_through_the_week() {
    let mut random = Random(0x5eed_0101);
    let (mut empty, mut past_midnight, mut past_sunday, mut constant) = (0, 0, 0, 0);
    for _ in 0..1500 {
        let slots = schedule(&mut random, 5);
        // Where something begins or ends, a minute before that, and anywhere.
        let mut at: Vec<_> = (0..12).map(|_| random.below(WEEK)).collect();
        for slot in &slots {
            for time in [slot.start, slot.stop] {
                let edge = random.below(7) * DAY + usize::from(time.minutes());
                at.extend([edge, (edge + WEEK - 1) % WEEK]);
            }
        }
        compare(&slots, at);

        let is_long = |slot: &&Slot| slot.stop <= slot.start && slot.stop != Time::MIDNIGHT;
        empty += usize::from(slots.is_empty());
        past_midnight += slots.iter().filter(is_long).count();
        past_sunday += slots
            .iter()
            .filter(is_long)
            .filter(|s| s.days.has(6))
            .count();
        constant += usize::from(next_change(&slots, moment(0)).is_none());
    }
    // Some of each, or the test tests less than it says.
    let some = [empty, past_midnight, past_sunday, constant - empty];
    assert!(some.iter().all(|some| *some > 20), "{some:?}");
}

#[test]
fn it_agrees_at_every_minute_of_the_week() {
    let mut random = Random(0x5eed_0102);
    compare(&[], 0..WEEK);
    for _ in 0..5 {
        compare(&schedule(&mut random, 4), 0..WEEK);
    }
}

// ---- a caller that sleeps -----------------------------------------------------

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;

/// The moments in 2027 at which clocks in much of Europe are set, both on a
/// Sunday at 01:00 UTC. In Berlin 02:00 becomes 03:00, and 03:00 becomes
/// 02:00.
const TO_SUMMER: i64 = 1_806_195_600;
const FROM_SUMMER: i64 = 1_824_944_400;

fn berlin(unix: i64) -> i32 {
    let summer = (TO_SUMMER..FROM_SUMMER).contains(&unix);
    (HOUR + if summer { HOUR } else { 0 }) as i32
}

/// Follows a caller from a day and a half before the clocks are set until a
/// day and a half after, and returns the minutes, counted from that moment, at
/// which it goes by something else than the clock on the wall says.
///
/// It sleeps until the next change, or for `longest` at most.
fn wrong(slots: &[Slot], set: i64, longest: Option<i64>) -> Vec<i64> {
    let local = |unix| Moment::at(unix, berlin(unix));
    let begin = set - 36 * HOUR;
    let mut wake = begin;
    let mut goes_by = None;
    let mut wrong = Vec::new();
    for unix in (begin..set + 36 * HOUR).step_by(MINUTE as usize) {
        if unix == wake {
            goes_by = counts(slots, local(unix));
            let sleep = next_change(slots, local(unix)).map_or(i64::MAX, |t| t.as_secs() as i64);
            wake = unix.saturating_add(sleep.min(longest.unwrap_or(i64::MAX)));
        }
        if goes_by != counts(slots, local(unix)) {
            wrong.push((unix - set) / MINUTE);
        }
    }
    wrong
}

fn nights(stop: &str) -> [Slot; 1] {
    [Slot {
        days: Days::EVERY,
        start: Time::parse("22:00").unwrap(),
        stop: Time::parse(stop).unwrap(),
        limit: None,
    }]
}

#[test]
fn a_night_is_an_hour_shorter_or_longer() {
    // To summer time: 07:00 is an hour earlier than it was to be. A caller
    // that sleeps through is late by that hour, once.
    let night = nights("07:00");
    let late: Vec<i64> = (4 * 60..5 * 60).collect();
    assert_eq!(wrong(&night, TO_SUMMER, None), late);
    // One that looks again every five minutes is not.
    assert_eq!(wrong(&night, TO_SUMMER, Some(5 * MINUTE)), [0; 0]);
    // From summer time: it wakes an hour early, finds nothing new and waits.
    assert_eq!(wrong(&night, FROM_SUMMER, None), [0; 0]);
}

#[test]
fn a_stop_in_the_hour_that_is_left_out_comes_with_the_change() {
    let night = nights("02:30");
    let late: Vec<i64> = (0..30).collect();
    assert_eq!(wrong(&night, TO_SUMMER, None), late);
    let soon = wrong(&night, TO_SUMMER, Some(5 * MINUTE));
    assert!(soon.len() < 5, "{soon:?}");
}

#[test]
fn an_hour_that_comes_twice_has_its_slots_twice() {
    // 02:30 is over once, and half an hour later it is 02:00 again.
    let night = nights("02:30");
    let missed: Vec<i64> = (0..30).collect();
    // Asleep until 22:00, the caller does not hear of it.
    assert_eq!(wrong(&night, FROM_SUMMER, None), missed);
    let soon = wrong(&night, FROM_SUMMER, Some(5 * MINUTE));
    assert!(soon.len() < 5, "{soon:?}");
}

/// The promise in the documentation, for any schedule.
#[test]
fn setting_the_clocks_does_no_harm() {
    let mut random = Random(0x5eed_0103);
    for _ in 0..150 {
        let slots = schedule(&mut random, 4);
        for set in [TO_SUMMER, FROM_SUMMER] {
            // It is wrong within one hour at most, after the clocks are set,
            // and right from then on.
            let hour = wrong(&slots, set, None);
            if let (Some(first), Some(last)) = (hour.first(), hour.last()) {
                assert!(*first >= 0 && last - first < 60, "{hour:?} {slots:?}");
            }
            // Never for longer than the caller sleeps.
            let longest = 7;
            let some = wrong(&slots, set, Some(longest * MINUTE));
            for wrong in &some {
                let still = (0..longest).all(|on| some.contains(&(wrong + on)));
                assert!(!still, "{some:?} {slots:?}");
            }
        }
    }
}
