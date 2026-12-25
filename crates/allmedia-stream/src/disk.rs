//! A piece's file on its way to disk, and a way to know when all disk work
//! of a fetch has ended.
//!
//! File work runs on the blocking pool. A task that is stopped while it
//! waits for such work does not stop the work itself: the file is still
//! created, written or renamed a moment later. A fetch that returned while
//! that was going on would leave a folder that still changes, which is the
//! wrong thing to hand to a caller who is about to delete it. So every
//! piece of disk work goes through [`Disk::run`], and the fetch waits for
//! [`DiskIdle::wait`] before it returns.
//!
//! The folder itself is held with a [`FolderLock`] for as long as any of
//! that work runs, also when the fetch was dropped and nobody waits: two
//! fetches that write the same temporary files would destroy each other's
//! pieces.

use std::{
    convert::Infallible,
    fs::{File, TryLockError},
    io::{self, Write},
    mem,
    path::{Path, PathBuf},
    sync::Arc,
};

use tokio::sync::mpsc;

/// Bytes gathered before each write to a piece's file.
const WRITE_BUFFER: usize = 256 * 1024;

/// The lock file's name inside the folder.
const LOCK_FILE: &str = "stream.lock";

/// The right to write into a folder, held by one fetch at a time across all
/// processes. Clones share it; it is given back when the last is gone, and
/// by the system when the process ends, however it ends.
///
/// The lock file is empty and stays in the folder. Removing it would let
/// two fetches hold two different files of the same name.
#[derive(Debug, Clone)]
pub(crate) struct FolderLock {
    _file: Arc<File>,
}

impl FolderLock {
    /// Takes the lock of `folder`, or returns `None` when another fetch has
    /// it.
    pub(crate) async fn take(folder: &Path) -> io::Result<Option<Self>> {
        let path = folder.join(LOCK_FILE);
        let taken = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let file = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)?;
            Ok(may_write(&file.try_lock()).then_some(file))
        });
        let file = taken.await.map_err(io::Error::other)??;
        Ok(file.map(|file| Self {
            _file: Arc::new(file),
        }))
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

/// Runs disk work on the blocking pool, and keeps count of it.
#[derive(Debug, Clone)]
pub(crate) struct Disk {
    // Before `_busy`: whoever sees the channel close finds the lock given
    // back too.
    _lock: FolderLock,
    // Nothing is ever sent. Every piece of work holds a clone while it
    // runs, and the receiver sees the channel close when the last is gone.
    _busy: mpsc::Sender<Infallible>,
}

/// The other end of a [`Disk`]: knows when its work has ended.
#[derive(Debug)]
pub(crate) struct DiskIdle {
    busy: mpsc::Receiver<Infallible>,
}

impl Disk {
    pub(crate) fn new(lock: FolderLock) -> (Self, DiskIdle) {
        let (busy, idle) = mpsc::channel(1);
        (
            Self {
                _lock: lock,
                _busy: busy,
            },
            DiskIdle { busy: idle },
        )
    }

    /// Runs `work` on the blocking pool and waits for its result. If the
    /// caller is dropped while it waits, the work still runs to its end.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let held = self.clone();
        let done = tokio::task::spawn_blocking(move || {
            let _held = held;
            work()
        });
        done.await.map_err(io::Error::other)?
    }
}

impl DiskIdle {
    /// Waits until every [`Disk`] handle is gone and all the work started
    /// through them has ended.
    pub(crate) async fn wait(mut self) {
        // `None`: the channel is closed, nobody holds a clone any more.
        let _ = self.busy.recv().await;
    }
}

/// A piece's file under its temporary name.
///
/// It is removed again if it is dropped before [`PartFile::rename`]: after
/// a try that failed, and when the fetch is stopped.
#[derive(Debug)]
pub(crate) struct PartFile {
    path: PathBuf,
    /// `None` while a write is on the blocking pool, and after `close`.
    file: Option<File>,
    buffer: Vec<u8>,
    disk: Disk,
    renamed: bool,
}

