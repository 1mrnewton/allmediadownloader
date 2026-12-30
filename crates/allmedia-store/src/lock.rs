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
//! that is just being closed is worth a wait. Closing writes what is still in
//! the log to the database and syncs the disk, which can take seconds on a
//! busy machine. So a store says when it begins to close, and an open waits
//! for as long as that takes. One that is in use, and has not said so, gets
//! only a moment: its owner may be about to let go of it. Another process
//! gets no wait at all.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{StoreError, private::for_owner_only};

/// How long an open waits for a store of this same process that is in use
/// and has not begun to close.
const GRACE: Duration = Duration::from_secs(2);

/// How long an open waits for one that is closing. Only there so that a disk
/// that never answers doesn't hang whoever opens the database next.
const CLOSING_LIMIT: Duration = Duration::from_secs(60);

/// Lock files this process holds or is about to take.
static HELD: Mutex<Held> = Mutex::new(None);
static RELEASED: Condvar = Condvar::new();

/// `None` until the first store is opened.
type Held = Option<HashMap<PathBuf, Closing>>;

/// Whether the holder of a lock has begun to let go of it. Belongs to that
/// one holder: saying it late says nothing about whoever has the file next.
#[derive(Debug, Clone, Default)]
pub(crate) struct Closing(Arc<AtomicBool>);

impl Closing {
    /// From now on an open waits until the file is free.
    pub(crate) fn begin(&self) {
        // Under the lock, so that nobody looks at it just before and then
        // sleeps through the news.
        let _held = held();
        self.0.store(true, Ordering::SeqCst);
        RELEASED.notify_all();
    }

    fn has_begun(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Held for as long as the database may be used.
#[derive(Debug)]
pub(crate) struct DbLock {
    file: File,
    /// Dropped after [`Drop::drop`] has unlocked the file, so whoever waits
    /// for it finds the file free.
    claim: Claim,
}

impl DbLock {
    /// Takes the lock for the database at `db`, whose folder must exist.
    pub(crate) fn take(db: &Path) -> Result<Self, StoreError> {
        Self::take_within(db, GRACE)
    }

    /// `grace`: how long to wait for a store in this process that is in use.
    fn take_within(db: &Path, grace: Duration) -> Result<Self, StoreError> {
        let in_use = || StoreError::InUse { path: db.into() };
        let path = lock_path(db);
        let claim = Claim::take(&path, grace).ok_or_else(in_use)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let file = for_owner_only(&mut options).open(&path).map_err(|e| {
            StoreError::Io(format!(
                "couldn't create the lock file {}: {e}",
                path.display()
            ))
        })?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file, claim }),
            Err(TryLockError::WouldBlock) => Err(in_use()),
            Err(TryLockError::Error(e)) => Err(StoreError::Io(format!(
                "couldn't lock {}: {e}",
                path.display()
            ))),
        }
    }

    /// For saying that this lock is about to go.
    pub(crate) fn closing(&self) -> Closing {
        self.claim.closing.clone()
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
struct Claim {
    path: PathBuf,
    closing: Closing,
}

impl Claim {
    fn take(path: &Path, grace: Duration) -> Option<Self> {
        let asked = Instant::now();
        let mut held = held();
        loop {
            let holders = held.get_or_insert_default();
            let Some(holder) = holders.get(path) else {
                let closing = Closing::default();
                holders.insert(path.to_owned(), closing.clone());
                return Some(Self {
                    path: path.to_owned(),
                    closing,
                });
            };
            let limit = if holder.has_begun() {
                CLOSING_LIMIT
            } else {
                grace
            };
            let left = limit.checked_sub(asked.elapsed())?;
            held = RELEASED
                .wait_timeout(held, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(holders) = held().as_mut() {
            holders.remove(&self.path);
        }
        RELEASED.notify_all();
    }
}

fn held() -> MutexGuard<'static, Held> {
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{env, fs, process, sync::mpsc, thread};

    use super::*;

    /// Longer than any test may take: a wait for this never ends in one.
    const FOR_EVER: Duration = Duration::from_secs(60 * 60);

    /// The path of a database in an empty folder, removed when dropped.
    struct TempDb(PathBuf);

    impl TempDb {
        fn new(name: &str) -> Self {
            let dir = env::temp_dir().join(format!("allmedia-lock-{name}-{}", process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir.join("amd.sqlite3"))
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    #[track_caller]
    fn assert_in_use(result: Result<DbLock, StoreError>) {
        assert!(
            matches!(result, Err(StoreError::InUse { .. })),
            "{result:?}"
        );
    }

    /// Lets go of `first` while another thread asks for the lock with this
    /// grace, and returns what that one got.
    fn let_go_of(first: DbLock, db: &TempDb, grace: Duration) -> Result<DbLock, StoreError> {
        let (asking, asked) = mpsc::channel();
        let path = db.0.clone();
        let next = thread::spawn(move || {
            asking.send(()).unwrap();
            DbLock::take_within(&path, grace)
        });
        asked.recv().unwrap();
        // So that the other one is most likely waiting by now. If it isn't,
        // it finds the lock free, and the test holds as well.
        thread::sleep(Duration::from_millis(100));
        drop(first);
        next.join().unwrap()
    }

    #[test]
    fn a_lock_that_is_let_go_within_the_grace_is_waited_for() {
        let db = TempDb::new("grace");
        let first = DbLock::take(&db.0).unwrap();
        let_go_of(first, &db, FOR_EVER).unwrap();
    }

    #[test]
    fn one_that_is_closing_is_waited_for_when_the_grace_is_over() {
        let db = TempDb::new("closing");
        let first = DbLock::take(&db.0).unwrap();
        assert_in_use(DbLock::take_within(&db.0, Duration::ZERO));
        first.closing().begin();
        let_go_of(first, &db, Duration::ZERO).unwrap();
    }

    #[test]
    fn closing_is_said_of_one_holder_and_not_of_the_next() {
        let db = TempDb::new("next");
        let first = DbLock::take(&db.0).unwrap();
        let closing = first.closing();
        closing.begin();
        drop(first);
        let _next = DbLock::take(&db.0).unwrap();
        closing.begin();
        assert_in_use(DbLock::take_within(&db.0, Duration::ZERO));
    }

    #[test]
    fn a_lock_from_outside_this_process_is_not_waited_for() {
        let db = TempDb::new("outside");
        // A handle this module knows nothing about, like one of another
        // process.
        let other = File::create(lock_path(&db.0)).unwrap();
        other.lock().unwrap();
        // With this grace, that there is an answer says it all.
        assert_in_use(DbLock::take_within(&db.0, FOR_EVER));
        other.unlock().unwrap();
        DbLock::take(&db.0).unwrap();
    }
}
