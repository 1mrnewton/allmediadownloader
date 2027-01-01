//! Persistence for All Media Downloader: jobs and settings in SQLite.
//!
//! The store doesn't know about the engine. Resume data is kept as an opaque
//! JSON string, so the engine's format can change without a schema change.
//! In the same way [`JobRecord::meta`] is the core's own JSON: what it knows
//! about a job beyond the columns here (the media's title, the chosen format).

mod db;
mod error;
mod ids;
mod job;
mod local_time;
mod lock;
mod migrations;
pub mod private;
mod queues;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{OptionalExtension, Row, params, types::ValueRef};

pub use error::StoreError;
pub use ids::{JobId, QueueId};
pub use job::{JobKind, JobState};
pub use local_time::local_offset;
pub use queues::QueueRecord;

/// One download as stored on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    pub id: JobId,
    pub kind: JobKind,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Folder to save into.
    pub dir: PathBuf,
    /// Filename, once known (from the probe or chosen by the user).
    pub filename: Option<String>,
    /// Full destination path, once decided.
    pub dest: Option<PathBuf>,
    pub state: JobState,
    pub total: Option<u64>,
    pub downloaded: u64,
    /// Engine resume state as JSON.
    pub resume: Option<String>,
    /// Whatever else the caller keeps about the job, as JSON. The store
    /// never reads it.
    pub meta: Option<String>,
    pub connections: u16,
    /// Unix milliseconds.
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
    /// The queue it is in. The one named here need not exist any more, and
    /// then the job is in the main one.
    pub queue: QueueId,
}

impl JobRecord {
    /// A new queued HTTP job.
    pub fn new(url: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        let now = now_ms();
        Self {
            id: JobId::new(),
            kind: JobKind::Http,
            url: url.into(),
            headers: Vec::new(),
            dir: dir.into(),
            filename: None,
            dest: None,
            state: JobState::Queued,
            total: None,
            downloaded: 0,
            resume: None,
            meta: None,
            connections: 8,
            created_at: now,
            updated_at: now,
            completed_at: None,
            queue: QueueId::MAIN,
        }
    }
}

/// A stored job that can't be read, e.g. one written by a newer version of the
/// app. It stays in the database as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRow {
    /// The row's id as stored. It need not be a valid [`JobId`].
    pub id: String,
    /// What is wrong with the row, for the log. Never holds the job's headers.
    pub reason: String,
}

/// Progress fields saved periodically while a job runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressUpdate {
    pub total: Option<u64>,
    pub downloaded: u64,
    pub resume: Option<String>,
}

/// The database. Cheap to clone; all clones share one connection thread.
/// Dropping the last clone waits for writes already asked for and closes the
/// file. [`Store::close`] does the same without blocking the thread, and
/// whatever other clones there are.
#[derive(Debug, Clone)]
pub struct Store {
    db: db::Db,
}

