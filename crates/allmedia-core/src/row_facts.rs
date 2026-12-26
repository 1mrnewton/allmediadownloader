//! What a list of downloads shows beside the downloads themselves.
//!
//! - `pictures`: the small picture of each, as a file on this machine
//! - `disks`: how much room there is where they go, and whether that is enough
//!
//! What is here knows no job but by its id, asks nobody for the time and
//! writes nothing to the database. The actor owns it, looks after it on its
//! progress tick and tells the UIs what has changed: see `actor::row_facts`.

mod disks;
mod pictures;

use std::{path::Path, sync::Arc, time::Duration};

use allmedia_net::Net;
use allmedia_thumbs::Thumb;

pub use disks::{DiskLook, DiskSpace, LookAtDisk};
pub(crate) use disks::{Disks, Place, SPARE, Written, is_news, to_store};
pub(crate) use pictures::{Fetched, Pictures, picture_failure, picture_request};

use crate::CoreConfig;

/// What is true for the downloads as a whole ([`crate::CoreHandle::conditions`]).
///
/// Built outside this crate only through [`Default`]: more can be known later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Conditions {
    /// The disks the downloads go to. First the one of the folder for new
    /// downloads, once it is known: see [`DiskSpace::is_for_new`]. A disk that
    /// doesn't answer is as it was told last, or missing.
    pub disks: Vec<DiskSpace>,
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
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            disk: LookAtDisk::default(),
            disk_every: disks::LOOK_EVERY,
        }
    }
}

/// All of it, for one core.
#[derive(Debug)]
pub(crate) struct RowFacts {
    pub(crate) pictures: Pictures,
    pub(crate) disks: Disks,
    /// As the UIs were told.
    pub(crate) conditions: Arc<Conditions>,
}

impl RowFacts {
    /// Waits for the disk while it reads which pictures there are.
    pub(crate) fn new(config: &CoreConfig, net: &Net) -> Self {
        Self {
            pictures: Pictures::open(config, net),
            disks: Disks::new(config.watch.disk.clone(), config.watch.disk_every),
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
}
