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
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    mem,
    path::{Path, PathBuf},
};

use tokio::sync::mpsc;

use crate::folder::FolderLock;

/// Bytes gathered before each write to a piece's file.
const WRITE_BUFFER: usize = 256 * 1024;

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
/// It is removed again if it is dropped before [`PartFile::rename`] or
/// [`PartFile::keep`]: after a try that failed, and when the fetch is dropped.
#[derive(Debug)]
pub(crate) struct PartFile {
    path: PathBuf,
    /// `None` while a write is on the blocking pool, and after `close`.
    file: Option<File>,
    buffer: Vec<u8>,
    disk: Disk,
    /// It has its final name, or is kept as it is.
    stays: bool,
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
            stays: false,
        })
    }

    /// Opens the file at `path` again, to go on after its first `length`
    /// bytes. What is behind them goes.
    pub(crate) async fn reopen(path: PathBuf, length: u64, disk: &Disk) -> io::Result<Self> {
        let file = disk
            .run({
                let path = path.clone();
                move || {
                    let mut file = File::options().write(true).open(path)?;
                    if file.metadata()?.len() < length {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    file.set_len(length)?;
                    file.seek(SeekFrom::Start(length))?;
                    Ok(file)
                }
            })
            .await?;
        Ok(Self {
            path,
            file: Some(file),
            buffer: Vec::new(),
            disk: disk.clone(),
            stays: false,
        })
    }

    /// Has everything that was written to the file so far put on disk.
    pub(crate) async fn sync(&mut self) -> io::Result<()> {
        self.flush().await?;
        let file = self.file.take().ok_or_else(closed)?;
        let synced = self.disk.run(move || file.sync_data().map(|()| file));
        self.file = Some(synced.await?);
        Ok(())
    }

    /// Closes the file and leaves it where it is, with everything that was
    /// written to it on disk.
    pub(crate) async fn keep(mut self) -> io::Result<()> {
        if self.file.is_some() {
            self.close().await?;
        }
        self.stays = true;
        Ok(())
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
        self.stays = renamed.is_ok();
        renamed
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.stays {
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
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use super::*;
    use crate::{Cancel, StreamError};

    fn folder(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("disk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a folder");
        folder
    }

    #[tokio::test]
    async fn a_folder_is_held_until_the_last_work_on_it_has_ended() {
        let folder = folder("held");
        let (disk, idle) = Disk::new(FolderLock::of(&folder).await);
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
        let second = FolderLock::claim(&folder, Duration::ZERO, &Cancel::new()).await;
        assert!(matches!(second, Err(StreamError::Busy { .. })));

        go.send(()).expect("the work waits");
        idle.wait().await;
        drop(FolderLock::of(&folder).await);
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[tokio::test]
    async fn a_piece_is_written_closed_and_renamed() {
        let folder = folder("written");
        let (disk, idle) = Disk::new(FolderLock::of(&folder).await);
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
        let (disk, _idle) = Disk::new(FolderLock::of(&folder).await);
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
        let (disk, idle) = Disk::new(FolderLock::of(&folder).await);
        let started = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let caller = tokio::spawn({
            let disk = disk.clone();
            let (started, finished) = (Arc::clone(&started), Arc::clone(&finished));
            async move {
                disk.run(move || {
                    started.store(true, Ordering::SeqCst);
                    wait.recv().expect("the test lets it go on");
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
        let mut idle = std::pin::pin!(idle.wait());
        let early = tokio::time::timeout(Duration::from_millis(50), idle.as_mut()).await;
        assert!(early.is_err(), "nobody waited for the work");
        go.send(()).expect("the work waits");
        idle.await;
        assert!(finished.load(Ordering::SeqCst));
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
