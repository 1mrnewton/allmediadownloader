//! What the pane shows, as plain data. Its owner fills it in; everything has
//! a value that says "not known".

use std::{collections::VecDeque, path::PathBuf, sync::Arc};

use gpui::SharedString;

use super::Tab;
use crate::{
    theme::SPEED_SAMPLES_GRAPH,
    ui::{Sample, Work},
};

/// What is selected in the list.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Details {
    #[default]
    Nothing,
    One(Box<Download>),
    Several(Several),
}

impl Details {
    /// The tabs that apply, in their order. There is always the first.
    pub(crate) fn tabs(&self) -> Vec<Tab> {
        let Self::One(download) = self else {
            return vec![Tab::Overview];
        };
        Tab::ALL
            .into_iter()
            .filter(|tab| match tab {
                Tab::Overview | Tab::Speed | Tab::Log => true,
                Tab::Files => !download.files.is_empty() || download.awaits_files,
                Tab::Peers | Tab::Trackers => download.torrent.is_some(),
            })
            .collect()
    }

    pub(super) fn download(&self) -> Option<&Download> {
        match self {
            Self::One(download) => Some(download),
            Self::Nothing | Self::Several(_) => None,
        }
    }

    /// Nothing has changed since `before` but that a second more is known of
    /// its speed.
    pub(crate) fn is_a_second_after(&self, before: &Self) -> bool {
        let (Self::One(now), Self::One(before)) = (self, before) else {
            return false;
        };
        let without_it = Download {
            speeds: before.speeds.clone(),
            average_speed: before.average_speed,
            ..Download::clone(now)
        };
        without_it == **before
    }

    /// There is an error to read about in the log.
    pub(super) fn has_error(&self) -> bool {
        self.download()
            .is_some_and(|it| it.log.iter().any(|line| line.is_error))
    }
}

/// One download.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Download {
    /// Tells one download from another. With a new one, the pane begins at
    /// the top again.
    pub(crate) id: u128,
    pub(crate) name: SharedString,
    pub(crate) state: State,
    /// The whole message of a download that failed or needs something from
    /// the user (§8.5). It is shown in those states only.
    pub(crate) message: Option<SharedString>,
    /// The same with all of a path that is shortened in it.
    pub(crate) whole_message: Option<SharedString>,
    pub(crate) connections: usize,
    /// Bytes on disk.
    pub(crate) done: u64,
    pub(crate) total: Option<u64>,
    /// Without the scheme and a leading `www.`.
    pub(crate) host: Option<SharedString>,
    pub(crate) folder: Option<PathBuf>,
    /// In Unix milliseconds.
    pub(crate) added: Option<i64>,
    /// Bytes per second.
    pub(crate) average_speed: Option<u64>,
    /// As the app writes it: "1080p MP4".
    pub(crate) format: Option<SharedString>,
    /// In seconds.
    pub(crate) time_left: Option<u64>,
    /// As it may be shown: without a login. Copying it is up to the owner.
    pub(crate) link: SharedString,
    /// The ranges of the file on disk, in any order. Without any, `done` is
    /// one range from the start of the file.
    pub(crate) ranges: Vec<DiskRange>,
    pub(crate) speeds: Speeds,
    /// Of a torrent or a media with several files. A download of one file has
    /// none, and no tab for them.
    pub(crate) files: Arc<Vec<File>>,
    /// It has files, and which ones is still to be said.
    pub(crate) awaits_files: bool,
    /// What only a torrent has.
    pub(crate) torrent: Option<Torrent>,
    /// The oldest line first. Lines have different heights, so all of them are
    /// laid out in each frame while the tab is open: the owner keeps some
    /// hundreds at most.
    pub(crate) log: Vec<LogLine>,
}

/// More than one download at once: only what they come to together.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Several {
    pub(crate) count: usize,
    /// One of them is transferring.
    pub(crate) live: bool,
    pub(crate) connections: usize,
    pub(crate) done: u64,
    /// `None` while the size of one of them is not known.
    pub(crate) total: Option<u64>,
    /// Bytes per second, all together, now.
    pub(crate) speed: u64,
    /// In seconds.
    pub(crate) time_left: Option<u64>,
}

/// What a download is doing (§8.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Queued,
    FindingMedia,
    GettingDetails,
    /// Choose quality or Choose files.
    Choosing,
    Downloading,
    Paused,
    Finishing,
    Done,
    Failed,
    Seeding,
    Checking,
    Scheduled,
    NeedsFfmpeg,
    NoNetwork,
    DiskFull,
}

impl State {
    /// Bytes are on their way, or are put together: the bar is live.
    pub(super) fn is_live(self) -> bool {
        matches!(self, Self::Downloading | Self::Finishing)
    }

    /// It works on something that has no size yet.
    pub(super) fn is_looking(self) -> bool {
        matches!(self, Self::FindingMedia | Self::GettingDetails)
    }

    /// All of it is on disk, and in its place.
    pub(super) fn is_complete(self) -> bool {
        matches!(self, Self::Done | Self::Seeding)
    }

    /// The user can or has to do something about it.
    pub(super) fn needs_action(self) -> bool {
        matches!(self, Self::NeedsFfmpeg | Self::NoNetwork | Self::DiskFull)
    }
}

