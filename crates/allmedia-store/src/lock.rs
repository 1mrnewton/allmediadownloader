//! One store per database. Two of them working from one job list would
//! download the same jobs into the same files.
//!
//! Between processes the operating system's lock on an empty file beside the
//! database decides. It ends with the process however the process ends, so a
//! crash leaves nothing to clean up. The file itself stays: deleting it would
//! let one process lock the old file while another locks a new one of the
//! same name.
//!
//! Inside one process a list of open databases decides, for two reasons:
//! some systems let a process lock a file it has locked already, and a store
//! that is just being closed is worth a short wait. A core that is stopped
//! says so a moment before it lets go of its store, and starting the next one
//! right then must work. Another process gets no such wait.

use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use crate::StoreError;

/// How long an open waits for this same process to finish closing the file.
const CLOSING_GRACE: Duration = Duration::from_secs(2);

/// Lock files this process holds or is about to take.
static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
static RELEASED: Condvar = Condvar::new();

/// Held for as long as the database may be used.
#[derive(Debug)]
pub(crate) struct DbLock {
    file: File,
    /// Dropped after [`Drop::drop`] has unlocked the file, so whoever waits
    /// for it finds the file free.
    _claim: Claim,
}

impl DbLock {
    /// Takes the lock for the database at `db`, whose folder must exist.
    pub(crate) fn take(db: &Path) -> Result<Self, StoreError> {
        let in_use = || StoreError::InUse { path: db.into() };
        let path = lock_path(db);
        let claim = Claim::take(&path).ok_or_else(in_use)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| {
                StoreError::Io(format!(
                    "couldn't create the lock file {}: {e}",
                    path.display()
                ))
            })?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                file,
                _claim: claim,
            }),
            Err(TryLockError::WouldBlock) => Err(in_use()),
            Err(TryLockError::Error(e)) => Err(StoreError::Io(format!(
                "couldn't lock {}: {e}",
                path.display()
            ))),
        }
    }
}

impl Drop for DbLock {
    fn drop(&mut self) {
        // Closing the file is not enough on Unix: a child process being
        // started at this moment holds a copy of the handle until it runs its
        // own program, and the lock would live as long as that copy.
        let _ = self.file.unlock();
    }
}

/// This process's entry in [`HELD`].
#[derive(Debug)]
struct Claim(PathBuf);

impl Claim {
    fn take(path: &Path) -> Option<Self> {
        let (mut held, _) = RELEASED
            .wait_timeout_while(held(), CLOSING_GRACE, |held| held.contains(path))
            .unwrap_or_else(PoisonError::into_inner);
        held.insert(path.to_owned()).then(|| Self(path.to_owned()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        held().remove(&self.0);
        RELEASED.notify_all();
    }
}

fn held() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `<database>.lock`, in one spelling for every way to write the path. A
/// link to a database is followed, so that the link and the file it points at
/// share one lock.
fn lock_path(db: &Path) -> PathBuf {
    let real = db.canonicalize().or_else(|e| {
        // Not created yet, but its folder is there.
        let name = db.file_name().ok_or(e)?;
        let dir = match db.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        Ok::<_, std::io::Error>(dir.canonicalize()?.join(name))
    });
    let mut path = real.unwrap_or_else(|_| db.to_owned()).into_os_string();
    path.push(".lock");
    path.into()
}
