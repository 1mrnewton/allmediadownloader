//! The times at which downloads may run: days, times of day, and what a list
//! of them says about a moment of the week.

use std::{fmt, time::Duration};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error, Unexpected},
};

const HOUR: u16 = 60;
const DAY: u16 = 24 * HOUR;
const WEEK: u16 = 7 * DAY;

/// Seconds in a minute.
const MINUTE: u32 = 60;

/// The days as they are written, from Monday.
pub const DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The days as they are saved, whatever they are called in the app.
const DAY_KEYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// Days of the week, counted from Monday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Days(u8);

impl Days {
    /// All seven.
    pub const EVERY: Self = Self(0b111_1111);
    /// Monday to Friday.
    pub const WEEKDAYS: Self = Self(0b001_1111);
    /// Saturday and Sunday.
    pub const WEEKENDS: Self = Self(0b110_0000);

    /// These days, with Monday as 0.
    pub fn of(days: impl IntoIterator<Item = usize>) -> Self {
        Self(days.into_iter().fold(0, |all, day| all | 1 << (day % 7)))
    }

    /// Whether this day is one of them, with Monday as 0.
    pub fn has(self, day: usize) -> bool {
        self.0 & 1 << (day % 7) != 0
    }

    fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// With this day added or taken away. The last day stays: a time on no
    /// day at all would never come.
    pub fn toggled(self, day: usize) -> Self {
        let other = Self(self.0 ^ 1 << (day % 7));
        if other.count() == 0 { self } else { other }
    }

    /// The shortest true summary: "Every day", "Mon–Fri", "Sat, Sun",
    /// "Mon, Wed, Fri". Three days or more in a row are a range, and a range
    /// may go on past Sunday: "Fri–Mon".
    pub fn summary(self) -> String {
        if self == Self::EVERY {
            return "Every day".to_owned();
        }
        let mut parts = Vec::new();
        // A range begins on a day whose day before is not one of them.
        for first in (0..7).filter(|day| self.has(*day) && !self.has(day + 6)) {
            let long = (1..7).take_while(|on| self.has(first + on)).count();
            if long >= 2 {
                let last = DAY_NAMES[(first + long) % 7];
                parts.push((first, format!("{}–{last}", DAY_NAMES[first])));
            } else {
                parts.extend((first..=first + long).map(|day| {
                    let day = day % 7;
                    (day, DAY_NAMES[day].to_owned())
                }));
            }
        }
        parts.sort_by_key(|(day, _)| *day);
        let parts: Vec<_> = parts.into_iter().map(|(_, part)| part).collect();
        parts.join(", ")
    }
}

/// `["mon", "fri"]`
impl Serialize for Days {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let days = DAY_KEYS.iter().enumerate();
        to.collect_seq(days.filter(|(day, _)| self.has(*day)).map(|(_, key)| key))
    }
}

impl<'de> Deserialize<'de> for Days {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let day = |key: String| {
            let found = DAY_KEYS.iter().position(|day| *day == key);
            found.ok_or_else(|| D::Error::unknown_variant(&key, &DAY_KEYS))
        };
        let days = Vec::<String>::deserialize(from)?.into_iter().map(day);
        Ok(Self::of(days.collect::<Result<Vec<_>, _>>()?))
    }
}

/// A time of day, to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time(u16);

impl Time {
    /// 00:00, with which a day begins.
    pub const MIDNIGHT: Self = Self(0);

    /// `None` when there is no such time of day.
    pub const fn new(hour: u16, minute: u16) -> Option<Self> {
        if hour < 24 && minute < 60 {
            Some(Self(hour * HOUR + minute))
        } else {
            None
        }
    }

    /// The minutes since midnight.
    pub fn minutes(self) -> u16 {
        self.0
    }

    /// Reads what was typed: "22:00", "7:30", "7.30", or "7" for the hour.
    pub fn parse(text: &str) -> Option<Self> {
        let number = |text: &str, digits: std::ops::RangeInclusive<usize>| {
            let is_one = digits.contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
            is_one.then(|| text.parse().ok()).flatten()
        };
        let text = text.trim();
        match text.split_once([':', '.']) {
            Some((hour, minute)) => Self::new(number(hour, 1..=2)?, number(minute, 2..=2)?),
            None => Self::new(number(text, 1..=2)?, 0),
        }
    }
}

