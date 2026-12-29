//! What can be set: every setting with its type and its default, in one table.

use std::{ops::RangeInclusive, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    categories::{self, Category},
    schedule::Slot,
};

/// How many downloads can run at the same time.
pub const DOWNLOADS_AT_ONCE: RangeInclusive<u32> = 1..=10;
/// How many connections one download can have.
pub const CONNECTIONS: RangeInclusive<u32> = 1..=32;
/// The speeds a limit can have, in KB/s. The most is about 1 GB/s.
pub const SPEED: RangeInclusive<u32> = 1..=999_999;
/// The lines that [`Quality::UpTo`] can have.
pub const LINES: RangeInclusive<u32> = 1..=10_000;
/// The ports that peers can connect to: those below are the system's.
pub const PORTS: RangeInclusive<u16> = 1024..=65_535;
/// How many peers of one torrent are sent data at the same time.
pub const UPLOAD_SLOTS: RangeInclusive<u32> = 1..=20;
/// The ratios that a [`RatioLimit`] can have, in tenths.
pub const RATIO: RangeInclusive<u32> = 1..=1000;
/// The minutes that a [`TimeLimit`] can have. The most is a year.
pub const SEED_MINUTES: RangeInclusive<u32> = 1..=525_600;
/// The most rows that the schedule can have.
pub const MAX_TIMES: usize = 100;
/// The most categories there can be.
pub const MAX_CATEGORIES: usize = 1000;

/// Which theme the app uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    /// The one the system has, also when that changes.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// How much room a download has in the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    /// Two lines.
    #[default]
    Comfortable,
    /// One line.
    Compact,
}

/// What closing the main window does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnClose {
    /// The app goes on in the background while there is something to do.
    #[default]
    KeepRunning,
    /// The app ends.
    Quit,
}

/// What follows each download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenDone {
    /// Nothing.
    #[default]
    Nothing,
    /// The file is shown in its folder.
    Show,
    /// The file is opened.
    Open,
}

/// What follows the last download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenAllDone {
    /// Nothing.
    #[default]
    Nothing,
    /// The computer goes to sleep.
    Sleep,
    /// The computer is shut down.
    ShutDown,
}

/// For which links the user chooses the quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskQuality {
    /// For all of them.
    #[default]
    Always,
    /// Only for playlists. A single video has the default quality.
    Playlists,
    /// For none. All have the default quality.
    Never,
}

/// The quality that is taken where nobody is asked.
///
/// The choices of the app are saved by their names, not by what they are in
/// the language of the format selector: a later version may put that in
/// better words, and it is not known here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// The best there is.
    #[default]
    Best,
    /// The best that has no more lines than this on its short side. The
    /// lines are within [`LINES`].
    UpTo(u32),
    /// Plays on the most devices.
    Compatible,
    /// Only the sound.
    Audio,
    /// A format selector in its own words, such as `bv*+ba/b`. Whether it is
    /// one is for the caller to check.
    Selector(String),
}

/// A speed limit that keeps its number while it is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// Whether it counts.
    pub on: bool,
    /// The speed in KB/s, within [`SPEED`].
    pub kbs: u32,
}

impl Limit {
    const fn off(kbs: u32) -> Self {
        Self { on: false, kbs }
    }

    /// The limit in bytes per second, if it is on. A KB has 1024.
    pub fn bytes_per_second(self) -> Option<u64> {
        self.on.then(|| u64::from(self.kbs) * 1024)
    }
}

/// How much a torrent uploads before it stops, compared with its size. The
/// number stays while it is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatioLimit {
    /// Whether it counts.
    pub on: bool,
    /// The ratio in tenths, within [`RATIO`]: with 10 as much is uploaded as
    /// was downloaded.
    pub tenths: u32,
}

impl RatioLimit {
    /// The ratio, if it counts.
    pub fn ratio(self) -> Option<f64> {
        self.on.then(|| f64::from(self.tenths) / 10.0)
    }
}

/// How long a torrent uploads before it stops. The number stays while it is
/// off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeLimit {
    /// Whether it counts.
    pub on: bool,
    /// The time, within [`SEED_MINUTES`].
    pub minutes: u32,
}

impl TimeLimit {
    /// The time, if it counts.
    pub fn time(self) -> Option<Duration> {
        self.on
            .then(|| Duration::from_secs(60 * u64::from(self.minutes)))
    }
}

