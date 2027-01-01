//! The rows of the window, the numbers its fields take, and the changes that
//! wait for an answer. What can be set, with its limits, is in
//! [`allmedia_core::settings`].

use std::ops::RangeInclusive;

use allmedia_core::settings::{self, Change, Field};
use gpui::{Context, Window};

use super::view::SettingsView;

/// A row of the window: a setting, or something to read or to press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Row {
    Theme,
    Density,
    ReduceMotion,
    OnClose,
    Notify,
    WatchClipboard,
    SaveTo,
    DownloadsAtOnce,
    Connections,
    WhenDone,
    WhenAllDone,
    ThenRun,
    LimitDownload,
    LimitUpload,
    AskQuality,
    DefaultQuality,
    Subtitles,
    Ffmpeg,
    TorrentPort,
    SeedRatio,
    SeedTime,
    UploadSlots,
    FindPeers,
    /// The browsers and their extension. No setting is behind them.
    Extension,
    /// The table of saved ones. The core keeps them, and no setting does.
    Cookies,
    Scheduled,
    Times,
    Categories,
    Version,
    CheckUpdates,
    Data,
    Licences,
}

impl Row {
    /// The row that sets this.
    pub(crate) fn of(field: Field) -> Self {
        match field {
            Field::Theme => Self::Theme,
            Field::Density => Self::Density,
            Field::ReduceMotion => Self::ReduceMotion,
            Field::OnClose => Self::OnClose,
            Field::Notify => Self::Notify,
            Field::WatchClipboard => Self::WatchClipboard,
            Field::SaveTo => Self::SaveTo,
            Field::DownloadsAtOnce => Self::DownloadsAtOnce,
            Field::Connections => Self::Connections,
            Field::WhenDone => Self::WhenDone,
            Field::WhenAllDone => Self::WhenAllDone,
            Field::ThenRun => Self::ThenRun,
            Field::LimitDownload => Self::LimitDownload,
            Field::LimitUpload => Self::LimitUpload,
            Field::AskQuality => Self::AskQuality,
            Field::DefaultQuality => Self::DefaultQuality,
            Field::Subtitles => Self::Subtitles,
            Field::Ffmpeg => Self::Ffmpeg,
            Field::TorrentPort => Self::TorrentPort,
            Field::SeedRatio => Self::SeedRatio,
            Field::SeedTime => Self::SeedTime,
            Field::UploadSlots => Self::UploadSlots,
            Field::FindPeers => Self::FindPeers,
            Field::Scheduled => Self::Scheduled,
            Field::Times => Self::Times,
            Field::Categories => Self::Categories,
            Field::CheckUpdates => Self::CheckUpdates,
        }
    }
}

// ---- numbers --------------------------------------------------------------------

/// The numbers a field takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Numbers {
    pub(super) least: u32,
    pub(super) most: u32,
    /// What Up and Down add and take away.
    pub(super) step: u32,
    /// They are tenths, and are written with one digit after the point.
    in_tenths: bool,
}

/// With Shift, Up and Down make this many steps.
const BIG_STEP: u32 = 10;

pub(super) const DOWNLOADS_AT_ONCE: Numbers = Numbers::of(settings::DOWNLOADS_AT_ONCE, 1);
pub(super) const CONNECTIONS: Numbers = Numbers::of(settings::CONNECTIONS, 1);
/// A speed in KB/s. The most is as long a number as its field has room for in
/// the smallest window.
pub(super) const SPEED: Numbers = Numbers::of(settings::SPEED, 64);
pub(super) const PORTS: Numbers = Numbers {
    least: *settings::PORTS.start() as u32,
    most: *settings::PORTS.end() as u32,
    step: 1,
    in_tenths: false,
};
pub(super) const RATIO: Numbers = Numbers {
    in_tenths: true,
    ..Numbers::of(settings::RATIO, 1)
};
pub(super) const SEED_MINUTES: Numbers = Numbers::of(settings::SEED_MINUTES, 1);
pub(super) const UPLOAD_SLOTS: Numbers = Numbers::of(settings::UPLOAD_SLOTS, 1);

impl Numbers {
    const fn of(range: RangeInclusive<u32>, step: u32) -> Self {
        Self {
            least: *range.start(),
            most: *range.end(),
            step,
            in_tenths: false,
        }
    }