impl fmt::Display for Time {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / HOUR, self.0 % HOUR)
    }
}

/// `"22:00"`
impl Serialize for Time {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let text = String::deserialize(from)?;
        Self::parse(&text).ok_or_else(|| {
            D::Error::invalid_value(Unexpected::Str(&text), &"a time of day, such as \"22:00\"")
        })
    }
}

/// A moment of the week by the clock on the wall: a day, a time of day, and
/// how many seconds of that minute are gone.
///
/// Nothing here reads a clock. The caller does, and says what it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moment {
    /// The seconds since Monday began, if every day had 24 hours.
    second: u32,
}

impl Moment {
    /// The moment at which this minute begins, with Monday as day 0.
    pub fn new(day: usize, time: Time) -> Self {
        let minute = (day % 7) as u32 * u32::from(DAY) + u32::from(time.0);
        Self {
            second: minute * MINUTE,
        }
    }

    /// What local clocks show at a moment in Unix seconds, if they are
    /// `offset` seconds ahead of UTC then.
    pub fn at(unix: i64, offset: i32) -> Self {
        const DAY: i64 = 24 * 60 * 60;
        const WEEK: i64 = 7 * DAY;
        // The first day of 1970 was a Thursday.
        let second = unix.rem_euclid(WEEK) + i64::from(offset) + 3 * DAY;
        Self {
            second: second.rem_euclid(WEEK) as u32,
        }
    }

    /// The minute of the week.
    fn minute(self) -> u16 {
        (self.second / MINUTE) as u16
    }
}

/// One row of the schedule: on these days, from one time to the other,
/// downloads run, at most this fast.
///
/// A stop that is not later than the start is on the next day. So the same
/// time twice is a whole day, and no order of typing the two is ever wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    /// The days on which it begins.
    pub days: Days,
    /// When it begins.
    pub start: Time,
    /// When it is over: the first minute that is not in it.
    pub stop: Time,
    /// The speed limit in KB/s. `None` is no limit of its own.
    ///
    /// The general limit goes on counting beside it: see [`slower`].
    pub limit: Option<u32>,
}

impl Slot {
    /// What "Add time" adds.
    pub const NEW: Self = Self {
        days: Days::EVERY,
        start: Time::MIDNIGHT,
        stop: Time(6 * HOUR),
        limit: None,
    };

    /// How long it lasts, in minutes: up to a whole day.
    fn length(&self) -> u16 {
        match (self.stop.0 + DAY - self.start.0) % DAY {
            0 => DAY,
            minutes => minutes,
        }
    }

    /// The minutes of the week at which it begins.
    fn starts(&self) -> impl Iterator<Item = u16> {
        let (days, start) = (self.days, self.start.0);
        (0..7u16)
            .filter(move |day| days.has(usize::from(*day)))
            .map(move |day| day * DAY + start)
    }

    fn covers(&self, minute: u16) -> bool {
        self.starts()
            .any(|start| (minute + WEEK - start) % WEEK < self.length())
    }

    /// Whether some minute of the week is in both.
    pub fn overlaps(&self, other: &Self) -> bool {
        // Two spans meet if one of them begins within the other.
        self.starts().any(|start| other.covers(start))
            || other.starts().any(|start| self.covers(start))
    }
}

/// The slot that counts at a moment: the first one that covers it, as with
/// the categories. Without one, nothing downloads.
pub fn slot_at(slots: &[Slot], now: Moment) -> Option<&Slot> {
    slot_in(slots, now.minute())
}

fn slot_in(slots: &[Slot], minute: u16) -> Option<&Slot> {
    slots.iter().find(|slot| slot.covers(minute))
}

