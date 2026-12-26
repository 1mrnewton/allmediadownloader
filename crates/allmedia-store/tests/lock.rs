//! Only one store may have a database open, in one process or in several.

#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    task::{Context, Waker},
    time::Duration,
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

/// Closing can take longer than an open waits for a store that is in use.
/// Here a write that was asked for before has to wait for somebody else's; on
/// a busy machine it is the disk that takes its time.
#[test]
fn an_open_waits_for_a_store_that_is_closing_however_long_that_takes() {
    let dir = temp_dir("closing");
    let db = dir.join("amd.sqlite3");
    let first = Store::open(&db).unwrap();
    let busy = rusqlite::Connection::open(&db).unwrap();
    busy.execute_batch("BEGIN IMMEDIATE").unwrap();
    {
        let write = std::pin::pin!(first.set_setting("last", "word"));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(write.poll(&mut cx).is_pending(), "asked, not answered");
    }
    let (dropping, dropped) = mpsc::channel();
    let closing = std::thread::spawn(move || {
        dropping.send(()).unwrap();
        drop(first);
    });
    dropped.recv().unwrap();
    let other = std::thread::spawn(move || {
        // Longer than the two seconds an open gives a store that is in use.
        // Being late makes no difference to the open.
        std::thread::sleep(Duration::from_secs(3));
        busy.execute_batch("COMMIT").unwrap();
    });
    drop(Store::open(&db).unwrap());
    closing.join().unwrap();
    other.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// `close` returns when the file is free, every time, whoever else still has
/// a clone.
#[tokio::test]
async fn a_closed_store_has_written_everything_and_let_go_of_the_file() {
    let dir = temp_dir("close");
    let db = dir.join("amd.sqlite3");
    for i in 0..20 {
        let store = Store::open(&db).unwrap();
        let clone = store.clone();
        let before = i.to_string();
        let (written, ()) = tokio::join!(store.set_setting("round", &before), store.close());
        written.unwrap();

        let lock = std::fs::File::open(dir.join("amd.sqlite3.lock")).unwrap();
        lock.try_lock().unwrap();
        lock.unlock().unwrap();

        let late = clone.set_setting("round", "too late").await;
        assert!(matches!(late, Err(StoreError::Closed)), "{late:?}");
        clone.close().await; // once more does no harm

        // The next one has the file, whatever becomes of the old handles.
        let next = Store::open(&db).unwrap();
        drop((store, clone));
        assert_eq!(next.setting("round").await.unwrap(), Some(before));
        next.close().await;
    }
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

    // That it isn't waited for is tested in `lock.rs`, without a clock.
    assert_in_use(Store::open(&db), &db);

    other.kill().unwrap();
    let status = other.wait().unwrap();
    assert!(!status.success(), "it was killed, it did not end by itself");
    drop(Store::open(&db).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}