/// A range of the file that is on disk, and the connection at its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiskRange {
    pub(crate) start: u64,
    /// Where the next byte goes: the first one that is not on disk.
    pub(crate) end: u64,
    /// Where the part ends that this connection is to fetch.
    pub(crate) until: u64,
    pub(crate) work: Work,
    /// Which connection it is, counted from 1. `None` when nobody works here.
    pub(crate) connection: Option<usize>,
    /// Bytes per second of this connection.
    pub(crate) speed: u64,
}

/// The speed over the last five minutes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Speeds {
    /// One a second, the newest last.
    samples: VecDeque<Sample>,
    /// When the newest was taken, in Unix milliseconds.
    pub(super) newest_at: i64,
    /// The limit in force, in bytes per second.
    pub(crate) limit: Option<u64>,
}

impl Speeds {
    /// Adds the sample of one second, which was taken `at` this time. What
    /// is older than five minutes is forgotten.
    pub(crate) fn push(&mut self, sample: Sample, at: i64) {
        self.samples.push_back(sample);
        while self.samples.len() > SPEED_SAMPLES_GRAPH {
            self.samples.pop_front();
        }
        self.newest_at = at;
    }

    pub(crate) fn samples(&self) -> &VecDeque<Sample> {
        &self.samples
    }

    /// Nothing was transferred in all of that time.
    pub(crate) fn is_flat(&self) -> bool {
        let nothing = Sample::default();
        self.samples.iter().all(|&sample| sample == nothing)
    }
}

/// A file of a torrent or of a media with several.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct File {
    pub(crate) name: SharedString,
    pub(crate) size: u64,
    pub(crate) done: u64,
    /// It is to be downloaded.
    pub(crate) ticked: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Torrent {
    /// Whether the rest of this is known.
    pub(crate) told: Told,
    /// The connected ones.
    pub(crate) peers: Vec<Peer>,
    pub(crate) trackers: Vec<Tracker>,
    /// What the DHT says. `None` when it is not asked for this torrent.
    pub(crate) dht: Option<Tracker>,
    /// How many of the connected peers were named by another one. `None` when
    /// they don't do that for this torrent.
    pub(crate) exchange: Option<usize>,
    /// Its peers may only be found by its trackers.
    pub(crate) is_private: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Told {
    #[default]
    All,
    /// It is being asked for. Until then nothing is said of it.
    NotYet,
    /// Nobody knows yet what is in the torrent.
    NoDetails,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Peer {
    pub(crate) address: SharedString,
    pub(crate) client: Option<SharedString>,
    /// How much of the torrent it has, from 0 to 1.
    pub(crate) progress: f32,
    pub(crate) down: u64,
    pub(crate) up: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tracker {
    pub(crate) address: SharedString,
    /// `None` before its first answer.
    pub(crate) status: Option<TrackerStatus>,
    /// Why it is of no use, in its own words or those of the system.
    pub(crate) message: Option<SharedString>,
    pub(crate) peers: Option<usize>,
    /// In seconds.
    pub(crate) next_check: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrackerStatus {
    Working,
    NotAnswering,
    Refused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LogLine {
    /// In Unix milliseconds. `None` when nobody knows when that was.
    pub(crate) at: Option<i64>,
    pub(crate) text: SharedString,
    pub(crate) is_error: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_that_does_not_apply_is_not_there() {
        use Tab::*;
        let tabs = |change: fn(&mut Download)| {
            let mut download = Download::default();
            change(&mut download);
            Details::One(Box::new(download)).tabs()
        };
        let file = || Arc::new(vec![File::default()]);
        assert_eq!(tabs(|_| {}), [Overview, Speed, Log]);
        // A torrent whose files are not known yet has none to show.
        let bare = tabs(|download| download.torrent = Some(Torrent::default()));
        assert_eq!(bare, [Overview, Speed, Peers, Trackers, Log]);
        // They have their place from the start.
        let asked = tabs(|download| download.awaits_files = true);
        assert_eq!(asked, [Overview, Speed, Files, Log]);
        assert_eq!(Details::Nothing.tabs(), [Overview]);
        assert_eq!(Details::Several(Several::default()).tabs(), [Overview]);

        let mut media = Download {
            files: file(),
            ..Download::default()
        };
        let of = |download: &Download| Details::One(Box::new(download.clone())).tabs();
        assert_eq!(of(&media), [Overview, Speed, Files, Log]);
        media.torrent = Some(Torrent::default());
        assert_eq!(of(&media), Tab::ALL);
    }

    #[test]
    fn the_samples_are_those_of_five_minutes() {
        let mut speeds = Speeds::default();
        for second in 0..1000 {
            let sample = Sample {
                down: second,
                up: 0,
            };
            speeds.push(sample, second as i64 * 1000);
        }
        assert_eq!(speeds.samples().len(), SPEED_SAMPLES_GRAPH);
        assert_eq!(speeds.samples()[0].down, 1000 - SPEED_SAMPLES_GRAPH as u64);
        assert_eq!(speeds.newest_at, 999_000);
    }
}
