//! What `shutdown` answers when the last save does not work out, and that it
//! waits for no slow disk.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, FailureKind, JobId, JobState,
};
use allmedia_engine::slow_disk::{self, Slow, SlowDisk};
use allmedia_testkit::{Gate, Server, ServerConfig, serve};
use support::{av::*, *};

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
    cfg.connections = Some(1);
    let database = dir.join("amd.sqlite3");
    std::fs::write(&database, REFUSES_CHANGES).unwrap();
    cfg.database = Some(database);
    cfg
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

#[tokio::test(flavor = "multi_thread")]
async fn standing_still_tells_what_can_not_be_saved() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("still-unsaved");
    let cfg = on_a_full_disk(&dir);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    let answer = core.stand_still().await;
    assert!(matches!(answer, Err(CoreError::NotSaved(_))), "{answer:?}");

    // With room again it is saved, and goes on.
    make_room(&cfg);
    core.stand_still().await.unwrap();
    let_through(&server);
    core.go_on().await.unwrap();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;
    core.shutdown().await.unwrap();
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
    make_room(&cfg);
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

#[tokio::test(flavor = "multi_thread")]
async fn a_list_whose_items_cannot_be_saved_stays_one_job() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let items: Vec<_> = (1..=3)
        .map(|n| server.url_for(&format!("/{n}.bin")))
        .collect();
    for item in &items {
        server.add_file(item.path(), 10 * KIB, "\"item\"");
    }
    let site = Site::new(move |url| list(url, None, items.iter().map(link).collect()));
    let dir = temp_dir("list-unsaved");
    let mut cfg = on_a_full_disk(&dir);
    cfg.extractors = site.registry();

    // The items get their rows, and the list can't lose its own. Nor can the
    // items theirs, so these are found at the next start.
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let page = format!("{}/watch/list", server.base);
    let id = core.add(AddRequest::new(page)).await.unwrap();
    for _ in 0..2 {
        let why = expect_failure(&core, id, FailureKind::Disk).await;
        assert!(why.contains("couldn't save the items"), "{why}");
        assert_eq!(core.list().await.unwrap().len(), 1);
        core.resume(id).await.unwrap();
    }
    expect_failure(&core, id, FailureKind::Disk).await;
    assert_not_saved(core.shutdown().await);
    drop(core);

    let core = Core::spawn(cfg.clone()).await.unwrap();
    expect_failure(&core, id, FailureKind::Disk).await;
    assert_eq!(core.list().await.unwrap().len(), 1);

    make_room(&cfg);
    core.resume(id).await.unwrap();
    let all_done = |jobs: &[allmedia_core::JobView]| {
        jobs.len() == 3 && jobs.iter().all(|j| j.state == JobState::Completed)
    };
    let done = wait_for_list(&core, "three files", all_done).await;
    core.shutdown().await.unwrap();
    drop(core);
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(core.list().await.unwrap(), done);
    core.shutdown().await.unwrap();
}

/// Whoever has the answer may start the next core on the same database at
/// once, also in another process, which gets no wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn the_database_is_free_when_the_shutdown_is_answered() {
    let dir = temp_dir("shutdown-frees");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    // Not once: a file that is let go of a moment late is free often enough.
    for round in 0..50 {
        let core = Core::spawn(cfg.clone()).await.unwrap();
        let lock = std::fs::File::open(dir.join("amd.sqlite3.lock")).unwrap();
        assert!(lock.try_lock().is_err(), "held while the core runs");

        core.shutdown().await.unwrap();

        // The handle is still there, as in the apps.
        let free = lock.try_lock();
        assert!(free.is_ok(), "round {round}: {free:?}");
        drop(core);
    }
}

/// The app is told to quit twice at once, and something else is asked for at
/// that moment. The order in which these come to the core is another one each
/// time; that a call can end in each of them is tested with the core's own
/// tests, where it is forced.
#[tokio::test(flavor = "multi_thread")]
async fn calls_that_are_made_while_the_core_ends_all_end() {
    /// Only a call that never ends takes so long.
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("shutdown-calls");
    for round in 0..50 {
        let core = Core::spawn(config(&dir)).await.unwrap();
        let id = core.add(AddRequest::new(server.url())).await.unwrap();
        let at_once = std::sync::Arc::new(tokio::sync::Barrier::new(7));
        let call = |which: usize| {
            let (core, at_once) = (core.clone(), at_once.clone());
            let link = server.url().to_string();
            tokio::spawn(async move {
                at_once.wait().await;
                match which {
                    0 | 1 => core.shutdown().await,
                    2 => core.list().await.map(drop),
                    3 => core.inspect(&link).await.map(drop),
                    4 => core.remove(id, true).await.map(drop),
                    5 => core.add(AddRequest::new(link)).await.map(drop),
                    _ => core.pause_all().await,
                }
            })
        };
        for (which, call) in (0..7).map(call).collect::<Vec<_>>().into_iter().enumerate() {
            let ended = tokio::time::timeout(LIMIT, call).await;
            let ended = ended.unwrap_or_else(|_| panic!("round {round}: call {which} never ends"));
            let ended = ended.unwrap();
            if which < 2 {
                let is_known = matches!(ended, Ok(()) | Err(CoreError::Shutdown));
                assert!(is_known, "round {round}: {ended:?}");
            }
        }
        assert!(matches!(core.list().await, Err(CoreError::Shutdown)));
    }
}

