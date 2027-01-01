//! The SQLite connection lives on its own thread. Callers send it closures and
//! await the result, so the async API never blocks a runtime thread on disk
//! I/O, and no async database crate is needed.

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
    time::Duration,
};

use allmedia_files::private::make_chosen_folder;
use rusqlite::Connection;
use tokio::sync::{oneshot, watch};

#[cfg(unix)]
use crate::private;
use crate::{
    StoreError,
    lock::{Closing, DbLock},
};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// What the database thread is sent.
enum Message {
    Run(Job),
    /// Close the file and end. Whatever comes later is not done.
    Close,
}

/// Handle to the database thread. Cheap to clone. Dropping the last clone
/// ends the thread and waits for it, so by then the file is closed and
/// unlocked.
#[derive(Clone)]
pub(crate) struct Db {
    worker: Arc<Worker>,
}

struct Worker {
    /// Both are `Some` until the drop.
    tx: Option<mpsc::Sender<Message>>,
    thread: Option<JoinHandle<()>>,
    /// Tells the next open of this file that it is worth waiting for.
    closing: Option<Closing>,
    /// Never sent anything: its sender goes when the file is closed and
    /// unlocked.
    open: watch::Receiver<()>,
    /// For errors that are about the file.
    path: PathBuf,
}

impl Worker {
    fn say_closing(&self) {
        if let Some(closing) = &self.closing {
            closing.begin();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.say_closing();
        // Without a sender the thread runs what is queued, then ends.
        drop(self.tx.take());
        // A reply can wake a caller whose executor then drops it, and its
        // store, right on the database thread. That thread can't wait for
        // itself; it ends on its own.
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Db")
    }
}

impl Db {
    pub(crate) fn open(path: Option<&Path>) -> Result<Self, StoreError> {
        // Declared before the connection, so that it is released after it.
        let lock = match path {
            Some(path) => {
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    // The folder of all data, which may be a link of the
                    // user's to another disk.
                    make_chosen_folder(dir)
                        .map_err(|e| StoreError::Io(format!("{}: {e}", dir.display())))?;
                }
                let lock = DbLock::take(path)?;
                #[cfg(unix)]
                private::close_files(path)
                    .map_err(|e| StoreError::Io(format!("{}: {e}", path.display())))?;
                Some(lock)
            }
            None => None,
        };
        let path = path.unwrap_or(Path::new(IN_MEMORY)).to_owned();
        let conn = connect(&path).map_err(|e| e.of_opening(&path))?;

        let closing = lock.as_ref().map(DbLock::closing);
        let (open_tx, open) = watch::channel(());
        let (tx, rx) = mpsc::channel::<Message>();
        let thread = thread::Builder::new()
            .name("allmedia-store".into())
            .spawn(move || {
                // Locals drop in reverse order: the connection closes first,
                // then the lock goes, and then whoever waits for that is
                // told, also if a job panics.
                let _open = open_tx;
                let _lock = lock;
                let mut conn = conn;
                while let Ok(Message::Run(job)) = rx.recv() {
                    job(&mut conn);
                }
            })
            .map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(Self {
            worker: Arc::new(Worker {
                tx: Some(tx),
                thread: Some(thread),
                closing,
                open,
                path,
            }),
        })
    }

    /// Ends the database thread, also for the other clones, once it has done
    /// what it was asked for so far. Returns when the file is closed and
    /// unlocked.
    pub(crate) async fn close(&self) {
        self.worker.say_closing();
        if let Some(tx) = &self.worker.tx {
            // An error means that the thread has ended.
            let _ = tx.send(Message::Close);
        }
        let mut open = self.worker.open.clone();
        while open.changed().await.is_ok() {}
    }

    /// Runs `f` on the database thread and returns its result.
    pub(crate) async fn call<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.worker
            .tx
            .as_ref()
            .ok_or(StoreError::Closed)?
            .send(Message::Run(Box::new(move |conn| {
                let _ = reply_tx.send(f(conn));
            })))
            .map_err(|_| StoreError::Closed)?;
        let result = reply_rx.await.map_err(|_| StoreError::Closed)?;
        result.map_err(|e| e.of_file(&self.worker.path))
    }
}

/// How long a write waits for the lock of another program that has the
/// database open. Then it fails ([`StoreError::is_locked`]).
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(5);

/// SQLite's name for a database without a file.
const IN_MEMORY: &str = ":memory:";

/// Opens the database and brings its schema up to date.
fn connect(path: &Path) -> Result<Connection, StoreError> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(LOCK_WAIT)?;
    // WAL: readers never block the writer, and a crash mid-write can't
    // corrupt the file. NORMAL sync is safe with WAL and much faster.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    crate::migrations::run(&mut conn, path)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::Store;

    /// How long SQLite itself says that a write waits for a lock, in
    /// milliseconds.
    async fn lock_wait(store: &Store) -> i64 {
        let asked = |c: &mut Connection| Ok(c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?);
        store.db.call(asked).await.unwrap()
    }

    #[tokio::test]
    async fn a_write_waits_five_seconds_for_a_lock_unless_told_otherwise() {
        let store = Store::in_memory().unwrap();
        assert_eq!(lock_wait(&store).await, 5000);
        store
            .set_lock_wait(Duration::from_millis(40))
            .await
            .unwrap();
        assert_eq!(lock_wait(&store).await, 40);
    }
}
