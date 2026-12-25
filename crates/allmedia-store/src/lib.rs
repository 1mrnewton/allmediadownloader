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
mod lock;
mod migrations;

use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, Row, params};

pub use error::StoreError;
pub use ids::JobId;
pub use job::{JobKind, JobState};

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
        }
    }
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
/// file.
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
    /// is free again when the last clone of that store is dropped, or when
    /// its process ends in any way.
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

    pub async fn insert_job(&self, job: JobRecord) -> Result<(), StoreError> {
        self.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO jobs (id, kind, url, headers, dir, filename, dest, state, total,
                        downloaded, resume, connections, created_at, updated_at, completed_at,
                        meta)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                        ?16)",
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

    /// All jobs, oldest first (the queue order).
    pub async fn list_jobs(&self) -> Result<Vec<JobRecord>, StoreError> {
        self.db
            .call(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLUMNS} FROM jobs ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map([], read_job)?;
                let mut jobs = Vec::new();
                for row in rows {
                    jobs.push(row??);
                }
                Ok(jobs)
            })
            .await
    }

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

    pub async fn setting(&self, key: &str) -> Result<Option<String>, StoreError> {
        let key = key.to_owned();
        self.db
            .call(move |c| {
                Ok(
                    c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                        r.get(0)
                    })
                    .optional()?,
                )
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
                       resume, connections, created_at, updated_at, completed_at, meta";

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
            kind: from_json(&kind)?,
            url,
            headers: from_json(&headers)?,
            dir: dir.into(),
            filename,
            dest: dest.map(PathBuf::from),
            state: from_json(&state)?,
            total: total.map(to_u64),
            downloaded: to_u64(downloaded),
            resume,
            meta,
            connections,
            created_at,
            updated_at,
            completed_at,
        })
    })())
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<String, StoreError> {
    serde_json::to_string(v).map_err(|e| StoreError::Corrupt(e.to_string()))
}

fn from_json<T: serde::de::DeserializeOwned>(s: &str) -> Result<T, StoreError> {
    serde_json::from_str(s).map_err(|e| StoreError::Corrupt(format!("{e}: {s}")))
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