impl Store {
    /// Opens (creating if needed) the database file and brings its schema
    /// up to date.
    ///
    /// Only one store may have a file open. While another one does, in this
    /// process or any other, this fails with [`StoreError::InUse`]. The file
    /// is free again when that store is closed ([`Store::close`]), when its
    /// last clone is dropped, or when its process ends in any way.
    ///
    /// One in this process that has begun to close is waited for. That
    /// blocks the thread, so where it matters, close the old one first.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            db: db::Db::open(Some(path))?,
        })
    }

    /// A throwaway database, for tests and for the CLI. Takes no lock.
    pub fn in_memory() -> Result<Self, StoreError> {
        Ok(Self {
            db: db::Db::open(None)?,
        })
    }

    /// How long a write waits, unless [`Store::set_lock_wait`] says
    /// something else.
    pub const LOCK_WAIT: Duration = db::LOCK_WAIT;

    /// How long a write from now on waits while another program has the
    /// database locked, before it fails ([`StoreError::is_locked`]). For
    /// tests, which have no time.
    pub async fn set_lock_wait(&self, wait: Duration) -> Result<(), StoreError> {
        self.db.call(move |c| Ok(c.busy_timeout(wait)?)).await
    }

    /// Closes the database, also for every other clone: what they ask from
    /// now on fails with [`StoreError::Closed`]. Writes asked for before are
    /// done first. When this returns the file is free, and the next
    /// [`Store::open`] of it succeeds, here or in another process.
    ///
    /// Whoever tells others that it has stopped should close its store before
    /// it says so: closing syncs the disk, which can take seconds.
    pub async fn close(&self) {
        self.db.close().await;
    }

    pub async fn insert_job(&self, job: JobRecord) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO jobs (id, kind, url, headers, dir, filename, dest, state, total,
                        downloaded, resume, connections, created_at, updated_at, completed_at,
                        meta, queue)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                        ?16, ?17)",
                    params![
                        job.id.to_string(),
                        to_json(&job.kind)?,
                        job.url,
                        to_json(&job.headers)?,
                        path_str(&job.dir),
                        job.filename,
                        job.dest.as_deref().map(path_str),
                        to_json(&job.state)?,
                        job.total.map(to_i64),
                        to_i64(job.downloaded),
                        job.resume,
                        job.connections,
                        job.created_at,
                        job.updated_at,
                        job.completed_at,
                        job.meta,
                        queues::to_column(job.queue),
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn get_job(&self, id: JobId) -> Result<Option<JobRecord>, StoreError> {
        self.db
            .call(move |c| {
                c.query_row(
                    &format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"),
                    [id.to_string()],
                    read_job,
                )
                .optional()?
                .transpose()
            })
            .await
    }

    /// All jobs that can be read, oldest first (the queue order). Rows that
    /// can't be are left out without a word; [`Store::load_jobs`] names them.
    pub async fn list_jobs(&self) -> Result<Vec<JobRecord>, StoreError> {
        Ok(self.load_jobs().await?.0)
    }

    /// All jobs, oldest first (the queue order), and beside them the rows
    /// that can't be read. An error means the database itself can't be read.
    pub async fn load_jobs(&self) -> Result<(Vec<JobRecord>, Vec<SkippedRow>), StoreError> {
        self.db
            .call(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLUMNS} FROM jobs ORDER BY created_at, id"
                ))?;
                let mut rows = stmt.query([])?;
                let (mut jobs, mut skipped) = (Vec::new(), Vec::new());
                // An error from `next` is about the file, one from `read_job`
                // about this row only.
                while let Some(row) = rows.next()? {
                    match read_job(row).map_err(StoreError::from).flatten() {
                        Ok(job) => jobs.push(job),
                        Err(e) => skipped.push(SkippedRow {
                            id: raw_id(row)?,
                            reason: e.to_string(),
                        }),
                    }
                }
                Ok((jobs, skipped))
            })
            .await
    }

    /// Records a state as of now, [`JobState::Completed`] with this moment as
    /// the time of completion.
    pub async fn set_state(&self, id: JobId, state: JobState) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                let now = now_ms();
                let completed = (state == JobState::Completed).then_some(now);
                c.execute(
                    "UPDATE jobs SET state = ?2, updated_at = ?3,
                        completed_at = COALESCE(?4, completed_at)
                     WHERE id = ?1",
                    params![id.to_string(), to_json(&state)?, now, completed],
                )?;
                Ok(())
            })
            .await
    }

    /// Records that a job was completed at `at`, in Unix milliseconds. That can
    /// be a while ago, if it could not be written down at once.
    pub async fn set_completed(&self, id: JobId, at: i64) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET state = ?2, updated_at = ?3, completed_at = ?4
                     WHERE id = ?1",
                    params![id.to_string(), to_json(&JobState::Completed)?, now_ms(), at],
                )?;
                Ok(())
            })
            .await
    }

    /// Records another link for a job, with the headers that go with it. The
    /// old ones are gone with this.
    pub async fn set_link(
        &self,
        id: JobId,
        url: String,
        headers: Vec<(String, String)>,
    ) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET url = ?2, headers = ?3, updated_at = ?4 WHERE id = ?1",
                    params![id.to_string(), url, to_json(&headers)?, now_ms()],
                )?;
                Ok(())
            })
            .await
    }

    /// Records the filename and destination chosen after the probe.
    pub async fn set_destination(
        &self,
        id: JobId,
        filename: String,
        dest: PathBuf,
    ) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET filename = ?2, dest = ?3, updated_at = ?4 WHERE id = ?1",
                    params![id.to_string(), filename, path_str(&dest), now_ms()],
                )?;
                Ok(())
            })
            .await
    }

    /// Records another folder for a job that has no file yet, and the name it
    /// is to have there, if there is one. A destination that was chosen for it
    /// is forgotten: it was in the old folder.
    pub async fn set_folder(
        &self,
        id: JobId,
        dir: PathBuf,
        filename: Option<String>,
    ) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET dir = ?2, filename = ?3, dest = NULL, updated_at = ?4
                     WHERE id = ?1",
                    params![id.to_string(), path_str(&dir), filename, now_ms()],
                )?;
                Ok(())
            })
            .await
    }

    /// Saves progress for several jobs in one transaction (one disk sync).
    pub async fn save_progress(
        &self,
        updates: Vec<(JobId, ProgressUpdate)>,
    ) -> Result<(), StoreError> {
        if updates.is_empty() {
            return Ok(());
        }
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                {
                    let mut stmt = tx.prepare(
                        "UPDATE jobs SET total = ?2, downloaded = ?3, resume = ?4, updated_at = ?5
                         WHERE id = ?1",
                    )?;
                    let now = now_ms();
                    for (id, u) in updates {
                        stmt.execute(params![
                            id.to_string(),
                            u.total.map(to_i64),
                            to_i64(u.downloaded),
                            u.resume,
                            now
                        ])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Replaces what the caller keeps about a job ([`JobRecord::meta`]).
    pub async fn set_meta(&self, id: JobId, meta: Option<String>) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE jobs SET meta = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.to_string(), meta, now_ms()],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn delete_job(&self, id: JobId) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute("DELETE FROM jobs WHERE id = ?1", [id.to_string()])?;
                Ok(())
            })
            .await
    }

    /// Fails with [`StoreError::Corrupt`] if there is a value and it is no
    /// text: only this entry is damaged then, and [`Store::set_setting`]
    /// replaces it.
    pub async fn setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let key = key.to_owned();
        self.db
            .call(move |c| {
                let value = c
                    .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
                        Ok(match r.get_ref(0)? {
                            ValueRef::Text(text) => String::from_utf8(text.to_vec()).ok(),
                            _ => None,
                        })
                    })
                    .optional()?;
                match value {
                    Some(None) => Err(StoreError::Corrupt(format!("the setting {key} is no text"))),
                    found => Ok(found.flatten()),
                }
            })
            .await
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), StoreError> {
        let (key, value) = (key.to_owned(), value.to_owned());
        self.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    [key, value],
                )?;
                Ok(())
            })
            .await
    }
}