/// How long it is until what counts changes: whether downloads run, or how
/// fast they may. One slot that takes over from another with the same limit
/// is no change. `None` if what counts now always does.
///
/// It is the time until the clock on the wall shows the next change, as if no
/// clock were ever set. The caller does two things about those that are, to
/// summer time, by the user, or while the computer sleeps:
///
/// - When the time is over, it asks [`slot_at`] and this again instead of
///   assuming the change. On the day summer time ends it is an hour too
///   early then, finds nothing new and waits for the hour that is left.
/// - It asks again after a few minutes in any case. On the day summer time
///   begins it would be up to an hour late without that, once.
///
/// With both it is never wrong for longer than those few minutes. An hour
/// that comes twice has its slots twice, and one that is left out has none.
pub fn next_change(slots: &[Slot], now: Moment) -> Option<Duration> {
    let counts = |minute: u16| slot_in(slots, minute % WEEK).map(|slot| slot.limit);
    let minute = now.minute();
    // Nothing changes but where a slot begins or is over.
    let ends = slots.iter().flat_map(|slot| {
        let length = slot.length();
        slot.starts().flat_map(move |start| [start, start + length])
    });
    let mut ahead: Vec<u16> = ends.map(|end| (end + WEEK - minute) % WEEK).collect();
    ahead.sort_unstable();
    ahead.dedup();
    let change = ahead
        .into_iter()
        .find(|ahead| counts(minute + ahead) != counts(minute))?;
    let seconds = u32::from(change) * MINUTE - now.second % MINUTE;
    Some(Duration::from_secs(seconds.into()))
}

/// The limit in force where there are two, such as that of a row and the
/// general one for all downloads: the smaller of those that are on. `None`
/// is no limit.
pub fn slower(one: Option<u64>, other: Option<u64>) -> Option<u64> {
    match (one, other) {
        (Some(one), Some(other)) => Some(one.min(other)),
        (one, other) => one.or(other),
    }
}

