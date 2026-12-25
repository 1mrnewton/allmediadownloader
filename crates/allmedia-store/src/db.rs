//! The SQLite connection lives on its own thread. Callers send it closures and
//! await the result, so the async API never blocks a runtime thread on disk
//! I/O, and no async database crate is needed.

use std::{
    fmt,
    path::Path,
    sync::{Arc, mpsc},
    thread::{self, JoinHandle},
};

use rusqlite::Connection;
use tokio::sync::oneshot;

use crate::{StoreError, lock::DbLock};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// Handle to the database thread. Cheap to clone. Dropping the last clone
/// ends the thread and waits for it, so by then the file is closed and
/// unlocked.
#[derive(Clone)]
pub(crate) struct Db {
    worker: Arc<Worker>,
}

struct Worker {
    /// Both are `Some` until the drop.
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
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
                    std::fs::create_dir_all(dir)
                        .map_err(|e| StoreError::Io(format!("{}: {e}", dir.display())))?;
                }
                Some(DbLock::take(path)?)
            }
            None => None,
        };
        let mut conn = match path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        // WAL: readers never block the writer, and a crash mid-write can't
        // corrupt the file. NORMAL sync is safe with WAL and much faster.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        crate::migrations::run(&mut conn)?;

        let (tx, rx) = mpsc::channel::<Job>();
        let thread = thread::Builder::new()
            .name("allmedia-store".into())
            .spawn(move || {
                // Locals drop in reverse order: the connection closes first,
                // then the lock goes, also if a job panics.
                let _lock = lock;
                let mut conn = conn;
                for job in rx {
                    job(&mut conn);
                }
            })
            .map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(Self {
            worker: Arc::new(Worker {
                tx: Some(tx),
                thread: Some(thread),
            }),
        })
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
            .send(Box::new(move |conn| {
                let _ = reply_tx.send(f(conn));
            }))
            .map_err(|_| StoreError::Closed)?;
        reply_rx.await.map_err(|_| StoreError::Closed)?
    }
}
