//! What `shutdown` answers when the last save does not work out.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Core, CoreConfig, CoreError, CoreHandle, JobId, JobState};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

/// A database that takes new jobs and refuses every change to one, as on a
/// disk that has run full, until [`make_room`]. It is the first version of
/// the schema, and
///
/// ```sql
/// CREATE TRIGGER refuse_update BEFORE UPDATE ON jobs
/// WHEN NOT EXISTS (SELECT 1 FROM settings WHERE key = 'max_active')
/// BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;
/// CREATE TRIGGER refuse_delete BEFORE DELETE ON jobs
/// WHEN NOT EXISTS (SELECT 1 FROM settings WHERE key = 'max_active')
/// BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;
/// ```
const REFUSES_CHANGES: &[u8] = include_bytes!("fixtures/refuses-changes.sqlite3");

/// A config whose database is [`REFUSES_CHANGES`].
fn on_a_full_disk(dir: &TestDir) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.connections = 1;
    let database = dir.join("amd.sqlite3");
    std::fs::write(&database, REFUSES_CHANGES).unwrap();
    cfg.database = Some(database);
    cfg
}

/// From here on the database takes changes: it now has the setting that its
/// triggers look for.
async fn make_room(core: &CoreHandle) {
    core.set_max_active(3).await.unwrap();
}

fn assert_not_saved(answer: Result<(), CoreError>) {
    let Err(CoreError::NotSaved(why)) = &answer else {
        panic!("{answer:?}");
    };
    assert!(why.contains("disk is full"), "{why}");
    let words = answer.unwrap_err().to_string();
    assert!(words.contains("without saving everything"), "{words}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_last_save_that_fails_is_an_error_and_the_core_stops() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("shutdown-unsaved");
    let cfg = on_a_full_disk(&dir);

    // Nothing to save, nothing lost.
    let core = Core::spawn(cfg.clone()).await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    assert_not_saved(core.shutdown().await);

    assert!(matches!(core.list().await, Err(CoreError::Shutdown)));
    assert!(matches!(core.shutdown().await, Err(CoreError::Shutdown)));
}

struct Ended {
    completed: JobId,
    paused: JobId,
    removed: JobId,
    /// What the paused one had when it stopped.
    kept: u64,
}

/// Three downloads that have come to rest, none of which the database could
/// be told: one completed, one paused in the middle, one removed.
async fn three_ends(core: &CoreHandle, small: &Server, big: &Server) -> Ended {
    let completed = core.add(AddRequest::new(small.url())).await.unwrap();
    wait_for(core, completed, "completion", is(JobState::Completed)).await;
    let removed = core.add(AddRequest::new(small.url())).await.unwrap();
    wait_for(core, removed, "completion", is(JobState::Completed)).await;
    core.remove(removed, true).await.unwrap();

    let paused = core.add(AddRequest::new(big.url())).await.unwrap();
    wait_for(core, paused, "progress", |j| j.downloaded > 0).await;
    core.pause(paused).await.unwrap();
    let stopped = wait_for(core, paused, "the pause", is(JobState::Paused)).await;
    assert!(stopped.downloaded > 0);
    Ended {
        completed,
        paused,
        removed,
        kept: stopped.downloaded,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_failed_before_the_shutdown_is_an_error_too() {
    let small = serve(ServerConfig::new(100 * KIB)).await;
    let big = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&big);
    // Each of the three alone is reason enough.
    for end in ["completed", "paused", "removed"] {
        let dir = temp_dir(&format!("shutdown-{end}"));
        let core = Core::spawn(on_a_full_disk(&dir)).await.unwrap();
        let link = if end == "paused" { &big } else { &small };
        let id = core.add(AddRequest::new(link.url())).await.unwrap();
        if end == "paused" {
            wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
            core.pause(id).await.unwrap();
            wait_for(&core, id, "the pause", is(JobState::Paused)).await;
        } else {
            wait_for(&core, id, "completion", is(JobState::Completed)).await;
        }
        if end == "removed" {
            core.remove(id, true).await.unwrap();
        }
        assert_not_saved(core.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_saves_what_could_not_be_saved_before() {
    let small = serve(ServerConfig::new(100 * KIB)).await;
    let big = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&big);
    let dir = temp_dir("shutdown-made-up");
    let cfg = on_a_full_disk(&dir);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let ended = three_ends(&core, &small, &big).await;
    make_room(&core).await;
    let before = core.list().await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    let after = core.list().await.unwrap();
    assert_eq!(after.len(), 2);
    assert!(after.iter().all(|j| j.id != ended.removed));
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(after.id, before.id);
        assert_eq!(after.state, before.state);
        assert_eq!(after.dest, before.dest);
        assert_eq!(after.downloaded, before.downloaded);
        assert_eq!(after.total, before.total);
    }
    assert_eq!(after[0].id, ended.completed);

    // The paused one goes on from where it was.
    let_through(&big);
    let from = big.state.range_log.lock().unwrap().len();
    core.resume(ended.paused).await.unwrap();
    let done = wait_for(&core, ended.paused, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *big.body);
    let ranges = ranges_since(&big, from);
    let first = ranges.iter().map(|r| range_start(r)).min().unwrap();
    assert_eq!(first as u64, ended.kept, "{ranges:?}");
    core.shutdown().await.unwrap();
}
