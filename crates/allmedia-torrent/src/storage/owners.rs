//! Whose the files are that a storage finds at the places of its own.

use std::fmt;
use std::fs::{File, Metadata};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::Error;
use super::saved::Stamp;

/// What a torrent has to do with what is at the place of one of its files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Owner {
    /// The torrent has made it, and writes to it.
    Torrent,
    /// It is the right file, and somebody else's. It is read, and never
    /// written to: what a peer sends for it is there already.
    User,
    /// Nobody knows of a file there. If there is one, it is somebody else's:
    /// what is right in it is read, and nothing is written to it. The storage
    /// makes the file itself, or it gives [`Error::InTheWay`].
    #[default]
    Unknown,
}

/// Whose the files of a torrent are, for [`DiskStorage::open_among`](super::DiskStorage::open_among).
pub struct Owners {
    files: Vec<Owner>,
    made: Box<dyn Fn(usize) + Send + Sync>,
}

impl Owners {
    /// One for each file of the torrent, in its order. Those after the last
    /// are [`Owner::Unknown`].
    ///
    /// `made` is told of each file that the storage makes, by its number,
    /// before the first byte is written to it. From then on it is the
    /// torrent's. Whoever keeps that knows after a crash which files are. It
    /// is called on the thread that writes, and others wait meanwhile.
    pub fn new(
        files: impl IntoIterator<Item = Owner>,
        made: impl Fn(usize) + Send + Sync + 'static,
    ) -> Self {
        Self {
            files: files.into_iter().collect(),
            made: Box::new(made),
        }
    }
}

impl fmt::Debug for Owners {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Owners").field(&self.files).finish()
    }
}

/// How a file was when the storage last had to do with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Left {
    stamp: Stamp,
    id: Option<u64>,
}

impl Left {
    fn of(found: Metadata) -> Self {
        Self {
            id: id(&found),
            stamp: Stamp::of(Some(found)),
        }
    }
}

/// Tells two files on one disk apart, where the system says enough.
fn id(found: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::ino(found));
    #[cfg(not(unix))]
    {
        let _ = found;
        None
    }
}

/// The owners while a storage is open, and how the files were left.
#[derive(Debug)]
pub(super) struct Watch {
    owners: Owners,
    files: Mutex<Vec<(Owner, Option<Left>)>>,
}

impl Watch {
    /// `found` is what is there of each file.
    pub(super) fn new(owners: Owners, found: Vec<Option<Metadata>>) -> Self {
        let owner = |file: usize| owners.files.get(file).copied().unwrap_or_default();
        let files = found.into_iter().enumerate();
        let files = files.map(|(file, found)| match found {
            Some(found) => (owner(file), Some(Left::of(found))),
            // What comes there now is not what was there.
            None => (Owner::Unknown, None),
        });
        Self {
            files: Mutex::new(files.collect()),
            owners,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<(Owner, Option<Left>)>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn owner(&self, file: usize) -> Owner {
        self.lock()[file].0
    }

    /// The storage has just made this file.
    pub(super) fn note_made(&self, file: usize, made: &File) {
        (self.owners.made)(file);
        self.lock()[file].0 = Owner::Torrent;
        self.note_written(file, made);
    }

    /// The storage has just written to this file.
    pub(super) fn note_written(&self, file: usize, written: &File) {
        // Looked at under the lock: the last to come here sees what all have
        // written.
        let mut files = self.lock();
        files[file].1 = written.metadata().ok().map(Left::of);
    }

    /// Fails if this file, which was opened to be written to, is another than
    /// the one that the storage has left there. Nobody may be writing to it.
    ///
    /// The time alone says little: a disk in the network can set it later.
    pub(super) fn look(&self, file: usize, opened: &File, path: &Path) -> Result<(), Error> {
        let found = opened.metadata().map_err(|error| Error::io(path, error))?;
        let (length, now) = (found.len(), Left::of(found));
        let Some(left) = self.lock()[file].1 else {
            return Ok(());
        };
        let is_same = now.id == left.id && left.stamp.length() == Some(length);
        if now.stamp != left.stamp && !is_same {
            return Err(Error::InTheWay(path.to_owned()));
        }
        Ok(())
    }

    /// What to save about this file, where the disk says `now`: if somebody
    /// else has changed it, then only that it is there.
    pub(super) fn stamp(&self, file: usize, now: Stamp) -> Stamp {
        let (owner, left) = self.lock()[file];
        let is_left = match left {
            _ if owner == Owner::Unknown || now == Stamp::Absent => true,
            // The time is brought up to date when a file is closed, so here
            // it is later than that of the last byte.
            Some(left) if cfg!(windows) => left.stamp.length() == now.length(),
            Some(left) => left.stamp == now,
            None => true,
        };
        if is_left { now } else { Stamp::Timeless }
    }
}