/// The first two slots that overlap and say different things about the speed,
/// so that the user can be told which of them counts.
pub fn clash(slots: &[Slot]) -> Option<(usize, usize)> {
    (0..slots.len())
        .flat_map(|a| (a + 1..slots.len()).map(move |b| (a, b)))
        .find(|(a, b)| slots[*a].limit != slots[*b].limit && slots[*a].overlaps(&slots[*b]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> Time {
        Time::parse(text).unwrap_or_else(|| panic!("{text} is a time"))
    }

    fn moment(day: usize, at: &str) -> Moment {
        Moment::new(day, time(at))
    }

    fn slot(days: Days, start: &str, stop: &str, limit: Option<u32>) -> Slot {
        Slot {
            days,
            start: time(start),
            stop: time(stop),
            limit,
        }
    }

    #[test]
    fn days_have_the_shortest_true_summary() {
        for (days, summary) in [
            (Days::EVERY, "Every day"),
            (Days::WEEKDAYS, "Mon–Fri"),
            (Days::WEEKENDS, "Sat, Sun"),
            (Days::of([0, 2, 4]), "Mon, Wed, Fri"),
            (Days::of([3]), "Thu"),
            (Days::of([0, 1]), "Mon, Tue"),
            (Days::of([0, 1, 2, 4]), "Mon–Wed, Fri"),
            (Days::of([1, 3, 4, 5, 6]), "Tue, Thu–Sun"),
            // Round the end of the week.
            (Days::of([5, 6, 0]), "Sat–Mon"),
            (Days::of([4, 5, 6, 0]), "Fri–Mon"),
            (Days::of([2, 5, 6, 0]), "Wed, Sat–Mon"),
            (Days::of([6, 0]), "Mon, Sun"),
            (Days::of([6, 0, 3]), "Mon, Thu, Sun"),
            (Days::of([0, 1, 2, 3, 4, 5]), "Mon–Sat"),
            (Days::of([1, 2, 3, 4, 5, 6]), "Tue–Sun"),
            (Days::of([0, 1, 3, 4, 5, 6]), "Thu–Tue"),
        ] {
            assert_eq!(days.summary(), summary);
        }
    }

    /// Every set of days is read back from its summary as the same set.
    #[test]
    fn no_summary_leaves_a_day_out() {
        let day = |name: &str| DAY_NAMES.iter().position(|day| *day == name).unwrap();
        for set in 1..Days::EVERY.0 {
            let summary = Days(set).summary();
            let days = summary.split(", ").flat_map(|part| {
                let (first, last) = part.split_once('–').unwrap_or((part, part));
                let (first, last) = (day(first), day(last));
                (first..=if last < first { last + 7 } else { last }).collect::<Vec<_>>()
            });
            assert_eq!(Days::of(days), Days(set), "{summary}");
        }
    }

    #[test]
    fn of_two_limits_the_smaller_counts() {
        for (one, other, both) in [
            (None, None, None),
            (Some(5), None, Some(5)),
            (Some(5), Some(9), Some(5)),
            (Some(5), Some(5), Some(5)),
        ] {
            assert_eq!(slower(one, other), both);
            assert_eq!(slower(other, one), both);
        }
    }

    #[test]
    fn the_last_day_stays() {
        let two = Days::of([1, 2]);
        assert_eq!(two.toggled(1), Days::of([2]));
        assert_eq!(two.toggled(1).toggled(2), Days::of([2]));
        assert_eq!(Days::of([2]).toggled(6), Days::of([2, 6]));
    }

    #[test]
    fn a_time_is_read_as_people_type_it() {
        for (typed, shown) in [
            ("22:00", "22:00"),
            ("7:30", "07:30"),
            (" 07.30 ", "07:30"),
            ("7", "07:00"),
            ("0:00", "00:00"),
            ("23:59", "23:59"),
        ] {
            assert_eq!(time(typed).to_string(), shown);
        }
        for typed in [
            "", ":", "24:00", "24", "12:60", "7:5", "7:", ":30", "7:300", "noon", "7 pm", "-1:00",
            "+7", "٧",
        ] {
            assert_eq!(Time::parse(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_stop_before_the_start_is_on_the_next_day() {
        let night = [slot(Days::WEEKDAYS, "22:00", "07:00", None)];
        let runs = |day, at| slot_at(&night, moment(day, at)).is_some();
        assert!(!runs(0, "21:59"));
        assert!(runs(0, "22:00"));
        assert!(runs(1, "06:59"));
        assert!(!runs(1, "07:00"));
        // It began on Friday.
        assert!(runs(5, "03:00"));
        assert!(!runs(5, "23:00"));
        // Nothing began on Sunday.
        assert!(!runs(0, "03:00"));
    }

    #[test]
    fn the_same_time_twice_is_a_whole_day() {
        let sunday = [slot(Days::of([6]), "06:00", "06:00", None)];
        let runs = |day, at| slot_at(&sunday, moment(day, at)).is_some();
        assert!(!runs(6, "05:59"));
        assert!(runs(6, "06:00") && runs(6, "23:59"));
        // Past the end of the week.
        assert!(runs(0, "00:00") && runs(0, "05:59"));
        assert!(!runs(0, "06:00"));
    }

    #[test]
    fn slots_overlap_also_past_midnight_and_past_sunday() {
        let every = Days::EVERY;
        let night = slot(Days::of([6]), "22:00", "07:00", None);
        for (other, overlap) in [
            (slot(Days::of([0]), "06:00", "12:00", None), true),
            // One begins as the other stops.
            (slot(Days::of([0]), "07:00", "12:00", None), false),
            (slot(Days::of([6]), "12:00", "22:00", None), false),
            (slot(Days::of([6]), "12:00", "22:01", None), true),
            (slot(every, "23:00", "23:30", None), true),
            (slot(Days::WEEKDAYS, "23:00", "23:30", None), false),
            (slot(Days::of([6]), "08:00", "08:00", None), true),
        ] {
            assert_eq!(night.overlaps(&other), overlap, "{other:?}");
            assert_eq!(other.overlaps(&night), overlap, "{other:?}");
        }
        assert!(night.overlaps(&night));
    }

    #[test]
    fn where_slots_overlap_the_first_one_counts() {
        let slots = [
            slot(Days::WEEKENDS, "00:00", "23:59", Some(2048)),
            slot(Days::EVERY, "22:00", "07:00", None),
        ];
        let limit = |day, at| slot_at(&slots, moment(day, at)).map(|slot| slot.limit);
        assert_eq!(limit(5, "23:00"), Some(Some(2048)));
        assert_eq!(limit(4, "23:00"), Some(None));
        assert_eq!(limit(4, "12:00"), None);
        // Between the first one's end and midnight there is the second.
        assert_eq!(limit(5, "23:59"), Some(None));
    }

    #[test]
    fn only_slots_that_disagree_clash() {
        let slow = slot(Days::EVERY, "08:00", "12:00", Some(512));
        let fast = slot(Days::EVERY, "10:00", "14:00", None);
        let later = slot(Days::EVERY, "15:00", "16:00", None);
        assert_eq!(clash(&[later, slow, fast]), Some((1, 2)));
        assert_eq!(clash(&[later, slow]), None);
        let also_slow = Slot {
            limit: slow.limit,
            ..fast
        };
        assert_eq!(clash(&[slow, also_slow]), None);
        assert_eq!(clash(&[]), None);
    }

    #[test]
    fn a_moment_is_what_local_clocks_show() {
        // 26 December 2026, 21:30:15 UTC, was a Saturday.
        let unix = 1_798_320_615;
        let shown = |offset| {
            let moment = Moment::at(unix, offset);
            let minute = moment.minute();
            let time = Time(minute % DAY).to_string();
            (
                DAY_NAMES[usize::from(minute / DAY)],
                time,
                moment.second % MINUTE,
            )
        };
        assert_eq!(shown(0), ("Sat", "21:30".into(), 15));
        assert_eq!(shown(5 * 3600 + 45 * 60), ("Sun", "03:15".into(), 15));
        assert_eq!(shown(-8 * 3600), ("Sat", "13:30".into(), 15));
        // Sunday to Monday, and before 1970.
        assert_eq!(Moment::at(1_798_416_000, 0), moment(0, "00:00"));
        assert_eq!(Moment::at(-60, 0), moment(2, "23:59"));
        // Nonsense stays within the week.
        for unix in [i64::MIN, i64::MAX] {
            for offset in [i32::MIN, 0, i32::MAX] {
                assert!(Moment::at(unix, offset).minute() < WEEK);
            }
        }
    }

    fn minutes(minutes: u64) -> Option<Duration> {
        Some(Duration::from_secs(minutes * 60))
    }

    #[test]
    fn the_next_change_is_a_start_or_a_stop() {
        let night = [slot(Days::WEEKDAYS, "22:00", "07:00", None)];
        let next = |day, at| next_change(&night, moment(day, at));
        assert_eq!(next(0, "21:00"), minutes(60));
        assert_eq!(next(0, "22:00"), minutes(9 * 60));
        assert_eq!(next(1, "06:59"), minutes(1));
        // From Saturday morning to Monday evening, past the end of the week.
        assert_eq!(next(5, "07:00"), minutes((2 * 24 + 15) * 60));
    }

    #[test]
    fn the_seconds_of_a_minute_count() {
        let night = [slot(Days::EVERY, "22:00", "07:00", None)];
        // A Thursday.
        let nine: i64 = 21 * 3600;
        let next = |second| next_change(&night, Moment::at(nine + second, 0));
        assert_eq!(next(0), Some(Duration::from_secs(3600)));
        assert_eq!(next(1), Some(Duration::from_secs(3599)));
        assert_eq!(next(3599), Some(Duration::from_secs(1)));
        assert_eq!(next(3600), minutes(9 * 60));
    }

    #[test]
    fn what_always_counts_never_changes() {
        let now = moment(3, "12:00");
        assert_eq!(next_change(&[], now), None);
        let always = slot(Days::EVERY, "06:00", "06:00", Some(512));
        assert_eq!(next_change(&[always], now), None);
        // No day at all.
        let never = slot(Days::of([]), "06:00", "08:00", None);
        assert_eq!(next_change(&[never], now), None);
        // The second one never counts.
        let hidden = slot(Days::EVERY, "14:00", "15:00", None);
        assert_eq!(next_change(&[always, hidden], now), None);
        assert_eq!(next_change(&[hidden, always], now), minutes(2 * 60));
    }

    #[test]
    fn a_slot_that_goes_on_with_the_same_limit_is_no_change() {
        let evening = slot(Days::EVERY, "20:00", "23:00", None);
        let night = slot(Days::EVERY, "23:00", "02:00", None);
        let slow = Slot {
            limit: Some(512),
            ..night
        };
        let now = moment(6, "22:00");
        assert_eq!(next_change(&[evening, night], now), minutes(4 * 60));
        assert_eq!(next_change(&[evening, slow], now), minutes(60));
    }
}
