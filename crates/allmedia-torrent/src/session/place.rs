//! The storages a session can work with.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::peer::Bitfield;
use crate::storage::{CheckProgress, DiskStorage, Error, MemoryStorage, Storage};

/// Where the pieces of a torrent are kept: any [`Storage`].
///
/// A [`DiskStorage`] can do more than others. It saves what it knows about
/// the files, so that a restart need not read all of them, and it is told to
/// flush them when the torrent is complete and when it stops.
#[derive(Debug, Clone)]
pub struct TorrentStorage(Kind);

#[derive(Debug, Clone)]
enum Kind {
    Disk(Arc<DiskStorage>),
    Other(Arc<dyn Storage>),
}

impl TorrentStorage {
    pub(super) fn get(&self) -> &dyn Storage {
        match &self.0 {
            Kind::Disk(disk) => &**disk,
            Kind::Other(other) => &**other,
        }
    }

    /// Finds out which pieces are there, with the help of a state that
    /// [`save`](Self::save) gave.
    pub(super) fn resume(
        &self,
        saved: &[u8],
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        match &self.0 {
            Kind::Disk(disk) => disk.resume(saved, progress, cancel),
            Kind::Other(other) => other.check(progress, cancel),
        }
    }

    /// What is known about the files; nothing if the storage cannot say.
    pub(super) fn save(&self) -> Result<Vec<u8>, Error> {
        match &self.0 {
            Kind::Disk(disk) => disk.save_state(),
            Kind::Other(_) => Ok(Vec::new()),
        }
    }

    /// Puts on the disk what the system still has in memory.
    pub(super) fn sync(&self) -> Result<(), Error> {
        match &self.0 {
            Kind::Disk(disk) => disk.sync(),
            Kind::Other(_) => Ok(()),
        }
    }
}

impl From<DiskStorage> for TorrentStorage {
    fn from(disk: DiskStorage) -> Self {
        Arc::new(disk).into()
    }
}

impl From<Arc<DiskStorage>> for TorrentStorage {
    fn from(disk: Arc<DiskStorage>) -> Self {
        Self(Kind::Disk(disk))
    }
}

impl From<Arc<MemoryStorage>> for TorrentStorage {
    fn from(memory: Arc<MemoryStorage>) -> Self {
        Self(Kind::Other(memory))
    }
}

impl From<Arc<dyn Storage>> for TorrentStorage {
    fn from(storage: Arc<dyn Storage>) -> Self {
        Self(Kind::Other(storage))
    }
}
