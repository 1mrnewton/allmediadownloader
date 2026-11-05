//! The SQLite connection lives on its own thread. Callers send it closures and
//! await the result, so the async API never blocks a runtime thread on disk
//! I/O, and no async database crate is needed.

use std::{fmt, path::Path, sync::mpsc, thread};

use rusqlite::Connection;
use tokio::sync::oneshot;

use crate::StoreError;

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// Handle to the database thread. Cheap to clone. The thread exits when the
/// last clone is dropped.
#[derive(Clone)]
pub(crate) struct Db {
    tx: mpsc::Sender<Job>,
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Db")
    }
}

impl Db {
    pub(crate) fn open(path: Option<&Path>) -> Result<Self, StoreError> {
        let mut conn = match path {
            Some(path) => {
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir).map_err(|e| StoreError::Io(e.to_string()))?;
                }
                Connection::open(path)?
            }
            None => Connection::open_in_memory()?,
        };
        // WAL: readers never block the writer, and a crash mid-write can't
        // corrupt the file. NORMAL sync is safe with WAL and much faster.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        crate::migrations::run(&mut conn)?;

        let (tx, rx) = mpsc::channel::<Job>();
        thread::Builder::new()
            .name("allmedia-store".into())
            .spawn(move || {
                for job in rx {
                    job(&mut conn);
                }
            })
            .map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(Self { tx })
    }

    /// Runs `f` on the database thread and returns its result.
    pub(crate) async fn call<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Box::new(move |conn| {
                let _ = reply_tx.send(f(conn));
            }))
            .map_err(|_| StoreError::Closed)?;
        reply_rx.await.map_err(|_| StoreError::Closed)?
    }
}