const COLUMNS: &str = "id, kind, url, headers, dir, filename, dest, state, total, downloaded, \
                       resume, connections, created_at, updated_at, completed_at, meta, \
                       queue";

/// Maps one row. The outer `Result` is SQLite's, the inner one ours (bad JSON
/// or ids), so a single corrupt row surfaces as an error instead of a panic.
fn read_job(r: &Row<'_>) -> rusqlite::Result<Result<JobRecord, StoreError>> {
    let id: String = r.get(0)?;
    let kind: String = r.get(1)?;
    let headers: String = r.get(3)?;
    let dir: String = r.get(4)?;
    let dest: Option<String> = r.get(6)?;
    let state: String = r.get(7)?;
    let total: Option<i64> = r.get(8)?;
    let downloaded: i64 = r.get(9)?;
    let queue = queues::from_column(r.get_ref(16)?);
    let raw = (
        r.get::<_, String>(2)?,
        r.get::<_, Option<String>>(5)?,
        r.get::<_, Option<String>>(10)?,
        r.get::<_, u16>(11)?,
        r.get::<_, i64>(12)?,
        r.get::<_, i64>(13)?,
        r.get::<_, Option<i64>>(14)?,
        r.get::<_, Option<String>>(15)?,
    );
    Ok((|| {
        let (url, filename, resume, connections, created_at, updated_at, completed_at, meta) = raw;
        Ok(JobRecord {
            id: id
                .parse()
                .map_err(|_| StoreError::Corrupt(format!("bad job id {id}")))?,
            kind: from_json("kind", &kind)?,
            url,
            headers: read_headers(&headers)?,
            dir: dir.into(),
            filename,
            dest: dest.map(PathBuf::from),
            state: from_json("state", &state)?,
            total: total.map(to_u64),
            downloaded: to_u64(downloaded),
            resume,
            meta,
            connections,
            created_at,
            updated_at,
            completed_at,
            queue,
        })
    })())
}

/// The id column as text, whatever is in it.
fn raw_id(r: &Row<'_>) -> rusqlite::Result<String> {
    Ok(match r.get_ref(0)? {
        ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(n) => n.to_string(),
        ValueRef::Null => String::new(),
    })
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<String, StoreError> {
    serde_json::to_string(v).map_err(|e| StoreError::Corrupt(e.to_string()))
}

fn from_json<T: serde::de::DeserializeOwned>(column: &str, s: &str) -> Result<T, StoreError> {
    serde_json::from_str(s).map_err(|e| StoreError::Corrupt(format!("{column}: {e}")))
}

/// Headers can carry cookies and tokens, and errors end up in logs. The JSON
/// error may quote what it found, so only its position is kept.
fn read_headers(s: &str) -> Result<Vec<(String, String)>, StoreError> {
    serde_json::from_str(s).map_err(|e| {
        StoreError::Corrupt(format!(
            "headers: not a list of names and values (line {}, column {})",
            e.line(),
            e.column()
        ))
    })
}

/// Paths are stored as UTF-8. Non-UTF-8 paths are rare and lossily converted.
fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// SQLite integers are i64; byte counts never get near i64::MAX.
fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
