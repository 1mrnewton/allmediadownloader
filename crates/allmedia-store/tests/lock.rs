//! Only one store may have a database open, in one process or in several.

#![allow(clippy::unwrap_used)]

use std::{
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use allmedia_store::{JobRecord, Store, StoreError};

/// Set for the child process of [`a_killed_process_leaves_the_database_free`].
const HOLD: &str = "ALLMEDIA_STORE_TEST_HOLD";

/// An empty folder for one test.
fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("store-lock-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn assert_in_use(result: Result<Store, StoreError>, db: &Path) {
    match result {
        Err(StoreError::InUse { path }) => assert_eq!(path, db),
        other => panic!("expected InUse, got {other:?}"),
    }
}

#[tokio::test]
async fn a_second_open_fails_until_every_clone_is_gone() {
    let dir = temp_dir("twice");
    let db = dir.join("amd.sqlite3");
    let first = Store::open(&db).unwrap();
    let clone = first.clone();
    assert_in_use(Store::open(&db), &db);

    drop(first);
    assert_in_use(Store::open(&db), &db);
    let job = JobRecord::new("https://a.test/x", "/dl");
    clone.insert_job(job.clone()).await.unwrap();

    drop(clone);
    let again = Store::open(&db).unwrap();
    assert_eq!(again.list_jobs().await.unwrap(), [job]);
    drop(again);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The database is free as soon as the drop returns, every time.
#[tokio::test]
async fn dropping_the_store_frees_the_database_at_once() {
    let dir = temp_dir("drop");
    let db = dir.join("amd.sqlite3");
    for i in 0..20 {
        let store = Store::open(&db).unwrap();
        store.set_setting("round", &i.to_string()).await.unwrap();
        drop(store);
        let lock = std::fs::File::open(dir.join("amd.sqlite3.lock")).unwrap();
        lock.try_lock().unwrap();
        lock.unlock().unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A store that is dropped a moment later is waited for.
#[test]
fn an_open_waits_for_a_store_that_is_closing() {
    let dir = temp_dir("closing");
    let db = dir.join("amd.sqlite3");
    let first = Store::open(&db).unwrap();
    let closing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(first);
    });
    drop(Store::open(&db).unwrap());
    closing.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_different_spelling_of_the_path_is_the_same_database() {
    let dir = temp_dir("spelling");
    let db = dir.join("amd.sqlite3");
    let first = Store::open(&db).unwrap();
    let other = dir
        .join("..")
        .join(dir.file_name().unwrap())
        .join("amd.sqlite3");
    assert_in_use(Store::open(&other), &other);

    #[cfg(unix)]
    {
        let link = dir.join("link.sqlite3");
        std::os::unix::fs::symlink(&db, &link).unwrap();
        assert_in_use(Store::open(&link), &link);
    }
    drop(first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn databases_in_memory_take_no_lock() {
    let _a = Store::in_memory().unwrap();
    let _b = Store::in_memory().unwrap();
}

#[test]
fn the_message_is_for_people() {
    let text = StoreError::InUse {
        path: "/data/downloads.db".into(),
    }
    .to_string();
    assert_eq!(
        text,
        "another copy of the app is already using this download list (/data/downloads.db)"
    );
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_written_is_an_io_error_with_the_path() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("read-only");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root may write anywhere, so there is nothing to see then.
    let writable = std::fs::write(dir.join("probe"), "").is_ok();
    let result = Store::open(&dir.join("amd.sqlite3"));
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !writable {
        match result {
            Err(e @ StoreError::Io(_)) => {
                assert!(e.to_string().contains("amd.sqlite3.lock"), "{e}");
            }
            other => panic!("expected an I/O error, got {other:?}"),
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not a test of its own: the other process of the test below, which runs
/// this one with [`HOLD`] set. It holds the database until it is killed, or
/// until its parent is gone and its input ends.
#[test]
fn hold_the_database_for_another_process() {
    let Some(db) = std::env::var_os(HOLD) else {
        return;
    };
    let _store = Store::open(Path::new(&db)).unwrap();
    println!("holding");
    let _ = std::io::stdin().read(&mut [0]);
}

fn start_holder(db: &Path) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "hold_the_database_for_another_process",
            "--nocapture",
        ])
        .env(HOLD, db)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .any(|line| line.unwrap().contains("holding"));
    assert!(ready, "the other process opened the database");
    child
}

#[test]
fn a_killed_process_leaves_the_database_free() {
    let dir = temp_dir("killed");
    let db = dir.join("amd.sqlite3");
    let mut other = start_holder(&db);

    let asked = Instant::now();
    assert_in_use(Store::open(&db), &db);
    assert!(
        asked.elapsed() < Duration::from_secs(1),
        "another process is not waited for"
    );

    other.kill().unwrap();
    let status = other.wait().unwrap();
    assert!(!status.success(), "it was killed, it did not end by itself");
    drop(Store::open(&db).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}
