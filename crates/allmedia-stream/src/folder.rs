//! The folder of a fetch: taking it, and giving it back.
//!
//! One fetch at a time writes into a folder. It holds a [`FolderLock`], a
//! system lock on a file in there, until its last disk work has ended.
//!
//! A fetch that gives the folder back with nothing in it worth keeping also
//! takes back what it made: the state file, the lock file and the folders
//! that were not there before. That is part of dropping the lock, so it
//! holds however the fetch ended: with an error, cancelled, or dropped in
//! the middle.
//!
//! File work on the blocking pool goes on when the task that asked for it is
//! dropped. So nothing here is left to a caller that may be gone. The work
//! itself returns the lock, and a lock nobody receives is given back on the
//! thread that took it.

use std::{
    fs::{self, File, TryLockError},
    io, mem,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{Cancel, StreamError, parts, state};

/// The lock file's name inside the folder. The file is empty: [`is_at`]
/// relies on nothing ever being written to it.
const LOCK_FILE: &str = "stream.lock";

/// How often a fetch looks whether the folder is free.
const LOOK_AGAIN: Duration = Duration::from_millis(20);

/// How many times in a row the folder may be gone while it is taken. Another
/// fetch that takes its folder back causes that once. What is still so after
/// this many looks, half a second, has another reason.
const MOST_VANISHED: u32 = 25;

/// The right to write into a folder, held by one fetch at a time across all
/// processes. Clones share it; it is given back when the last is gone, and
/// by the system when the process ends, however it ends.
#[derive(Debug, Clone)]
pub(crate) struct FolderLock {
    _held: Arc<Held>,
}

#[derive(Debug)]
struct Held {
    folder: PathBuf,
    /// Locked for as long as it is open.
    _file: File,
    // After the file: a folder with an open file in it cannot be removed
    // everywhere.
    _made: Made,
}

impl Drop for Held {
    fn drop(&mut self) {
        // While the lock is held, so nobody else can be writing the state.
        // A fetch that waits for the lock finds out that its file is gone,
        // and starts over: see `is_at`.
        if parts::remove_if_empty(&self.folder) && state::remove_if_empty(&self.folder) {
            let _ = fs::remove_file(self.folder.join(LOCK_FILE));
        }
    }
}

/// The folders a fetch created, the outermost first. The empty ones are
/// removed again when this is dropped.
///
/// Of two fetches that start on a missing folder in the same instant, one
/// may create it and the other lock it. If the first then gives up and the
/// second brings nothing either, the empty folder stays: neither can tell it
/// from one the caller made.
#[derive(Debug, Default)]
struct Made(Vec<PathBuf>);

impl Drop for Made {
    fn drop(&mut self) {
        // Up to the first one that is in use.
        while let Some(folder) = self.0.pop()
            && fs::remove_dir(folder).is_ok()
        {}
    }
}

impl Made {
    /// Creates `folder` and what is missing above it, like
    /// [`fs::create_dir_all`], and remembers what was missing.
    fn create(&mut self, folder: &Path) -> io::Result<()> {
        // The parent of a plain name: the folder the process runs in.
        if folder.as_os_str().is_empty() {
            return Ok(());
        }
        match self.create_one(folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.create(folder.parent().ok_or(error)?)?;
                self.create_one(folder)
            }
            created => created,
        }
    }

    fn create_one(&mut self, folder: &Path) -> io::Result<()> {
        match fs::create_dir(folder) {
            Ok(()) => {
                self.0.push(folder.to_owned());
                Ok(())
            }
            Err(_) if folder.is_dir() => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// How one attempt to take a folder ended.
#[derive(Debug)]
enum Attempt {
    Taken(FolderLock),
    /// Another fetch has it.
    Busy(Made),
    /// Another fetch took the folder or its lock file back at this moment.
    Vanished(Made, io::Error),
}

impl FolderLock {
    /// Creates `folder` if it is missing, and takes it. Waits for another
    /// fetch to leave it, for `wait` and no longer.
    ///
    /// A fetch whose future was dropped gives the folder back only when its
    /// last disk work has ended, a moment later.
    ///
    /// # Errors
    ///
    /// [`StreamError::Busy`] and [`StreamError::Cancelled`]. When this
    /// returns, no work of its own is left that could create or lock
    /// anything.
    pub(crate) async fn claim(
        folder: &Path,
        wait: Duration,
        cancel: &Cancel,
    ) -> Result<Self, StreamError> {
        let failed = |error| StreamError::io(folder, error);
        let started = Instant::now();
        let mut made = Made::default();
        let mut vanished = 0;
        while !cancel.is_cancelled() {
            // To its end, also when the fetch is cancelled in the middle: an
            // attempt that was left alone would take the folder later.
            let attempt = tokio::task::spawn_blocking({
                let (folder, made) = (folder.to_owned(), mem::take(&mut made));
                move || attempt(&folder, made)
            });
            let ended = attempt.await.map_err(io::Error::other).flatten();
            made = match ended.map_err(failed)? {
                Attempt::Taken(lock) => return Ok(lock),
                Attempt::Busy(made) => {
                    if started.elapsed() >= wait {
                        return Err(StreamError::Busy {
                            folder: folder.to_owned(),
                        });
                    }
                    vanished = 0;
                    made
                }
                Attempt::Vanished(made, error) => {
                    vanished += 1;
                    if vanished == MOST_VANISHED {
                        return Err(failed(error));
                    }
                    made
                }
            };
            tokio::select! {
                () = cancel.cancelled() => {}
                () = tokio::time::sleep(LOOK_AGAIN) => {}
            }
        }
        Err(StreamError::Cancelled)
    }

    /// Gives this handle back, and waits for the file work that comes with
    /// it when it is the last one.
    pub(crate) async fn release(self) {
        // Fails only while the runtime shuts down, and drops the handle too.
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }

    /// Takes a folder that is free, for a test.
    #[cfg(test)]
    pub(crate) async fn of(folder: &Path) -> Self {
        let taken = Self::claim(folder, Duration::ZERO, &Cancel::new()).await;
        taken.expect("the folder is free")
    }
}

/// Creates `folder` if it is missing, and locks it. Blocks.
fn attempt(folder: &Path, mut made: Made) -> io::Result<Attempt> {
    let path = folder.join(LOCK_FILE);
    let opened = made.create(folder).and_then(|()| {
        File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
    });
    let locked = opened.and_then(|file| {
        if !may_write(&file.try_lock()) {
            return Ok(None);
        }
        // Whoever had it before may have removed it since it was opened.
        if !is_at(&file, &path)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Some(file))
    });
    match locked {
        Ok(Some(file)) => Ok(Attempt::Taken(FolderLock {
            _held: Arc::new(Held {
                folder: folder.to_owned(),
                _file: file,
                _made: made,
            }),
        })),
        Ok(None) => Ok(Attempt::Busy(made)),
        Err(error) if is_removal(&error) => Ok(Attempt::Vanished(made, error)),
        Err(error) => Err(error),
    }
}

/// What an attempt to lock means: only a lock that somebody holds keeps a
/// fetch out.
///
/// Any other error says that this file system cannot lock. Which error that
/// is depends on the system: "not supported", or "no locks available" on a
/// network mount without a lock service. A download there is worth more
/// than the protection, and a folder with a real fault shows it at the next
/// write.
fn may_write(attempt: &Result<(), TryLockError>) -> bool {
    !matches!(attempt, Err(TryLockError::WouldBlock))
}

/// Whether the open file is the one that has this name now.
fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    let there = match fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        there => there?,
    };
    let ours = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((ours.dev(), ours.ino()) == (there.dev(), there.ino()))
    }
    // Nothing is ever written to a lock file, so this is when it was created.
    #[cfg(not(unix))]
    {
        Ok(ours.modified()? == there.modified()?)
    }
}

