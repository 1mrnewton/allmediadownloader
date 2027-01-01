//! What the one who started a download holds of it: progress, resume state,
//! and the two ways to stop.

use std::{
    io,
    sync::{Arc, atomic::Ordering},
};

use tokio::task::JoinHandle;

#[cfg(doc)]
use super::DownloadOptions;
use super::{
    Outcome, ResumeState,
    shared::{Shared, Signal, UNKNOWN},
};
use crate::{EngineError, Progress, RangeProgress, SegmentTable};

/// Control and status for a running download.
#[derive(Debug)]
pub struct DownloadHandle {
    pub(super) shared: Arc<Shared>,
    pub(super) task: JoinHandle<Result<Outcome, EngineError>>,
}

impl DownloadHandle {
    /// A cloneable remote for this download: progress, pause and resume
    /// state, usable while another task awaits [`DownloadHandle::wait`].
    pub fn control(&self) -> DownloadControl {
        DownloadControl {
            shared: self.shared.clone(),
        }
    }

    pub fn progress(&self) -> Progress {
        self.control().progress()
    }

    /// See [`DownloadControl::resume_state`].
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// See [`DownloadControl::pause`].
    pub fn pause(&self) {
        self.control().pause();
    }

    /// See [`DownloadControl::cancel`].
    pub fn cancel(&self) {
        self.control().cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Waits for the download to finish, pause or fail.
    pub async fn wait(self) -> Result<Outcome, EngineError> {
        self.task
            .await
            .map_err(|e| EngineError::Io(io::Error::other(e)))?
    }
}

/// Progress and pause for a running download, without owning it.
#[derive(Debug, Clone)]
pub struct DownloadControl {
    shared: Arc<Shared>,
}

impl DownloadControl {
    pub fn progress(&self) -> Progress {
        let total = self.shared.total.load(Ordering::Relaxed);
        Progress {
            downloaded: self.shared.downloaded.load(Ordering::Relaxed),
            total: (total != UNKNOWN).then_some(total),
            connections: self.shared.traffic.receiving(),
        }
    }

    /// The current resume state, for saving periodically while the download
    /// runs (so a crash loses at most a few seconds). `None` until the probe
    /// is done, or if the server doesn't support ranges.
    ///
    /// It holds what is on the disk itself, which can be a little less than
    /// [`progress`](Self::progress) counts
    /// ([`DownloadOptions::sync_every`]). When the download has stopped it
    /// has everything, unless the disk went away, failed or was full: then
    /// it has what the last sync that worked has brought there.
    ///
    /// A disk that is only slow costs nothing. If the last sync isn't done a
    /// few seconds after the download was told to stop, the state has
    /// everything that was written, for those who can't wait any longer
    /// ([`awaits_disk`](Self::awaits_disk)). Should that sync fail after
    /// all, the state has what was synced before.
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// The byte ranges of the file, how far each is, and where data is coming
    /// in. In the order in which they were made, not by their place in the
    /// file. `None` when there is no [`resume_state`](Self::resume_state).
    ///
    /// They count what was written, also what is not in the resume state yet.
    /// What they hold together can be a little ahead of what
    /// [`progress`](Self::progress) counts at the same moment.
    pub fn ranges(&self) -> Option<Vec<RangeProgress>> {
        self.shared.table().as_ref().map(SegmentTable::ranges)
    }

    /// The download was told to stop, and only a slow disk keeps it from
    /// ending. [`resume_state`](Self::resume_state) has everything that was
    /// written by now. A program that has to quit can do so: the system goes
    /// on bringing it to the disk.
    pub fn awaits_disk(&self) -> bool {
        self.shared.synced.is_trusted()
    }

    /// Asks every connection to stop after flushing what it has. The download
    /// then ends with [`Outcome::Paused`], as soon as the disk has taken
    /// everything. A disk that takes longer than a minute is not waited for.
    pub fn pause(&self) {
        self.shared.tell(Signal::Pause);
    }

    /// Stops the download, and nothing of it has to be kept: for one that is
    /// removed. Also ends the wait of one that was paused and still has to
    /// save something.
    ///
    /// The download then ends with [`Outcome::Paused`]`(None)` without waiting
    /// for the disk. It starts no last sync, doesn't write what it has
    /// received, and closes its partial file. What is at
    /// [`DownloadOptions::part_path`] stays there, with anything in it, and is
    /// the caller's to delete. A partial file that the download had to make
    /// beside that one it deletes itself, once it has begun to write there. One
    /// that an earlier run has made ([`ResumeState::partial`]) can still be
    /// there after a cancel that came before that. So can one that is complete
    /// but couldn't be given its name, unless it is empty.
    ///
    /// One thing can't be called back: what the system is in the middle of, be
    /// it a write, a sync, or a look at the file as the download begins. It has
    /// the file open until it is done, which on a disk on the network can keep
    /// the folder from being deleted.
    ///
    /// The file is locked for that long too. So a new download at the same path
    /// can end with [`EngineError::PartialInUse`] for a moment after this one
    /// has ended, and on a slow disk for longer. Begin it at another path, or
    /// try again a little later. A [`pause`](Self::pause) gives the lock back
    /// before it ends.
    ///
    /// Of what a download does with the disk as it begins, only making the
    /// partial file is waited for: made later, it could bring back a folder
    /// that is deleted by then.
    ///
    /// If the download was complete and just getting its name, it ends with
    /// [`Outcome::Completed`] all the same.
    pub fn cancel(&self) {
        self.shared.tell(Signal::Cancel);
    }
}
