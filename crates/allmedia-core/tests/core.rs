//! End-to-end tests of the core against the local test server.

#![allow(clippy::unwrap_used)]

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreEvent, CoreHandle, JobId, JobState, JobView,
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
    types::FileInfo,
};
use allmedia_net::{NetConfig, RetryPolicy};
use allmedia_store::Store;
use allmedia_testkit::{Page, Server, ServerConfig, serve, serve_pages};

const KIB: usize = 1024;

/// A folder for one test, inside the build's `target/` folder so nothing is
/// written elsewhere on the machine. It is deleted when the test passes and
/// kept for a look when it fails.
struct TestDir(PathBuf);

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn temp_dir(name: &str) -> TestDir {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("core-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TestDir(dir)
}

fn config(dir: &Path) -> CoreConfig {
    let mut c = CoreConfig::new(dir.join("downloads"));
    c.connections = 4;
    c.progress_interval = Duration::from_millis(20);
    c.save_interval = Duration::from_millis(50);
    c.net = NetConfig {
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        ..NetConfig::default()
    };
    c
}

async fn job(core: &CoreHandle, id: JobId) -> JobView {
    core.list()
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
}

/// Polls until `f` holds for the job, or panics after 10 s.
async fn wait_for(
    core: &CoreHandle,
    id: JobId,
    what: &str,
    f: impl Fn(&JobView) -> bool,
) -> JobView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let j = job(core, id).await;
        if f(&j) {
            return j;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {j:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn is(state: JobState) -> impl Fn(&JobView) -> bool {
    move |j| j.state == state
}

/// Polls until `f` holds, or panics after 10 s.
async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Makes the server cut every download connection after 300 KiB. The engine
/// tries a cut connection again five times, so a connection whose piece of
/// the file is 2048 KiB or more saves some progress and never reaches the
/// end; the download would fail after about 15 s, past a test's own time
/// limit. A test can so catch a download part-way without depending on
/// timing. The cut is above the engine's write buffer (256 KiB), so every
/// try gets bytes to disk.
fn hold_back(server: &Server) {
    server.state.drop_after.store(300 * KIB, Ordering::SeqCst);
    server.state.drops_left.store(usize::MAX, Ordering::SeqCst);
}

/// Ends [`hold_back`]: connections run to the end again.
fn let_through(server: &Server) {
    server.state.drops_left.store(0, Ordering::SeqCst);
}

/// The first byte of a `Range` header value such as `bytes=100-199`.
fn range_start(range: &str) -> usize {
    let (start, _) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    start.parse().unwrap()
}

/// The ranges asked for since `from` (an earlier length of the server's
/// range log), without the one-byte probes.
fn ranges_since(server: &Server, from: usize) -> Vec<String> {
    server.state.range_log.lock().unwrap()[from..]
        .iter()
        .filter(|r| *r != "bytes=0-0")
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_and_reports_events() {
    let server = serve(ServerConfig::new(600 * KIB)).await;
    let dir = temp_dir("basic");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let mut events = core.subscribe();

    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;

    let dest = done.dest.clone().unwrap();
    assert_eq!(dest, dir.join("downloads").join("file.bin"));
    assert_eq!(std::fs::read(&dest).unwrap(), *server.body);
    assert_eq!(done.downloaded, 600 * KIB as u64);
    assert!(!dest.with_extension("bin.amdpart").exists());

    let mut seen = Vec::new();
    while let Ok(ev) = events.try_recv() {
        seen.push(match ev {
            CoreEvent::Added(_) => "added",
            CoreEvent::Changed(v) => match v.state {
                JobState::Probing => "probing",
                JobState::Downloading => "downloading",
                JobState::Completed => "completed",
                _ => "other",
            },
            _ => continue,
        });
    }
    assert_eq!(seen, ["added", "probing", "downloading", "completed"]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_and_resume_continue_the_same_file() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("pause");
    let mut cfg = config(&dir);
    cfg.connections = 1;
    let core = Core::spawn(cfg).await.unwrap();

    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "pause", is(JobState::Paused)).await;
    assert!(paused.downloaded > 0, "paused with saved progress");
    assert!(paused.downloaded < 2048 * KIB as u64);

    let_through(&server);
    let before = server.state.range_log.lock().unwrap().len();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    // With one connection a resume is one request, from the first missing
    // byte to the end; starting over would ask from byte 0. The check is on
    // the ranges asked for, not on bytes served: looking at the link again
    // before a resume opens a plain request whose body is dropped, and how
    // much of it the server had already written differs from run to run.
    assert_eq!(
        ranges_since(&server, before),
        [format!("bytes={}-{}", paused.downloaded, 2048 * KIB - 1)]
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_before_the_download_starts_keeps_saved_progress() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("early-failure");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = 1;
    let core = Core::spawn(cfg.clone()).await.unwrap();

    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "pause", is(JobState::Paused)).await;
    assert!(paused.downloaded > 0 && paused.downloaded < 2048 * KIB as u64);

    // The server refuses the link, so the next attempt fails before any
    // byte is asked for. What was saved must survive that.
    *server.state.valid_path.lock().unwrap() = "/moved.bin".into();
    core.resume(id).await.unwrap();
    let failed = wait_for(&core, id, "failure", |j| {
        matches!(j.state, JobState::Failed { .. })
    })
    .await;
    assert_eq!(failed.downloaded, paused.downloaded);
    assert_eq!(failed.total, paused.total);
    core.shutdown().await.unwrap();
    drop(core);

    let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
    let saved = store.list_jobs().await.unwrap().remove(0);
    assert_eq!(saved.downloaded, paused.downloaded);
    assert!(saved.resume.is_some(), "the resume data is still stored");
    drop(store);

    // The link works again: the retry continues where the pause left off.
    *server.state.valid_path.lock().unwrap() = "/file.bin".into();
    let_through(&server);
    let before = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    let asked = ranges_since(&server, before);
    assert!(!asked.is_empty());
    assert!(
        asked.iter().all(|r| !r.starts_with("bytes=0-")),
        "the retry fetched only the rest ({asked:?})"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn queue_respects_max_active() {
    let server = serve(ServerConfig::new(256 * KIB)).await;
    let dir = temp_dir("queue");
    let mut cfg = config(&dir);
    cfg.max_active = 2;
    cfg.connections = 1;
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();

    // Added paused and released together: the queue then picks its two in
    // one step, however fast the first download is.
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(
            core.add(AddRequest {
                paused: true,
                ..AddRequest::new(server.url().as_str())
            })
            .await
            .unwrap(),
        );
    }
    core.resume_all().await.unwrap();
    for id in &ids {
        wait_for(&core, *id, "completion", is(JobState::Completed)).await;
    }

    // The events tell every state each job went through, in order, so they
    // show how many were running at once at any moment.
    let mut active = HashSet::new();
    let mut most = 0;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Changed(j) = event {
            if j.state.is_active() {
                active.insert(j.id);
            } else {
                active.remove(&j.id);
            }
            most = most.max(active.len());
        }
    }
    assert_eq!(most, 2, "two at once, never more");

    // Same name four times: each got its own file.
    let mut names: Vec<_> = core
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["file (1).bin", "file (2).bin", "file (3).bin", "file.bin"]
    );
    for j in core.list().await.unwrap() {
        assert_eq!(std::fs::read(j.dest.unwrap()).unwrap(), *server.body);
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_all_starts_no_job() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    // The server is slow to answer, so the first job is still finding out
    // what its link is (and holds the only slot) when everything is paused.
    server.state.header_delay_ms.store(30_000, Ordering::SeqCst);
    let dir = temp_dir("pause-all");
    let mut cfg = config(&dir);
    cfg.max_active = 1;
    let core = Core::spawn(cfg).await.unwrap();

    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(
            core.add(AddRequest::new(server.url().as_str()))
                .await
                .unwrap(),
        );
    }
    wait_until("the first job's request", || {
        server.state.requests.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(job(&core, ids[0]).await.state, JobState::Probing);

    let mut events = core.subscribe();
    core.pause_all().await.unwrap();
    for id in &ids {
        assert_eq!(job(&core, *id).await.state, JobState::Paused);
    }
    // Pausing the first job frees the slot, but the jobs behind it are being
    // paused too: none of them may be started just to be stopped again.
    let mut started = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Changed(j) = event
            && j.state.is_active()
        {
            started.push(j.id);
        }
    }
    assert!(started.is_empty(), "pause_all started {started:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        server.state.requests.load(Ordering::SeqCst),
        1,
        "only the job that was already running asked the server anything"
    );

    server.state.header_delay_ms.store(0, Ordering::SeqCst);
    core.resume_all().await.unwrap();
    for id in ids {
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_a_probing_job_starts_the_next_one() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    server.state.header_delay_ms.store(30_000, Ordering::SeqCst);
    let dir = temp_dir("pause-probing");
    let mut cfg = config(&dir);
    cfg.max_active = 1;
    let core = Core::spawn(cfg).await.unwrap();

    let first = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let second = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_until("the first job's request", || {
        server.state.requests.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(job(&core, second).await.state, JobState::Queued);

    server.state.header_delay_ms.store(0, Ordering::SeqCst);
    core.pause(first).await.unwrap();
    assert_eq!(job(&core, first).await.state, JobState::Paused);
    wait_for(&core, second, "completion", is(JobState::Completed)).await;
    assert_eq!(job(&core, first).await.state, JobState::Paused);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_restores_jobs_and_finishes_them() {
    // Four connections, each with a 2048 KiB piece of the file: held back,
    // none of them gets to the end of its piece.
    const PIECE: usize = 2048 * KIB;
    let server = serve(ServerConfig::new(4 * PIECE)).await;
    hold_back(&server);
    let dir = temp_dir("restart");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let running = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let parked = core
        .add(AddRequest {
            paused: true,
            filename: Some("later.bin".into()),
            ..AddRequest::new(server.url().as_str())
        })
        .await
        .unwrap();
    wait_for(&core, running, "saved progress", |j| j.downloaded > 0).await;
    core.shutdown().await.unwrap();
    drop(core);

    let_through(&server);
    let before = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    let jobs = core.list().await.unwrap();
    assert_eq!(
        jobs.iter().map(|j| j.id).collect::<Vec<_>>(),
        [running, parked]
    );
    assert_eq!(job(&core, parked).await.state, JobState::Paused);

    let done = wait_for(
        &core,
        running,
        "completion after restart",
        is(JobState::Completed),
    )
    .await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(job(&core, parked).await.state, JobState::Paused);
    // A download that starts over asks for whole pieces. One that continues
    // asks for the rest of a piece, from somewhere inside it.
    let asked = ranges_since(&server, before);
    assert!(
        asked.iter().any(|r| !range_start(r).is_multiple_of(PIECE)),
        "the restart continued inside a piece ({asked:?})"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_deletes_files_when_asked() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("remove");
    let core = Core::spawn(config(&dir)).await.unwrap();

    let keep = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let kept = wait_for(&core, keep, "completion", is(JobState::Completed))
        .await
        .dest
        .unwrap();
    let gone = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let deleted = wait_for(&core, gone, "completion", is(JobState::Completed))
        .await
        .dest
        .unwrap();

    core.remove(keep, false).await.unwrap();
    core.remove(gone, true).await.unwrap();
    assert!(core.list().await.unwrap().is_empty());
    assert!(kept.exists(), "removing from the list keeps the file");
    assert!(!deleted.exists(), "delete_files removes it");
    assert!(matches!(
        core.remove(gone, true).await,
        Err(allmedia_core::CoreError::NoSuchJob(_))
    ));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_running_download_cleans_up() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("remove-running");
    let mut cfg = config(&dir);
    cfg.connections = 1;
    let core = Core::spawn(cfg).await.unwrap();

    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let dest = wait_for(&core, id, "saved progress", |j| j.downloaded > 0)
        .await
        .dest
        .unwrap();
    let part = dest.with_file_name("file.bin.amdpart");
    assert!(part.exists(), "part-way: there is partial data to clean up");
    core.remove(id, true).await.unwrap();
    assert!(core.list().await.unwrap().is_empty());

    wait_until("the partial file to be deleted", || !part.exists()).await;
    assert!(!dest.exists());
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_with_files_deletes_a_file_that_finishes_meanwhile() {
    // The file arrives in one read. With a speed limit of its own size per
    // second, the engine then waits most of a second before it writes those
    // bytes, and a pause in that time can no longer stop it from finishing.
    // That is the moment the removal is sent.
    let server = serve(ServerConfig::new(2 * KIB)).await;
    let dir = temp_dir("remove-finishing");
    let mut cfg = config(&dir);
    cfg.connections = 1;
    let core = Core::spawn(cfg).await.unwrap();
    core.set_speed_limit(2 * KIB as u64).await.unwrap();

    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    let dest = wait_for(&core, id, "download start", is(JobState::Downloading))
        .await
        .dest
        .unwrap();
    let part = dest.with_file_name("file.bin.amdpart");
    wait_until("the request for the file", || {
        !ranges_since(&server, 0).is_empty()
    })
    .await;
    // The server answers at once; give the bytes time to reach the engine.
    tokio::time::sleep(Duration::from_millis(100)).await;
    core.remove(id, true).await.unwrap();
    assert!(core.list().await.unwrap().is_empty());

    // Whether the download finished, as arranged, or was stopped in time
    // after all: nothing of it may stay in the folder.
    wait_until("the file and its partial data to be deleted", || {
        !part.exists() && !dest.exists()
    })
    .await;
    core.shutdown().await.unwrap();
    assert!(!part.exists() && !dest.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_are_reported_and_retryable() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("fail");
    let core = Core::spawn(config(&dir)).await.unwrap();

    let id = core
        .add(AddRequest::new(server.url_for("/missing").as_str()))
        .await
        .unwrap();
    let failed = wait_for(&core, id, "failure", |j| {
        matches!(j.state, JobState::Failed { .. })
    })
    .await;
    let JobState::Failed { reason } = failed.state else {
        unreachable!()
    };
    assert!(reason.contains("403"), "{reason}");

    assert!(core.add(AddRequest::new("ftp://x.test/a")).await.is_err());
    assert!(core.add(AddRequest::new("not a link")).await.is_err());
    assert!(core.pause(id).await.is_err(), "can't pause a failed job");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_persist() {
    let dir = temp_dir("settings");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();
    core.set_speed_limit(500 * KIB as u64).await.unwrap();
    core.set_max_active(5).await.unwrap();
    assert!(
        matches!(events.recv().await.unwrap(), CoreEvent::Settings(s) if s.speed_limit == 500 * KIB as u64)
    );
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    let s = core.settings().await.unwrap();
    assert_eq!((s.speed_limit, s.max_active), (500 * KIB as u64, 5));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_download_their_media() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let video = server.url();
    let pages = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html",
            format!(
                r#"<meta property="og:title" content="Sunset: Part 1">
                   <meta property="og:video" content="{video}">
                   <meta property="og:video:type" content="video/mp4">"#
            ),
        ),
        Page::new(
            "/live",
            "text/html",
            r#"<video src="/stream/index.m3u8"></video>"#,
        ),
        Page::new("/blog", "text/html", "<p>just words</p>"),
    ])
    .await;
    let dir = temp_dir("pages");
    let core = Core::spawn(config(&dir)).await.unwrap();

    // The media's title names the file; the bytes come from the video link.
    let id = core
        .add(AddRequest::new(format!("{pages}/watch")))
        .await
        .unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Sunset_ Part 1.mp4");
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);

    for (path, want) in [("/live", "stream"), ("/blog", "no video or audio")] {
        let id = core
            .add(AddRequest::new(format!("{pages}{path}")))
            .await
            .unwrap();
        let failed = wait_for(&core, id, "failure", |j| {
            matches!(j.state, JobState::Failed { .. })
        })
        .await;
        let JobState::Failed { reason } = failed.state else {
            unreachable!()
        };
        assert!(reason.contains(want), "{path}: {reason}");
    }
    core.shutdown().await.unwrap();
}

/// Stands in for a cloud site: a `/share/...` link is a page, and the file
/// it shares lives at another link under its own name.
struct Share {
    file: Url,
    size: u64,
}

impl Extractor for Share {
    fn id(&self) -> &'static str {
        "share"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/share/")
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let mut file = FileInfo::new(
                "share",
                "Quarterly report.tar.gz",
                self.file.clone(),
                url.clone(),
            );
            file.size = Some(self.size);
            Ok(Extraction::File(Box::new(file)))
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_found_by_an_extractor_download_under_their_own_name() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let dir = temp_dir("shared-file");
    let mut c = config(&dir);
    let mut registry = Registry::new();
    registry.add(Share {
        file: server.url(),
        size: server.body.len() as u64,
    });
    registry.set_fallback(Generic);
    c.extractors = registry;
    let core = Core::spawn(c).await.unwrap();

    // The share link itself is never fetched: the bytes come from the link
    // the extractor found, and the name is the file's own.
    let before = server.state.requests.load(Ordering::SeqCst);
    let id = core
        .add(AddRequest::new(format!("{}/share/abc123", server.base)))
        .await
        .unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Quarterly report.tar.gz");
    assert_eq!(done.total, Some(server.body.len() as u64));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert!(server.state.requests.load(Ordering::SeqCst) > before);
    core.shutdown().await.unwrap();
}

/// Stands in for an extractor with a bug: it panics instead of answering.
struct Broken;

impl Extractor for Broken {
    fn id(&self) -> &'static str {
        "broken"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/broken/")
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        _url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move { panic!("an extractor bug, made up for this test") })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crashing_job_fails_and_frees_its_queue_slot() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("crash");
    let mut c = config(&dir);
    c.max_active = 1;
    let mut registry = Registry::new();
    registry.add(Broken);
    registry.set_fallback(Generic);
    c.extractors = registry;
    let core = Core::spawn(c).await.unwrap();

    // One slot: the second job can only start once the first has let go.
    let broken = core
        .add(AddRequest::new(format!("{}/broken/1", server.base)))
        .await
        .unwrap();
    let behind = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();

    let failed = wait_for(&core, broken, "failure", |j| {
        matches!(j.state, JobState::Failed { .. })
    })
    .await;
    let JobState::Failed { reason } = failed.state else {
        unreachable!()
    };
    assert!(reason.contains("internal error"), "{reason}");
    let done = wait_for(&core, behind, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);

    // It is an ordinary failed job: it can be tried again, and fails again
    // without getting stuck.
    core.resume(broken).await.unwrap();
    wait_for(&core, broken, "second failure", |j| {
        matches!(j.state, JobState::Failed { .. })
    })
    .await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_format_selectors_are_rejected() {
    let dir = temp_dir("selector");
    let mut c = config(&dir);
    c.format = "b[height<=".into();
    assert!(Core::spawn(c).await.is_err());
}