/// Makes the types that have one entry for each setting, so that there is one
/// place to add a setting: its name, its variant with the type, its default.
macro_rules! settings {
    ($($(#[$doc:meta])+ $name:ident: $variant:ident($type:ty) = $default:expr;)+) => {
        /// Every setting with its value.
        #[derive(Clone, Debug, PartialEq, Eq, Serialize)]
        pub struct Values {
            $($(#[$doc])+ pub $name: $type,)+
        }

        impl Default for Values {
            fn default() -> Self {
                Self { $($name: $default,)+ }
            }
        }

        impl Values {
            /// The value of one setting, as the change to it.
            pub fn get(&self, field: Field) -> Change {
                match field {
                    $(Field::$variant => Change::$variant(self.$name.clone()),)+
                }
            }

            /// Makes a change and returns the one that takes it back.
            pub(crate) fn replace(&mut self, change: Change) -> Change {
                match change {
                    $(Change::$variant(new) => {
                        Change::$variant(std::mem::replace(&mut self.$name, new))
                    })+
                }
            }
        }

        /// Names a setting.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Field {
            $($(#[$doc])+ $variant,)+
        }

        impl Field {
            /// All of them, in the order in which they are saved.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The name in the saved settings, which is that of the field of
            /// [`Values`].
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => stringify!($name),)+ }
            }

            /// Reads a value of this setting from its JSON.
            pub(crate) fn read(self, json: &str) -> serde_json::Result<Change> {
                match self {
                    $(Self::$variant => serde_json::from_str(json).map(Change::$variant),)+
                }
            }
        }

        /// One setting with a new value.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum Change {
            $($(#[$doc])+ $variant($type),)+
        }

        impl Change {
            /// The setting that it changes.
            pub fn field(&self) -> Field {
                match self { $(Self::$variant(_) => Field::$variant,)+ }
            }
        }
    };
}

settings! {
    /// Which theme the app uses.
    theme: Theme(ThemeChoice) = ThemeChoice::System;
    /// How much room a download has in the list.
    density: Density(Density) = Density::Comfortable;
    /// No moving bar, no spinner, no fades.
    reduce_motion: ReduceMotion(bool) = false;
    /// What closing the main window does.
    on_close: OnClose(OnClose) = OnClose::KeepRunning;
    /// Tell the user when downloads finish or fail.
    notify: Notify(bool) = true;
    /// Offer to download a link that was copied.
    watch_clipboard: WatchClipboard(bool) = false;
    /// The download folder, a whole path. `None` is the system's Downloads
    /// folder, which the caller knows.
    save_to: SaveTo(Option<PathBuf>) = None;
    /// How many downloads run at the same time, within
    /// [`DOWNLOADS_AT_ONCE`].
    downloads_at_once: DownloadsAtOnce(u32) = 3;
    /// How many connections each download has, within [`CONNECTIONS`].
    connections: Connections(u32) = 8;
    /// What follows each download.
    when_done: WhenDone(WhenDone) = WhenDone::Nothing;
    /// What follows the last download.
    when_all_done: WhenAllDone(WhenAllDone) = WhenAllDone::Nothing;
    /// A command to run after each download, as it was typed. Nothing, or
    /// nothing but spaces, is no command. [`read_command`](crate::read_command)
    /// takes it apart, and one that it refuses can't be set.
    then_run: ThenRun(String) = String::new();
    /// The speed limit for all downloads together.
    limit_download: LimitDownload(Limit) = Limit::off(1024);
    /// The speed limit for all uploads together.
    limit_upload: LimitUpload(Limit) = Limit::off(256);
    /// For which links the user chooses the quality.
    ask_quality: AskQuality(AskQuality) = AskQuality::Always;
    /// The quality that is taken where nobody is asked.
    default_quality: DefaultQuality(Quality) = Quality::Best;
    /// The language of the subtitles to download, as a tag such as `en`.
    subtitles: Subtitles(Option<String>) = None;
    /// The ffmpeg to use, a whole path. `None` is the one that the app finds
    /// by itself.
    ffmpeg: Ffmpeg(Option<PathBuf>) = None;
    /// Download only at the times of the schedule.
    scheduled: Scheduled(bool) = false;
    /// The rows of the schedule. They stay while it is off.
    times: Times(Vec<Slot>) = Vec::new();
    /// The categories in their order, without "Other".
    categories: Categories(Vec<Category>) = categories::standard();
    /// The port to which the peers of torrents connect, within [`PORTS`].
    /// `None` until the first torrent: then one is chosen at random and kept.
    torrent_port: TorrentPort(Option<u16>) = None;
    /// A torrent stops uploading when this much was uploaded.
    seed_ratio: SeedRatio(RatioLimit) = RatioLimit { on: true, tenths: 10 };
    /// A torrent stops uploading after this time.
    seed_time: SeedTime(TimeLimit) = TimeLimit { on: false, minutes: 60 };
    /// How many peers of each torrent are sent data at the same time, within
    /// [`UPLOAD_SLOTS`].
    upload_slots: UploadSlots(u32) = 4;
    /// Find the peers of torrents without a tracker too, by the distributed
    /// hash table (DHT).
    find_peers: FindPeers(bool) = true;
    /// Look for a new version of the app now and then.
    check_updates: CheckUpdates(bool) = true;
}
