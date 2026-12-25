//! What can be set, as plain data: the values with their defaults and
//! limits, and the one change that each control makes.

use std::{collections::VecDeque, path::PathBuf};

use super::{
    categories::{self, Category},
    times::Slot,
};
use crate::{sheet::Preset, theme::ThemeChoice};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Density {
    #[default]
    Comfortable,
    Compact,
}

/// What closing the main window does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OnClose {
    #[default]
    KeepRunning,
    Quit,
}

/// What follows each download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WhenDone {
    #[default]
    Nothing,
    Show,
    Open,
}

/// What follows the last download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WhenAllDone {
    #[default]
    Nothing,
    Sleep,
    ShutDown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AskQuality {
    #[default]
    Always,
    Playlists,
    Never,
}

/// A speed limit that keeps its number while it is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limit {
    pub(crate) on: bool,
    pub(crate) kbs: u32,
}

/// Everything the settings window sets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SettingsValues {
    pub(crate) theme: ThemeChoice,
    pub(crate) density: Density,
    pub(crate) reduce_motion: bool,
    pub(crate) on_close: OnClose,
    pub(crate) notify: bool,
    pub(crate) watch_clipboard: bool,
    /// The download folder.
    pub(crate) save_to: PathBuf,
    pub(crate) downloads_at_once: u32,
    pub(crate) connections: u32,
    pub(crate) when_done: WhenDone,
    pub(crate) when_all_done: WhenAllDone,
    /// A command, or nothing.
    pub(crate) then_run: String,
    pub(crate) limit_download: Limit,
    pub(crate) limit_upload: Limit,
    pub(crate) ask_quality: AskQuality,
    pub(crate) default_quality: Preset,
    /// A language tag, such as `en`.
    pub(crate) subtitles: Option<String>,
    /// `None` is the one that the app finds by itself.
    pub(crate) ffmpeg: Option<PathBuf>,
    /// Download only at the times below.
    pub(crate) scheduled: bool,
    pub(crate) times: Vec<Slot>,
    /// Without "Other", which has nothing to set.
    pub(crate) categories: Vec<Category>,
    pub(crate) check_updates: bool,
}

impl SettingsValues {
    /// What a new install has. `downloads` is the system's Downloads folder.
    pub(crate) fn new(downloads: PathBuf) -> Self {
        Self {
            theme: ThemeChoice::System,
            density: Density::default(),
            reduce_motion: false,
            on_close: OnClose::default(),
            notify: true,
            watch_clipboard: false,
            categories: categories::standard(&downloads),
            save_to: downloads,
            downloads_at_once: 3,
            connections: 8,
            when_done: WhenDone::default(),
            when_all_done: WhenAllDone::default(),
            then_run: String::new(),
            limit_download: Limit {
                on: false,
                kbs: 1024,
            },
            limit_upload: Limit {
                on: false,
                kbs: 256,
            },
            ask_quality: AskQuality::default(),
            default_quality: Preset::Best,
            subtitles: None,
            ffmpeg: None,
            scheduled: false,
            times: Vec::new(),
            check_updates: true,
        }
    }

    /// Makes a change and returns the one that takes it back.
    pub(crate) fn apply(&mut self, change: Change) -> Change {
        use std::mem::replace;
        match change {
            Change::Theme(v) => Change::Theme(replace(&mut self.theme, v)),
            Change::Density(v) => Change::Density(replace(&mut self.density, v)),
            Change::ReduceMotion(v) => Change::ReduceMotion(replace(&mut self.reduce_motion, v)),
            Change::OnClose(v) => Change::OnClose(replace(&mut self.on_close, v)),
            Change::Notify(v) => Change::Notify(replace(&mut self.notify, v)),
            Change::WatchClipboard(v) => {
                Change::WatchClipboard(replace(&mut self.watch_clipboard, v))
            }
            Change::SaveTo(v) => Change::SaveTo(replace(&mut self.save_to, v)),
            Change::DownloadsAtOnce(v) => {
                Change::DownloadsAtOnce(replace(&mut self.downloads_at_once, v))
            }
            Change::Connections(v) => Change::Connections(replace(&mut self.connections, v)),
            Change::WhenDone(v) => Change::WhenDone(replace(&mut self.when_done, v)),
            Change::WhenAllDone(v) => Change::WhenAllDone(replace(&mut self.when_all_done, v)),
            Change::ThenRun(v) => Change::ThenRun(replace(&mut self.then_run, v)),
            Change::LimitDownload(v) => Change::LimitDownload(replace(&mut self.limit_download, v)),
            Change::LimitUpload(v) => Change::LimitUpload(replace(&mut self.limit_upload, v)),
            Change::AskQuality(v) => Change::AskQuality(replace(&mut self.ask_quality, v)),
            Change::DefaultQuality(v) => {
                Change::DefaultQuality(replace(&mut self.default_quality, v))
            }
            Change::Subtitles(v) => Change::Subtitles(replace(&mut self.subtitles, v)),
            Change::Ffmpeg(v) => Change::Ffmpeg(replace(&mut self.ffmpeg, v)),
            Change::Scheduled(v) => Change::Scheduled(replace(&mut self.scheduled, v)),
            Change::Times(v) => Change::Times(replace(&mut self.times, v)),
            Change::Categories(v) => Change::Categories(replace(&mut self.categories, v)),
            Change::CheckUpdates(v) => Change::CheckUpdates(replace(&mut self.check_updates, v)),
        }
    }
}