    /// Reads what was typed. The error is for the user.
    pub(super) fn read(self, text: &str) -> Result<u32, String> {
        let number = match self.in_tenths {
            true => tenths(text),
            false => whole_number(text),
        };
        number
            .filter(|number| (self.least..=self.most).contains(number))
            .ok_or_else(|| match self.in_tenths {
                true => format!(
                    "Enter a number from {} to {}, with one digit after the point.",
                    self.shown(self.least),
                    self.shown(self.most)
                ),
                false => {
                    let shown = |number: u32| crate::format::count(number as usize);
                    format!(
                        "Enter a number from {} to {}.",
                        shown(self.least),
                        shown(self.most)
                    )
                }
            })
    }

    /// The number as its field has it.
    pub(super) fn shown(self, number: u32) -> String {
        match self.in_tenths {
            true => format!("{}.{}", number / 10, number % 10),
            false => number.to_string(),
        }
    }

    /// The number one step on from this one, or ten. It stops at the ends.
    pub(super) fn step(self, from: u32, up: bool, big: bool) -> u32 {
        let by = if big { self.step * BIG_STEP } else { self.step };
        let to = if up {
            from.saturating_add(by)
        } else {
            from.saturating_sub(by)
        };
        to.clamp(self.least, self.most)
    }
}

/// Digits, or digits in groups as the app writes them: "1,024". Not "1,5",
/// which is a fraction in much of the world, and not 15.
fn whole_number(text: &str) -> Option<u32> {
    let text = text.trim();
    let mut groups = text.split(',');
    let first = groups.next()?;
    let is_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let mut digits = first.to_owned();
    let mut grouped = false;
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        grouped = true;
        digits.push_str(group);
    }
    let fits = is_digits(&digits) && !first.is_empty() && (!grouped || first.len() <= 3);
    // A number that is too long for the type is too large for any field.
    fits.then(|| digits.parse().unwrap_or(u32::MAX))
}

/// A number with at most one digit after the point, in tenths. A comma will do
/// too: no ratio is so long that it would stand between thousands.
fn tenths(text: &str) -> Option<u32> {
    let text = text.trim();
    let (whole, part) = text.split_once(['.', ',']).unwrap_or((text, "0"));
    let is_digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !is_digits(whole) || part.len() != 1 || !is_digits(part) {
        return None;
    }
    let whole = whole.parse().unwrap_or(u32::MAX);
    Some(u32::saturating_mul(whole, 10).saturating_add(part.parse().ok()?))
}

/// A port at random that is none of these. Another program can have it: that
/// shows when it is used.
pub(super) fn another_port(not: &[u16]) -> u16 {
    // The standard library's hasher is seeded by the system's random numbers.
    use std::hash::{BuildHasher, RandomState};
    let random = RandomState::new().hash_one(0_u8);
    let ports = settings::PORTS;
    let count = u64::from(ports.end() - ports.start()) + 1;
    let from = ports.start() + (random % count) as u16;
    let mut all = (from..=*ports.end()).chain(ports);
    all.find(|port| !not.contains(port)).unwrap_or(from)
}

// ---- changes that wait for an answer ----------------------------------------------

/// Names one change that the user wants, so that the owner can answer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChangeId(u64);

/// What is left to do in the window once a change has been made.
pub(super) type Then = Box<dyn FnOnce(&mut SettingsView, &mut Window, &mut Context<SettingsView>)>;

pub(super) struct Wish {
    id: ChangeId,
    pub(super) change: Change,
    pub(super) then: Option<Then>,
}

impl Wish {
    pub(super) fn row(&self) -> Row {
        Row::of(self.change.field())
    }
}

/// The changes that the owner has not answered yet, oldest first. Until then
/// the window shows the values that were there before.
#[derive(Default)]
pub(super) struct Wishes {
    next: u64,
    list: Vec<Wish>,
}

impl Wishes {
    pub(super) fn add(&mut self, change: Change, then: Option<Then>) -> ChangeId {
        let id = ChangeId(self.next);
        self.next += 1;
        self.list.push(Wish { id, change, then });
        id
    }

    /// The owner has answered this one.
    pub(super) fn take(&mut self, id: ChangeId) -> Option<Wish> {
        let at = self.list.iter().position(|wish| wish.id == id)?;
        Some(self.list.remove(at))
    }

    /// Whether the user wants something else in this row by now.
    pub(super) fn has(&self, row: Row) -> bool {
        self.list.iter().any(|wish| wish.row() == row)
    }