const MIB: usize = 1024 * KIB;

/// A core with one download that stands still half-way, on a disk that is
/// busy with what it got so far.
struct OnSlowDisk {
    cfg: CoreConfig,
    server: Server,
    core: CoreHandle,
    id: JobId,
    disk: SlowDisk,
    gates: Vec<Gate>,
    /// The one of the files that the server holds first.
    body: std::sync::Arc<Vec<u8>>,
    dir: TestDir,
}

impl OnSlowDisk {
    /// Of one file, or of a video and its sound.
    async fn new(name: &str, parts: usize) -> Self {
        let server = serve(ServerConfig::new(KIB)).await;
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = Some(parts);
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.resume_on_start = false;
        let video = padded(fixture("h264.mp4"), 3 * MIB);
        let body = server.add_body("/v.mp4", video, "\"v\"");
        server.add_body("/a.m4a", padded(fixture("aac.m4a"), 3 * MIB), "\"a\"");
        let formats = vec![
            h264("v", 1080, server.url_for("/v.mp4")),
            aac("a", server.url_for("/a.m4a")),
        ];
        let site = Site::new(move |url| page(url, "Sunset", formats.clone()));
        cfg.extractors = site.registry();
        let gates: Vec<_> = ["/v.mp4", "/a.m4a"][..parts]
            .iter()
            .map(|path| server.hold(path, MIB as u64))
            .collect();

        let disk = slow_disk::hold(Slow::Sync, dir.join("downloads"));
        let core = Core::spawn(cfg.clone()).await.unwrap();
        let link = match parts {
            1 => server.url_for("/v.mp4"),
            _ => server.url_for("/watch/1"),
        };
        let mut events = core.subscribe();
        let id = core.add(AddRequest::new(link)).await.unwrap();
        // What the server sends is written. The list has only what is on the
        // disk for certain, which is nothing.
        while !matches!(events.recv().await.unwrap(), CoreEvent::Progress(all)
            if all[0].downloaded == (parts * MIB) as u64)
        {}
        disk.is_asked(parts).await;
        Self {
            cfg,
            server,
            core,
            id,
            disk,
            gates,
            body,
            dir,
        }
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.dir.join("downloads"))
    }
}

/// The disk is busy until the core has stopped, and longer: so this ends only
/// if the shutdown doesn't wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_does_not_wait_for_a_slow_disk() {
    for parts in [1, 2] {
        let s = OnSlowDisk::new(&format!("shutdown-slow-{parts}"), parts).await;
        s.core.shutdown().await.unwrap();

        // All that was received is known, though the disk has not said so.
        let core = Core::spawn(s.cfg.clone()).await.unwrap();
        let known = job(&core, s.id).await;
        assert_eq!(known.downloaded, (parts * MIB) as u64, "{parts}");
        let from = s.server.state.range_log.lock().unwrap().len();
        for gate in &s.gates {
            gate.open();
        }
        core.resume(s.id).await.unwrap();
        drop(s.disk);
        let done = wait_for(&core, s.id, "completion", is(JobState::Completed)).await;
        let made = std::fs::read(done.dest.unwrap()).unwrap();
        if parts == 1 {
            assert!(made == *s.body);
        } else {
            assert_eq!(movie(&made), joined());
        }
        let ranges = ranges_since(&s.server, from);
        let first = ranges.iter().map(|r| range_start(r)).filter(|at| *at > 0);
        assert_eq!(first.min(), Some(MIB), "{ranges:?}");
        core.shutdown().await.unwrap();
        assert_eq!(files_in(&s.dir.join("downloads")).len(), 1);
    }
}

/// Nothing of a download that is removed has to be on the disk.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_does_not_wait_for_a_slow_disk() {
    for parts in [1, 2] {
        for is_paused in [false, true] {
            for quits in [false, true] {
                let s = OnSlowDisk::new("removed-slow", parts).await;
                assert_ne!(s.files(), [""; 0]);
                if is_paused {
                    s.core.pause(s.id).await.unwrap();
                }
                s.core.remove(s.id, true).await.unwrap();
                if !quits {
                    wait_until("nothing is left", || s.files().is_empty()).await;
                }
                s.core.shutdown().await.unwrap();
                assert_eq!(s.files(), [""; 0], "{parts}, {is_paused}, {quits}");
                let core = Core::spawn(s.cfg.clone()).await.unwrap();
                assert!(core.list().await.unwrap().is_empty());
                core.shutdown().await.unwrap();
            }
        }
    }
}