/// One changed setting, with its new value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Theme(ThemeChoice),
    Density(Density),
    ReduceMotion(bool),
    OnClose(OnClose),
    Notify(bool),
    WatchClipboard(bool),
    SaveTo(PathBuf),
    DownloadsAtOnce(u32),
    Connections(u32),
    WhenDone(WhenDone),
    WhenAllDone(WhenAllDone),
    ThenRun(String),
    LimitDownload(Limit),
    LimitUpload(Limit),
    AskQuality(AskQuality),
    DefaultQuality(Preset),
    Subtitles(Option<String>),
    Ffmpeg(Option<PathBuf>),
    Scheduled(bool),
    /// All rows of the schedule.
    Times(Vec<Slot>),
    /// All categories but "Other", in their order.
    Categories(Vec<Category>),
    CheckUpdates(bool),
}

impl Change {
    /// The row of the window that makes this change.
    pub(crate) fn row(&self) -> Row {
        match self {
            Self::Theme(_) => Row::Theme,
            Self::Density(_) => Row::Density,
            Self::ReduceMotion(_) => Row::ReduceMotion,
            Self::OnClose(_) => Row::OnClose,
            Self::Notify(_) => Row::Notify,
            Self::WatchClipboard(_) => Row::WatchClipboard,
            Self::SaveTo(_) => Row::SaveTo,
            Self::DownloadsAtOnce(_) => Row::DownloadsAtOnce,
            Self::Connections(_) => Row::Connections,
            Self::WhenDone(_) => Row::WhenDone,
            Self::WhenAllDone(_) => Row::WhenAllDone,
            Self::ThenRun(_) => Row::ThenRun,
            Self::LimitDownload(_) => Row::LimitDownload,
            Self::LimitUpload(_) => Row::LimitUpload,
            Self::AskQuality(_) => Row::AskQuality,
            Self::DefaultQuality(_) => Row::DefaultQuality,
            Self::Subtitles(_) => Row::Subtitles,
            Self::Ffmpeg(_) => Row::Ffmpeg,
            Self::Scheduled(_) => Row::Scheduled,
            Self::Times(_) => Row::Times,
            Self::Categories(_) => Row::Categories,
            Self::CheckUpdates(_) => Row::CheckUpdates,
        }
    }
}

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
    Scheduled,
    Times,
    Categories,
    Version,
    CheckUpdates,
    Data,
    Licences,
}

// ---- numbers --------------------------------------------------------------------

/// The numbers a field takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Numbers {
    pub(super) least: u32,
    pub(super) most: u32,
    /// What Up and Down add and take away.
    pub(super) step: u32,
}

/// With Shift, Up and Down make this many steps.
const BIG_STEP: u32 = 10;

pub(super) const DOWNLOADS_AT_ONCE: Numbers = Numbers {
    least: 1,
    most: 10,
    step: 1,
};
pub(super) const CONNECTIONS: Numbers = Numbers {
    least: 1,
    most: 32,
    step: 1,
};
/// A speed in KB/s. The most is about 1 GB/s, and as long a number as its
/// field has room for in the smallest window.
pub(super) const SPEED: Numbers = Numbers {
    least: 1,
    most: 999_999,
    step: 64,
};

