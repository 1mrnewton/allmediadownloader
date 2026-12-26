//! What could not be written to the database is written later, while the core
//! runs: an app that is cut off after that has lost nothing.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use allmedia_core::{AddRequest, Core, CoreConfig, FailureKind, JobId, JobState};
use allmedia_testkit::{ServerConfig, serve};
use rusqlite::{Connection, OptionalExtension};
use support::*;

/// A database that takes new jobs and refuses every change to one, until it
/// has the setting `max_active`. `shutdown.rs` says how it was made.
const REFUSES_CHANGES: &[u8] = include_bytes!("fixtures/refuses-changes.sqlite3");

fn with_database(dir: &TestDir) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg
}

/// The database as another program sees it.
fn beside(cfg: &CoreConfig) -> Connection {
    Connection::open(cfg.database.as_deref().unwrap()).unwrap()
}

#[derive(Debug, PartialEq)]
struct Row {
    state: String,
    downloaded: u64,
    is_begun: bool,
}

fn row(db: &Connection, id: JobId) -> Option<Row> {
    db.query_row(
        "SELECT state, downloaded, resume IS NOT NULL FROM jobs WHERE id = ?1",
        [id.to_string()],
        |row| {
            Ok(Row {
                state: row.get(0)?,
                downloaded: row.get::<_, i64>(1)?.unsigned_abs(),
                is_begun: row.get(2)?,
            })
        },
    )
    .optional()
    .unwrap()
}