    pub(super) fn changes(&self) -> impl Iterator<Item = &Change> {
        self.list.iter().map(|wish| &wish.change)
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::Settings;

    use super::*;

    #[test]
    fn numbers_are_read_and_kept_within_their_limits() {
        let read = |text| CONNECTIONS.read(text).ok();
        assert_eq!(read("8"), Some(8));
        assert_eq!(read(" 32 "), Some(32));
        assert_eq!(read("008"), Some(8));
        for text in [
            "",
            "0",
            "33",
            "-1",
            "1.5",
            "1,5",
            "eight",
            "8 KB/s",
            "99999999999999",
            "+3",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        assert_eq!(
            CONNECTIONS.read("33").unwrap_err(),
            "Enter a number from 1 to 32."
        );
    }

    #[test]
    fn a_long_number_can_be_typed_as_it_is_written() {
        let read = |text| SPEED.read(text).ok();
        assert_eq!(read("1,024"), Some(1024));
        assert_eq!(read("999,999"), Some(999_999));
        for text in [
            "1,000,000",
            "1,02",
            "1,0240",
            ",024",
            "1024,000",
            "1,,024",
            "1,024,",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        assert_eq!(
            SPEED.read("0").unwrap_err(),
            "Enter a number from 1 to 999,999."
        );
    }

    #[test]
    fn a_ratio_is_read_and_written_in_tenths() {
        let read = |text| RATIO.read(text).ok();
        for (text, tenths) in [
            ("1", 10),
            ("1.0", 10),
            (" 0.5 ", 5),
            ("2,5", 25),
            ("100", 1000),
        ] {
            assert_eq!(read(text), Some(tenths), "{text}");
        }
        for text in [
            "",
            "0",
            "0.0",
            "100.1",
            ".5",
            "1.",
            "1.25",
            "1.5.0",
            "-1",
            "a",
            "9999999999",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        assert_eq!(
            RATIO.read("0").unwrap_err(),
            "Enter a number from 0.1 to 100.0, with one digit after the point."
        );
        for tenths in [1, 10, 15, 1000] {
            assert_eq!(RATIO.read(&RATIO.shown(tenths)), Ok(tenths));
        }
        assert_eq!(RATIO.shown(RATIO.step(10, true, false)), "1.1");
        assert_eq!(RATIO.shown(RATIO.step(10, true, true)), "2.0");
    }

    #[test]
    fn another_port_is_another_one() {
        let ports: Vec<u16> = (0..50).map(|_| another_port(&[])).collect();
        assert!(ports.iter().all(|port| settings::PORTS.contains(port)));
        assert!(ports.iter().any(|port| *port != ports[0]));
        let all_but_one: Vec<u16> = settings::PORTS.filter(|port| *port != 2000).collect();
        assert_eq!(another_port(&all_but_one), 2000);
    }

    #[test]
    fn a_step_stops_at_the_ends() {
        assert_eq!(CONNECTIONS.step(8, true, false), 9);
        assert_eq!(CONNECTIONS.step(8, false, false), 7);
        assert_eq!(CONNECTIONS.step(8, true, true), 18);
        assert_eq!(CONNECTIONS.step(30, true, true), 32);
        assert_eq!(CONNECTIONS.step(8, false, true), 1);
        assert_eq!(CONNECTIONS.step(1, false, false), 1);
        assert_eq!(SPEED.step(1024, true, false), 1088);
        assert_eq!(SPEED.step(1024, false, true), 384);
        assert_eq!(SPEED.step(999_999, true, false), 999_999);
    }

    #[test]
    fn the_defaults_are_within_the_limits() {
        let values = Settings::default();
        let is_ok = |numbers: Numbers, value: u32| numbers.read(&value.to_string()) == Ok(value);
        assert!(is_ok(DOWNLOADS_AT_ONCE, values.downloads_at_once));
        assert!(is_ok(CONNECTIONS, values.connections));
        assert!(is_ok(SPEED, values.limit_download.kbs));
        assert!(is_ok(SPEED, values.limit_upload.kbs));
        assert!(is_ok(SEED_MINUTES, values.seed_time.minutes));
        assert!(is_ok(UPLOAD_SLOTS, values.upload_slots));
        let ratio = values.seed_ratio.tenths;
        assert_eq!(RATIO.read(&RATIO.shown(ratio)), Ok(ratio));
    }

    #[test]
    fn a_change_waits_until_it_is_answered() {
        let mut wishes = Wishes::default();
        let first = wishes.add(Change::Connections(5), None);
        let second = wishes.add(Change::Connections(6), None);
        let wanted: Vec<_> = wishes.changes().cloned().collect();
        assert_eq!(wanted, [Change::Connections(5), Change::Connections(6)]);
        let taken = wishes.take(first).map(|wish| wish.change);
        assert_eq!(taken, Some(Change::Connections(5)));
        assert!(wishes.has(Row::Connections), "the newer one");
        assert!(wishes.take(first).is_none(), "once");
        assert!(wishes.take(second).is_some());
        assert!(!wishes.has(Row::Connections));
    }
}