/// Whether the error is what one gets in a folder that is removed at this
/// moment.
fn is_removal(error: &io::Error) -> bool {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists => true,
        // macOS, for a new file in a folder that goes in the same instant.
        io::ErrorKind::InvalidInput => true,
        // Windows, for a file that is removed but still open somewhere.
        io::ErrorKind::PermissionDenied => cfg!(windows),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::{Future, poll_fn},
        sync::atomic::{AtomicUsize, Ordering},
        task::Poll,
    };

    use super::*;

    /// A place under `target/` with nothing in it.
    fn place(name: &str) -> PathBuf {
        let place = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("folder-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&place);
        fs::create_dir_all(&place).expect("a folder");
        place
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .expect("readable")
            .map(|entry| entry.expect("an entry").file_name())
            .map(|name| name.into_string().expect("a plain name"))
            .collect();
        names.sort();
        names
    }

    fn write_state(folder: &Path, pieces: &[&str]) {
        let entry = state::Entry {
            size: 1,
            identity: 1,
        };
        let lines = pieces.iter().map(|name| (*name, entry));
        state::start(folder, lines).expect("a state file");
    }

    #[tokio::test]
    async fn an_unused_folder_goes_with_every_folder_above_it_that_was_made() {
        let place = place("unused");
        let folder = place.join("a/b/c");
        let lock = FolderLock::of(&folder).await;
        assert_eq!(names(&folder), [LOCK_FILE]);
        write_state(&folder, &[]);
        lock.release().await;
        assert_eq!(names(&place), [""; 0]);

        // What was there before stays, and so does what somebody else uses.
        fs::create_dir(place.join("a")).expect("a folder");
        let lock = FolderLock::of(&folder).await;
        fs::write(place.join("a/b/note"), "mine").expect("a file");
        lock.release().await;
        assert_eq!(names(&place.join("a")), ["b"]);
        assert_eq!(names(&place.join("a/b")), ["note"]);

        let lock = FolderLock::of(&place.join("a/b")).await;
        lock.release().await;
        assert_eq!(names(&place.join("a/b")), ["note"]);
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    #[tokio::test]
    async fn a_folder_with_a_complete_piece_stays_as_it_is() {
        let place = place("used");
        let folder = place.join("show");
        let lock = FolderLock::of(&folder).await;
        write_state(&folder, &["seg-000000.ts"]);
        lock.release().await;
        assert_eq!(names(&folder), [LOCK_FILE, state::FILE_NAME]);

        // A file of another version says something this one cannot judge.
        let other = "allmedia-stream 1\nseg-000000.ts 564 9f3ac0d2e41b7a55\n";
        fs::write(folder.join(state::FILE_NAME), other).expect("a file");
        FolderLock::of(&folder).await.release().await;
        assert_eq!(names(&folder), [LOCK_FILE, state::FILE_NAME]);
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    #[test]
    fn an_attempt_nobody_waits_for_leaves_nothing() {
        let place = place("alone");
        let folder = place.join("a/show");
        // One thread for blocking work: what is put there runs in order.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build();
        runtime.expect("a runtime").block_on(async {
            for _ in 0..200 {
                let cancel = Cancel::new();
                {
                    let claim = FolderLock::claim(&folder, Duration::ZERO, &cancel);
                    let mut claim = std::pin::pin!(claim);
                    // Looked at once: its attempt is on the way.
                    let looked = poll_fn(|cx| Poll::Ready(claim.as_mut().poll(cx).is_ready()));
                    assert!(!looked.await, "taken without waiting");
                }
                let after = tokio::task::spawn_blocking(|| ());
                after.await.expect("no panic");
                assert_eq!(names(&place), [""; 0]);
            }
        });
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    #[tokio::test]
    async fn a_cancelled_claim_waits_for_its_attempt() {
        let place = place("cancelled");
        let folder = place.join("show");
        let cancel = Cancel::new();
        cancel.cancel();
        let none = FolderLock::claim(&folder, Duration::ZERO, &cancel).await;
        assert!(matches!(none, Err(StreamError::Cancelled)), "{none:?}");
        assert!(!folder.exists());

        // Busy at once without a wait, and a wait that can be cancelled.
        let held = FolderLock::of(&folder).await;
        let busy = FolderLock::claim(&folder, Duration::ZERO, &Cancel::new()).await;
        assert!(matches!(busy, Err(StreamError::Busy { .. })), "{busy:?}");
        let cancel = Cancel::new();
        let (ended, ()) = tokio::join!(
            FolderLock::claim(&folder, Duration::from_secs(3600), &cancel),
            async {
                tokio::time::sleep(LOOK_AGAIN * 3).await;
                cancel.cancel();
            }
        );
        assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
        held.release().await;
        assert!(!folder.exists());
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    /// Many fetches that take one folder and give it back unused: never two
    /// at a time, though the lock file goes away again and again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_lock_file_that_comes_and_goes_still_keeps_two_fetches_apart() {
        let place = place("contended");
        let folder = place.join("show");
        let inside = Arc::new(AtomicUsize::new(0));
        let mut all = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let (folder, inside) = (folder.clone(), Arc::clone(&inside));
            all.spawn(async move {
                for _ in 0..25 {
                    let wait = Duration::from_secs(3600);
                    let lock = FolderLock::claim(&folder, wait, &Cancel::new()).await;
                    let lock = lock.expect("a turn");
                    let others = inside.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(others, 0, "two fetches hold the folder");
                    assert!(folder.join(LOCK_FILE).exists());
                    write_state(&folder, &[]);
                    inside.fetch_sub(1, Ordering::SeqCst);
                    lock.release().await;
                }
            });
        }
        while let Some(ended) = all.join_next().await {
            ended.expect("no panic");
        }
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    #[tokio::test]
    async fn a_folder_that_cannot_be_made_is_an_error() {
        let place = place("file");
        fs::write(place.join("a"), "a file").expect("a file");
        let below = place.join("a/b");
        let none = FolderLock::claim(&below, Duration::ZERO, &Cancel::new()).await;
        assert!(matches!(none, Err(StreamError::Io { .. })), "{none:?}");
        assert_eq!(names(&place), ["a"]);
        fs::remove_dir_all(&place).expect("cleaned up");
    }

    #[test]
    fn only_a_lock_that_is_held_keeps_a_fetch_out() {
        assert!(may_write(&Ok(())));
        assert!(!may_write(&Err(TryLockError::WouldBlock)));
        let unsupported = io::Error::from(io::ErrorKind::Unsupported);
        assert!(may_write(&Err(TryLockError::Error(unsupported))));
        // ENOLCK on Linux and on macOS: it has no `ErrorKind` of its own.
        for code in [37, 77] {
            let none_available = io::Error::from_raw_os_error(code);
            assert!(may_write(&Err(TryLockError::Error(none_available))));
        }
    }
}
