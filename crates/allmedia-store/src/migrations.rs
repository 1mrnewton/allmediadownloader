//! Schema versions, tracked with SQLite's `user_version`. Each migration runs
//! once, in order, inside a transaction. Never edit a released migration; add
//! a new one.

use std::path::Path;

use rusqlite::Connection;

use crate::{COLUMNS, StoreError, queues};

const MIGRATIONS: &[&str] = &[
    // 1: jobs and settings
    "
    CREATE TABLE jobs (
        id            TEXT PRIMARY KEY,
        kind          TEXT NOT NULL,
        url           TEXT NOT NULL,
        headers       TEXT NOT NULL DEFAULT '[]',   -- JSON [[name, value], ...]
        dir           TEXT NOT NULL,
        filename      TEXT,                          -- known after the probe
        dest          TEXT,                          -- full path, known after the probe
        state         TEXT NOT NULL,                 -- JSON JobState
        total         INTEGER,
        downloaded    INTEGER NOT NULL DEFAULT 0,
        resume        TEXT,                          -- JSON, opaque to the store
        connections   INTEGER NOT NULL,
        created_at    INTEGER NOT NULL,              -- unix ms
        updated_at    INTEGER NOT NULL,
        completed_at  INTEGER
    );
    CREATE INDEX jobs_created ON jobs (created_at);

    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    ",
    // 2: what the core keeps about a job, opaque to the store
    "
    ALTER TABLE jobs ADD COLUMN meta TEXT;           -- JSON, opaque to the store
    ",
    // 3: the queues of the user, and the queue of each job
    "
    CREATE TABLE queues (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        at_once     INTEGER NOT NULL,
        is_stopped  INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL                 -- unix ms
    );
    ALTER TABLE jobs ADD COLUMN queue TEXT;          -- NULL is the main queue
    ",
];

/// `path` is for the error.
pub(crate) fn run(conn: &mut Connection, path: &Path) -> Result<(), StoreError> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let current = usize::try_from(current).unwrap_or(usize::MAX);
    if current > MIGRATIONS.len() {
        return Err(StoreError::TooNew {
            path: path.into(),
            found: current,
            supported: MIGRATIONS.len(),
        });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    look(conn)?;
    Ok(())
}

/// Fails if something is missing that the version stands for. Without this
/// the database would open, and nothing could be read from it. Nothing is
/// run here: SQLite knows the names in a statement as soon as it reads it.
fn look(conn: &Connection) -> rusqlite::Result<()> {
    conn.prepare(&format!("SELECT {COLUMNS} FROM jobs"))?;
    conn.prepare(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
    )?;
    conn.prepare(queues::ALL)?;
    conn.prepare(queues::SAVE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_once_and_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn, Path::new("")).unwrap();
        run(&mut conn, Path::new("")).unwrap();
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn a_job_is_read_with_all_its_columns() {
        let mut conn = Connection::open_in_memory().unwrap();
        run(&mut conn, Path::new("")).unwrap();
        let all = conn.prepare("SELECT * FROM jobs").unwrap();
        assert_eq!(all.column_names().collect::<Vec<_>>().join(", "), COLUMNS);
    }

    #[test]
    fn refuses_a_database_from_a_newer_app() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        let refused = run(&mut conn, Path::new("/data/new"));
        assert!(
            matches!(&refused, Err(StoreError::TooNew { path, found: 999, .. })
                if path == Path::new("/data/new")),
            "{refused:?}"
        );
    }
}
