//! A file that can't be used as the database says what is wrong with it, and
//! which file it is.

#![allow(clippy::unwrap_used)]

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_store::{JobRecord, Store, StoreError};

/// Where the header of a database has the number of its format, and the
/// version of its schema. Four bytes each, the last one counts.
const FORMAT: usize = 47;
const VERSION: usize = 63;

/// An empty folder for one test, deleted when it passes.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("store-damaged-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// A database with these bytes, which nothing has looked at yet.
    fn with(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let db = self.0.join(name);
        fs::write(&db, bytes).unwrap();
        db
    }

    /// The bytes of a good database of more than one page, with 60 jobs.
    async fn good(&self) -> Vec<u8> {
        let db = self.0.join("good.sqlite3");
        let store = Store::open(&db).unwrap();
        for n in 0..60 {
            let job = JobRecord::new(format!("https://a.test/{n}"), "/dl");
            store.insert_job(job).await.unwrap();
        }
        store.close().await;
        fs::read(&db).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// The error of an open that must fail, and that the file is still as it was.
fn refused(db: &Path) -> StoreError {
    let before = fs::read(db).unwrap();
    let error = Store::open(db).unwrap_err();
    assert!(
        fs::read(db).unwrap() == before,
        "the file was changed: {error}"
    );
    let text = error.to_string();
    assert!(text.contains(&db.display().to_string()), "{text}");
    error
}

#[track_caller]
fn assert_damaged(error: &StoreError, db: &Path, why: &str) {
    match error {
        StoreError::Damaged { path, reason } => {
            assert_eq!(path, db);
            assert!(reason.contains(why), "{reason}");
            assert!(!reason.contains("CREATE"), "no statement in it: {reason}");
        }
        other => panic!("expected Damaged, got {other:?}"),
    }
    assert!(error.is_damaged());
}

#[tokio::test]
async fn garbage_half_a_database_and_a_newer_one_are_told_apart() {
    let folder = Folder::new("kinds");
    let good = folder.good().await;

    let db = folder.with("garbage.sqlite3", &b"this is no download list ".repeat(400));
    let error = refused(&db);
    assert!(
        matches!(&error, StoreError::NotADatabase { path } if *path == db),
        "{error:?}"
    );
    assert!(error.is_damaged());

    let db = folder.with("half.sqlite3", &good[..good.len() / 2]);
    assert_damaged(&refused(&db), &db, "malformed");

    let mut newer = good;
    newer[VERSION] = 200;
    let db = folder.with("newer.sqlite3", &newer);
    let error = refused(&db);
    assert!(
        matches!(&error, StoreError::TooNew { path, found: 200, .. } if *path == db),
        "{error:?}"
    );
    assert!(!error.is_damaged(), "a newer app can use it");
}

/// The version is right and what it stands for isn't there, or is there
/// although the version says that it can't be.
#[tokio::test]
async fn a_header_that_does_not_fit_the_rest_is_damage() {
    let folder = Folder::new("header");
    let good = folder.good().await;
    for (name, at, value, why) in [
        ("format", FORMAT, 9, "unsupported file format"),
        ("no-version", VERSION, 0, "already exists"),
        ("old-version", VERSION, 1, "duplicate column name"),
    ] {
        let mut bytes = good.clone();
        bytes[at] = value;
        let db = folder.with(&format!("{name}.sqlite3"), &bytes);
        assert_damaged(&refused(&db), &db, why);
    }
}

/// The version is ours, and another program has made the rest, or somebody
/// has taken something away.
#[tokio::test]
async fn a_database_without_our_tables_or_columns_is_damage() {
    let folder = Folder::new("tables");
    let good = folder.good().await;
    for (name, change, why) in [
        ("settings", "DROP TABLE settings", "no such table: settings"),
        ("jobs", "DROP TABLE jobs", "no such table: jobs"),
        ("queues", "DROP TABLE queues", "no such table: queues"),
        (
            "column",
            "ALTER TABLE jobs DROP COLUMN kind",
            "no such column: kind",
        ),
        (
            "key",
            "DROP TABLE settings; CREATE TABLE settings (key TEXT, value TEXT)",
            "ON CONFLICT",
        ),
    ] {
        let db = folder.with(&format!("{name}.sqlite3"), &good);
        let other = rusqlite::Connection::open(&db).unwrap();
        other.execute_batch(change).unwrap();
        other.close().unwrap();
        assert_damaged(&refused(&db), &db, why);
    }
}

/// SQLite reads no more of a file than it is asked for, so a database can
/// open although some of it is gone.
#[tokio::test]
async fn damage_that_is_found_later_names_the_file_too() {
    let folder = Folder::new("later");
    let mut bytes = folder.good().await;
    let page = 4096;
    assert!(bytes.len() > 2 * page);
    bytes[page..].fill(b'x');
    let db = folder.with("later.sqlite3", &bytes);
    let store = Store::open(&db).unwrap();
    assert_damaged(&store.list_jobs().await.unwrap_err(), &db, "malformed");
    let job = JobRecord::new("https://a.test/new", "/dl");
    assert_damaged(&store.insert_job(job).await.unwrap_err(), &db, "malformed");
}

#[test]
fn the_messages_name_the_file() {
    let path = PathBuf::from("/data/downloads.sqlite3");
    assert_eq!(
        StoreError::NotADatabase { path: path.clone() }.to_string(),
        "the file is not a database (/data/downloads.sqlite3)"
    );
    let damaged = StoreError::Damaged {
        path: path.clone(),
        reason: "database disk image is malformed".into(),
    };
    assert_eq!(
        damaged.to_string(),
        "the database is damaged (/data/downloads.sqlite3): database disk image is malformed"
    );
    let newer = StoreError::TooNew {
        path,
        found: 3,
        supported: 2,
    };
    assert_eq!(
        newer.to_string(),
        "the database is from a newer version of the app \
         (/data/downloads.sqlite3, schema 3, this version supports 2)"
    );
}