impl Numbers {
    /// Reads what was typed. The error is for the user.
    pub(super) fn read(self, text: &str) -> Result<u32, String> {
        whole_number(text)
            .filter(|number| (self.least..=self.most).contains(number))
            .ok_or_else(|| {
                let shown = |number: u32| crate::format::count(number as usize);
                format!(
                    "Enter a number from {} to {}.",
                    shown(self.least),
                    shown(self.most)
                )
            })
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

// ---- changes that may be refused -------------------------------------------------

/// Names one reported change, so that its owner can refuse it later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChangeId(u64);

/// Of how many changes the values before them are kept. An owner that takes
/// longer than this to refuse one is not heard.
const KEPT: usize = 32;

/// The changes that were reported lately, each with the one that takes it
/// back.
#[derive(Debug, Default)]
pub(super) struct Reported {
    next: u64,
    list: VecDeque<(ChangeId, Change)>,
}

impl Reported {
    pub(super) fn add(&mut self, back: Change) -> ChangeId {
        let id = ChangeId(self.next);
        self.next += 1;
        if self.list.len() == KEPT {
            self.list.pop_front();
        }
        self.list.push_back((id, back));
        id
    }

    /// The owner refused a change: what has to be applied now, if anything.
    /// The user may have changed the same setting again since. Then the newer
    /// value stays, and what comes back if that one is refused as well is
    /// the value before both.
    pub(super) fn refuse(&mut self, id: ChangeId) -> Option<Change> {
        let at = self.list.iter().position(|(other, _)| *other == id)?;
        let (_, back) = self.list.remove(at)?;
        let later = self
            .list
            .iter_mut()
            .skip(at)
            .find(|(_, later)| later.row() == back.row());
        match later {
            Some((_, later)) => {
                *later = back;
                None
            }
            None => Some(back),
        }
    }

    /// The owner has set this row by itself. Nothing before that comes back.
    pub(super) fn forget(&mut self, row: Row) {
        self.list.retain(|(_, back)| back.row() != row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> SettingsValues {
        SettingsValues::new("/downloads".into())
    }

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
        let values = values();
        let is_ok = |numbers: Numbers, value: u32| numbers.read(&value.to_string()) == Ok(value);
        assert!(is_ok(DOWNLOADS_AT_ONCE, values.downloads_at_once));
        assert!(is_ok(CONNECTIONS, values.connections));
        assert!(is_ok(SPEED, values.limit_download.kbs));
        assert!(is_ok(SPEED, values.limit_upload.kbs));
    }

    #[test]
    fn a_change_can_be_taken_back() {
        let mut now = values();
        for change in [
            Change::Theme(ThemeChoice::Dark),
            Change::Density(Density::Compact),
            Change::ReduceMotion(true),
            Change::OnClose(OnClose::Quit),
            Change::Notify(false),
            Change::WatchClipboard(true),
            Change::SaveTo("/elsewhere".into()),
            Change::DownloadsAtOnce(5),
            Change::Connections(4),
            Change::WhenDone(WhenDone::Open),
            Change::WhenAllDone(WhenAllDone::Sleep),
            Change::ThenRun("say done".into()),
            Change::LimitDownload(Limit { on: true, kbs: 1 }),
            Change::LimitUpload(Limit { on: true, kbs: 2 }),
            Change::AskQuality(AskQuality::Never),
            Change::DefaultQuality(Preset::Audio),
            Change::Subtitles(Some("en".into())),
            Change::Ffmpeg(Some("/bin/ffmpeg".into())),
            Change::Scheduled(true),
            Change::Times(vec![Slot::NEW]),
            Change::Categories(Vec::new()),
            Change::CheckUpdates(false),
        ] {
            let row = change.row();
            let back = now.apply(change);
            assert_ne!(now, values(), "{row:?}");
            assert_eq!(back.row(), row);
            now.apply(back);
            assert_eq!(now, values(), "{row:?}");
        }
    }

    /// Changes `downloads_at_once` to `to` and reports it.
    fn set(now: &mut SettingsValues, reported: &mut Reported, to: u32) -> ChangeId {
        let back = now.apply(Change::DownloadsAtOnce(to));
        reported.add(back)
    }

    #[test]
    fn a_refused_change_brings_the_old_value_back() {
        let (mut now, mut reported) = (values(), Reported::default());
        let id = set(&mut now, &mut reported, 5);
        assert_eq!(reported.refuse(id), Some(Change::DownloadsAtOnce(3)));
        // Once.
        assert_eq!(reported.refuse(id), None);
    }

    #[test]
    fn refusing_an_older_change_leaves_the_newer_one() {
        let (mut now, mut reported) = (values(), Reported::default());
        let first = set(&mut now, &mut reported, 5);
        let other = now.apply(Change::Connections(2));
        reported.add(other);
        let second = set(&mut now, &mut reported, 6);
        assert_eq!(reported.refuse(first), None);
        // 5 was refused as well, so it is no value to go back to.
        assert_eq!(reported.refuse(second), Some(Change::DownloadsAtOnce(3)));
    }

    #[test]
    fn refusing_the_newer_change_first_works_as_well() {
        let (mut now, mut reported) = (values(), Reported::default());
        let first = set(&mut now, &mut reported, 5);
        let second = set(&mut now, &mut reported, 6);
        assert_eq!(reported.refuse(second), Some(Change::DownloadsAtOnce(5)));
        assert_eq!(reported.refuse(first), Some(Change::DownloadsAtOnce(3)));
    }

    #[test]
    fn what_the_owner_sets_is_not_undone_by_an_older_answer() {
        let (mut now, mut reported) = (values(), Reported::default());
        let id = set(&mut now, &mut reported, 5);
        reported.forget(Row::DownloadsAtOnce);
        assert_eq!(reported.refuse(id), None);
    }

    #[test]
    fn only_so_many_changes_are_remembered() {
        let (mut now, mut reported) = (values(), Reported::default());
        let first = set(&mut now, &mut reported, 5);
        for _ in 0..KEPT {
            set(&mut now, &mut reported, 6);
        }
        assert_eq!(reported.list.len(), KEPT);
        assert_eq!(reported.refuse(first), None);
    }
}
