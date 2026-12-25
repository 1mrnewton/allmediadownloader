//! Which process is the app: the one that holds the operating system's lock
//! on a file. It ends with the process however the process ends, so a crash
//! leaves nothing to clean up. The file itself stays: deleting it would let
//! one process lock the old file while another locks a new one of the same
//! name.

use std::{
    fs::{File, OpenOptions, TryLockError},
    path::Path,
};

use crate::{Error, endpoint::io_error};

#[derive(Debug)]
pub(crate) struct Lock(File);

impl Lock {
    /// `None` when another process, or another listener of this one, has it.
    pub(crate) fn take(path: &Path) -> Result<Option<Self>, Error> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path).map_err(io_error("open the lock file"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(source)) => Err(io_error("lock the lock file")(source)),
        }
    }

    /// Whether an app holds the lock. Makes no file. An app that starts at
    /// this very moment may find the lock taken, and tries again.
    pub(crate) fn is_held(path: &Path) -> bool {
        let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                drop(Self(file));
                false
            }
            Err(e) => matches!(e, TryLockError::WouldBlock),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough on Unix: a child process being
        // started at this moment holds a copy of the handle until it runs its
        // own program, and the lock would live as long as that copy.
        let _ = self.0.unlock();
    }
}
