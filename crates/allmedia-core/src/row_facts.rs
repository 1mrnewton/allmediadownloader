//! What a list of downloads shows beside the downloads themselves.
//!
//! - `pictures`: the small picture of each, as a file on this machine
//! - `disks`: how much room there is where they go, and whether that is enough
//! - `network`: whether there is one
//!
//! What is here knows no job but by its id, asks nobody for the time and
//! writes nothing to the database. The actor owns it, looks after it on its
//! progress tick and tells the UIs what has changed: see `actor::row_facts`.

mod disks;
mod network;
mod pictures;

use std::{path::Path, sync::Arc, time::Duration};

use allmedia_net::Net;
use allmedia_thumbs::Thumb;
use tokio::task::JoinSet;

pub use disks::{DiskLook, DiskSpace, LookAtDisk};
pub(crate) use disks::{Disks, Place, SPARE, Written, is_news, to_store};
pub(crate) use network::{Miss, Network, Seen, ask, is_same_host};
pub(crate) use pictures::{Fetched, Pictures, picture_failure, picture_request};

use crate::CoreConfig;

/// What is true for the downloads as a whole ([`crate::CoreHandle::conditions`]).
///
/// Built outside this crate only through [`Default`]: more can be known later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Conditions {
    /// There is no network: several servers of different sites could not be
    /// reached one after the other, and none has answered since. One dead
    /// server is never that.
    ///
    /// Nothing starts meanwhile. Downloads that fail for this reason are
    /// marked ([`crate::JobDetails::waits_for_network`]). Now and then a
    /// server that one of the waiting jobs needs is asked whether it is there,
    /// and when anything has answered, they all go on by themselves.
    pub no_network: bool,
    /// The disks the downloads go to. First the one of the folder for new
    /// downloads, once it is known: see [`DiskSpace::is_for_new`]. A disk that
    /// doesn't answer is as it was told last, or missing.
    pub disks: Vec<DiskSpace>,
    /// The port of the settings could not be had when the first torrent ran,
    /// and another took its place until the core stops.
    pub taken_port: Option<TakenPort>,
}

/// A port for torrents that somebody else has ([`Conditions::taken_port`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TakenPort {
    /// What the settings said ([`crate::settings::Values::torrent_port`]).
    pub wanted: u16,
    /// Where peers can connect instead.
    pub used: u16,
    /// Another program has it. If not, the system does not let it go.
    pub is_in_use: bool,
}

impl Conditions {
    /// The disk that `folder` is on, if the folder is one of those that count
    /// ([`DiskSpace::folders`]).
    pub fn disk_of(&self, folder: &Path) -> Option<&DiskSpace> {
        let is_on = |disk: &&DiskSpace| disk.folders.iter().any(|f| f == folder);
        self.disks.iter().find(is_on)
    }
}

/// How the core looks at what is around it ([`crate::CoreConfig::watch`]). An
/// app leaves this as it is: it is for tests, which can't fill a disk, and
/// have no time.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Watch {
    /// How to look at a disk.
    pub disk: LookAtDisk,
    /// How often the disks are looked at. They are also looked at right after
    /// a download has ended or a folder has changed, but not ten times as
    /// often as this.
    pub disk_every: Duration,
    /// The pause before the first look for the network after it has gone. It
    /// doubles with each look.
    pub network_first_pause: Duration,
    /// The longest pause between two looks for the network.
    pub network_longest_pause: Duration,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            disk: LookAtDisk::default(),
            disk_every: disks::LOOK_EVERY,
            network_first_pause: network::FIRST_PAUSE,
            network_longest_pause: network::LONGEST_PAUSE,
        }
    }
}

/// All of it, for one core.
#[derive(Debug)]
pub(crate) struct RowFacts {
    pub(crate) pictures: Pictures,
    pub(crate) disks: Disks,
    pub(crate) network: Network,
    /// Asks the server that [`Network::whom_to_ask`] names, and tells what
    /// came of it. At most one is in here.
    pub(crate) look: JoinSet<(String, Seen)>,
    pub(crate) net: Net,
    /// As the UIs were told.
    pub(crate) conditions: Arc<Conditions>,
}

impl RowFacts {
    /// Waits for the disk while it reads which pictures there are.
    pub(crate) fn new(config: &CoreConfig, net: &Net) -> Self {
        let watch = &config.watch;
        Self {
            pictures: Pictures::open(config, net),
            disks: Disks::new(watch.disk.clone(), watch.disk_every),
            network: Network::new(
                config.wait_for_network,
                watch.network_first_pause,
                watch.network_longest_pause,
            ),
            look: JoinSet::new(),
            net: net.clone(),
            conditions: Arc::default(),
        }
    }
}

/// What of it is about one job. None of this is saved: it is found out again
/// at every start.
#[derive(Debug, Default)]
pub(crate) struct OfJob {
    pub(crate) picture: Option<Thumb>,
    /// See [`crate::JobDetails::has_room`].
    pub(crate) has_room: bool,
    /// It has just failed because there is no network, and is to wait for it.
    pub(crate) is_to_wait: bool,
    /// It was sent on because the network is back, and its server has not said
    /// anything yet. See [`Miss::is_doubtful`].
    pub(crate) was_sent_on: bool,
    /// [`Net::answers`] when its run began.
    pub(crate) answers_before: u64,
    /// The bytes that were there when its run began.
    begun_at: u64,
    /// The bytes that were there when somebody looked last.
    seen: u64,
}

impl OfJob {
    /// Its download begins, with so many bytes from earlier.
    pub(crate) fn begins(&mut self, downloaded: u64) {
        self.begun_at = downloaded;
        self.seen = downloaded;
    }

    /// Notes how far the download has come. Returns whether bytes have come in
    /// since the last look.
    pub(crate) fn has_grown(&mut self, downloaded: u64) -> bool {
        let before = std::mem::replace(&mut self.seen, downloaded);
        // It can take a moment until what was there from earlier is counted.
        let is_from_earlier = before == 0 && downloaded == self.begun_at;
        downloaded > before && !is_from_earlier
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bytes_that_come_in_count() {
        let mut job = OfJob::default();
        job.begins(70);
        let grown = [0, 0, 70, 70, 71, 71, 100, 0, 30].map(|bytes| job.has_grown(bytes));
        let new = [false, false, false, false, true, false, true, false, true];
        assert_eq!(grown, new);
        job.begins(0);
        assert!(!job.has_grown(0));
        assert!(job.has_grown(1));
        // All of it at once.
        job.begins(5);
        assert!(job.has_grown(6));
    }
}