impl PartFile {
    /// Creates the file at `path`, empty, replacing what an earlier fetch
    /// may have left there.
    pub(crate) async fn create(path: PathBuf, disk: &Disk) -> io::Result<Self> {
        let file = disk
            .run({
                let path = path.clone();
                move || File::create(path)
            })
            .await?;
        Ok(Self {
            path,
            file: Some(file),
            buffer: Vec::new(),
            disk: disk.clone(),
            renamed: false,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Adds `chunk` to the file. Small chunks are gathered and written
    /// together.
    pub(crate) async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.buffer.extend_from_slice(chunk);
        if self.buffer.len() >= WRITE_BUFFER {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let mut file = self.file.take().ok_or_else(closed)?;
        let buffer = mem::take(&mut self.buffer);
        let (file, mut buffer) = self
            .disk
            .run(move || {
                file.write_all(&buffer)?;
                Ok((file, buffer))
            })
            .await?;
        buffer.clear();
        self.file = Some(file);
        self.buffer = buffer;
        Ok(())
    }

    /// Writes what is still gathered, has the system put the file on disk,
    /// and closes it.
    pub(crate) async fn close(&mut self) -> io::Result<()> {
        self.flush().await?;
        let file = self.file.take().ok_or_else(closed)?;
        self.disk.run(move || file.sync_data()).await
    }

    /// Gives the closed file its final name.
    ///
    /// `after` is told how the rename went, on the thread that did it. It
    /// is called even if nobody waits for this function any more, so what
    /// must follow a rename (counting the piece, announcing it) cannot be
    /// lost between the two.
    pub(crate) async fn rename(
        mut self,
        to: PathBuf,
        after: impl FnOnce(&io::Result<()>) + Send + 'static,
    ) -> io::Result<()> {
        let from = self.path.clone();
        let renamed = self
            .disk
            .run(move || {
                let renamed = std::fs::rename(&from, &to);
                after(&renamed);
                renamed
            })
            .await;
        self.renamed = renamed.is_ok();
        renamed
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn closed() -> io::Error {
    io::Error::other("the piece's file is closed")
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("disk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a folder");
        folder
    }

    async fn lock(folder: &Path) -> FolderLock {
        let taken = FolderLock::take(folder).await.expect("a lock file");
        taken.expect("the lock is free")
    }

    #[tokio::test]
    async fn a_folder_is_held_until_the_last_work_on_it_has_ended() {
        let folder = folder("held");
        let (disk, idle) = Disk::new(lock(&folder).await);
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (started, running) = std::sync::mpsc::channel::<()>();
        let caller = tokio::spawn(async move {
            disk.run(move || {
                let _ = started.send(());
                let _ = wait.recv();
                Ok(())
            })
            .await
        });
        tokio::task::spawn_blocking(move || running.recv())
            .await
            .expect("no panic")
            .expect("the work started");
        // The task and its handle are gone; the work is not.
        caller.abort();
        let _ = caller.await;
        assert!(FolderLock::take(&folder).await.expect("a file").is_none());

        go.send(()).expect("the work waits");
        idle.wait().await;
        drop(lock(&folder).await);
        std::fs::remove_dir_all(&folder).expect("cleaned up");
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

    #[tokio::test]
    async fn a_piece_is_written_closed_and_renamed() {
        let folder = folder("written");
        let (disk, idle) = Disk::new(lock(&folder).await);
        let part = folder.join("seg.ts.part");
        let whole = folder.join("seg.ts");

        let mut file = PartFile::create(part.clone(), &disk).await.expect("a file");
        // More than one buffer, in uneven chunks.
        let data: Vec<u8> = (0..WRITE_BUFFER * 2 + 1234)
            .map(|i| (i % 251) as u8)
            .collect();
        for chunk in data.chunks(70_001) {
            file.write(chunk).await.expect("written");
        }
        file.close().await.expect("closed");
        assert_eq!(std::fs::read(&part).expect("the part"), data);

        let told = Arc::new(AtomicBool::new(false));
        file.rename(whole.clone(), {
            let told = Arc::clone(&told);
            move |renamed| told.store(renamed.is_ok(), Ordering::SeqCst)
        })
        .await
        .expect("renamed");
        assert!(told.load(Ordering::SeqCst));
        assert!(!part.exists());
        assert_eq!(std::fs::read(&whole).expect("the piece"), data);

        drop(disk);
        idle.wait().await;
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[tokio::test]
    async fn a_file_that_is_dropped_before_its_rename_is_removed() {
        let folder = folder("dropped");
        let (disk, _idle) = Disk::new(lock(&folder).await);
        let part = folder.join("seg.ts.part");
        let mut file = PartFile::create(part.clone(), &disk).await.expect("a file");
        file.write(b"half a piece").await.expect("written");
        assert!(part.exists());
        drop(file);
        assert!(!part.exists());
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[tokio::test]
    async fn work_outlives_a_caller_that_is_dropped_and_idle_waits_for_it() {
        let folder = folder("outlives");
        let (disk, idle) = Disk::new(lock(&folder).await);
        let started = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let caller = tokio::spawn({
            let disk = disk.clone();
            let (started, finished) = (Arc::clone(&started), Arc::clone(&finished));
            async move {
                disk.run(move || {
                    started.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(150));
                    finished.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
            }
        });
        // Stopped while the work is on the blocking pool.
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        caller.abort();
        let _ = caller.await;
        assert!(!finished.load(Ordering::SeqCst));

        drop(disk);
        idle.wait().await;
        assert!(finished.load(Ordering::SeqCst));
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