/// Polls the database until it says `want` of the job. The core waits for a
/// lock for 5 s, and up to a minute between two tries.
async fn wait_for_row(db: &Connection, id: JobId, want: Option<Row>) {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let row = row(db, id);
        if row == want {
            return;
        }
        assert!(Instant::now() < deadline, "{row:?} is not {want:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What an app that is cut off now leaves of its database, for another core.
/// The core that has it stays: nobody asks it for anything any more.
fn cut_off(cfg: &CoreConfig, dir: &Path) -> CoreConfig {
    let database = cfg.database.as_deref().unwrap();
    std::fs::create_dir_all(dir).unwrap();
    for end in ["", "-wal"] {
        let name = format!("amd.sqlite3{end}");
        let from = database.with_file_name(&name);
        if from.exists() {
            std::fs::copy(from, dir.join(name)).unwrap();
        }
    }
    CoreConfig {
        database: Some(dir.join("amd.sqlite3")),
        ..cfg.clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_finished_while_the_database_was_locked_is_not_downloaded_again() {
    const SIZE: usize = 2048 * KIB;
    let server = serve(ServerConfig::new(SIZE)).await;
    hold_back(&server);
    let dir = temp_dir("unsaved-locked");
    let cfg = with_database(&dir);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;

    let other = beside(&cfg);
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let_through(&server);
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    let told = row(&other, id).unwrap();
    assert!(!told.state.contains("completed"), "{told:?}");
    other.execute_batch("COMMIT").unwrap();

    let saved = Row {
        state: r#"{"state":"completed"}"#.into(),
        downloaded: SIZE as u64,
        is_begun: false,
    };
    wait_for_row(&other, id, Some(saved)).await;
    // Written later, and as of when it was.
    let finished = done.details.completed_at;
    assert!(finished.is_some());
    assert_eq!(job(&core, id).await.details.completed_at, finished);
    let cut = cut_off(&cfg, &dir.join("cut"));

    let requests = server.state.requests.load(Ordering::SeqCst);
    let again = Core::spawn(cut).await.unwrap();
    let after = job(&again, id).await;
    assert_eq!(after.state, JobState::Completed);
    assert_eq!(after.dest, done.dest);
    assert_eq!(after.downloaded, SIZE as u64);
    assert_eq!(after.details.completed_at, finished);
    let file = std::fs::read(done.dest.unwrap()).unwrap();
    assert!(file == *server.body);
    // One that was to run again would have begun before this one ends.
    let other = serve(ServerConfig::new(KIB)).await;
    let next = again.add(AddRequest::new(other.url())).await.unwrap();
    wait_for(&again, next, "completion", is(JobState::Completed)).await;
    assert_eq!(server.state.requests.load(Ordering::SeqCst), requests);
    again.shutdown().await.unwrap();
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn every_change_a_full_disk_refused_is_saved_when_there_is_room() {
    let small = serve(ServerConfig::new(100 * KIB)).await;
    let big = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&big);
    let dir = temp_dir("unsaved-full");
    let mut cfg = with_database(&dir);
    cfg.connections = 1;
    std::fs::write(cfg.database.as_deref().unwrap(), REFUSES_CHANGES).unwrap();

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let completed = core.add(AddRequest::new(small.url())).await.unwrap();
    wait_for(&core, completed, "completion", is(JobState::Completed)).await;
    let removed = core.add(AddRequest::new(small.url())).await.unwrap();
    wait_for(&core, removed, "completion", is(JobState::Completed)).await;
    core.remove(removed, true).await.unwrap();
    let paused = core.add(AddRequest::new(big.url())).await.unwrap();
    wait_for(&core, paused, "progress", |j| j.downloaded > 0).await;
    core.pause(paused).await.unwrap();
    let stopped = wait_for(&core, paused, "the pause", is(JobState::Paused)).await;

    let db = beside(&cfg);
    assert!(row(&db, removed).is_some());
    // Room, without a word to the core.
    db.execute(
        "INSERT INTO settings (key, value) VALUES ('max_active', '3')",
        [],
    )
    .unwrap();
    wait_for_row(&db, removed, None).await;
    let saved = |state: &str, downloaded, is_begun| {
        Some(Row {
            state: format!(r#"{{"state":"{state}"}}"#),
            downloaded,
            is_begun,
        })
    };
    wait_for_row(&db, completed, saved("completed", 100 * KIB as u64, false)).await;
    wait_for_row(&db, paused, saved("paused", stopped.downloaded, true)).await;

    let cut = cut_off(&cfg, &dir.join("cut"));
    let again = Core::spawn(cut).await.unwrap();
    let states: Vec<_> = again.list().await.unwrap();
    let states: Vec<_> = states.into_iter().map(|j| (j.id, j.state)).collect();
    let want = [(completed, JobState::Completed), (paused, JobState::Paused)];
    assert_eq!(states, want);
    again.shutdown().await.unwrap();
    core.shutdown().await.unwrap();
}

/// The empty file that keeps the name of a download that did not fit. It can
/// go only when the database knows, and then it does go.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_could_not_be_given_back_is_given_back_later() {
    for by_shutdown in [false, true] {
        let server = serve(ServerConfig::new(100 * KIB)).await;
        server.state.announced_len.store(1 << 50, Ordering::SeqCst);
        let dir = temp_dir("unsaved-name");
        let mut cfg = with_database(&dir);
        if by_shutdown {
            // Nobody else comes to do it.
            cfg.save_interval = Duration::from_secs(3600);
        }
        let core = Core::spawn(cfg.clone()).await.unwrap();
        let request = AddRequest {
            paused: true,
            ..AddRequest::new(server.url())
        };
        let id = core.add(request).await.unwrap();

        let other = beside(&cfg);
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        core.resume(id).await.unwrap();
        expect_failure(&core, id, FailureKind::Disk).await;
        let part = dir.join("downloads/file.bin.amdpart");
        assert!(part.exists(), "nobody may take the name yet");
        other.execute_batch("COMMIT").unwrap();

        if by_shutdown {
            core.shutdown().await.unwrap();
            assert!(!part.exists());
        } else {
            let deadline = Instant::now() + Duration::from_secs(90);
            while part.exists() {
                assert!(Instant::now() < deadline, "it is still there");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            core.shutdown().await.unwrap();
        }
        drop(core);

        // Another download has got the name, and keeps it.
        std::fs::write(&part, "theirs").unwrap();
        server.state.announced_len.store(0, Ordering::SeqCst);
        let core = Core::spawn(cfg).await.unwrap();
        core.resume(id).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert!(std::fs::read(done.dest.unwrap()).unwrap() == *server.body);
        assert_eq!(std::fs::read(&part).unwrap(), b"theirs");
        core.shutdown().await.unwrap();
    }
}
