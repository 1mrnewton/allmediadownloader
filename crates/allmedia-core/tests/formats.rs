//! A job's format: its own selector, and the choice that stays with it.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;

use allmedia_core::{AddRequest, Core, CoreError, CoreHandle, FailureKind, JobId, JobState};
use allmedia_extract::Url;
use allmedia_store::Store;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_job_downloads_the_format_its_own_selector_picks() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let small = server.add_file("/360.mp4", 100 * KIB, "\"small\"");
    let (low, high) = (server.url_for("/360.mp4"), server.url());
    let site = Site::new(move |url| {
        page(
            url,
            "Two sizes",
            vec![mp4("360", 360, low.clone()), mp4("720", 720, high.clone())],
        )
    });
    let dir = temp_dir("own-selector");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    assert_eq!(cfg.format, None, "the app wants the best");
    let core = Core::spawn(cfg).await.unwrap();
    let link = format!("{}/watch/1", server.base);

    let own = core
        .add(AddRequest {
            format: Some("b[height<=360]".into()),
            ..AddRequest::new(link.as_str())
        })
        .await
        .unwrap();
    let done = wait_for(&core, own, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *small);
    assert_eq!(done.details.format.as_deref(), Some("360p mp4"));

    // Without a selector of its own, a job takes what the app's picks.
    let default = core.add(AddRequest::new(link.as_str())).await.unwrap();
    let done = wait_for(&core, default, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));

    let before = core.list().await.unwrap().len();
    let refused = core
        .add(AddRequest {
            format: Some("b[height<=".into()),
            ..AddRequest::new(link.as_str())
        })
        .await;
    assert!(
        matches!(refused, Err(CoreError::InvalidFormat(_))),
        "{refused:?}"
    );
    let words = refused.unwrap_err().to_string();
    assert_eq!(words.matches("selector").count(), 1, "{words}");
    assert_eq!(
        core.list().await.unwrap().len(),
        before,
        "nothing was added"
    );
    core.shutdown().await.unwrap();
}

/// A selector of the job's own. The 1080p file that the page gains later
/// fits it too, and is better.
const OWN: &str = "b[height<=1080]";

/// Adds a page with one 720p file, the server's own, and pauses the job when
/// it has a part of it on disk. Returns the job and what it has downloaded.
/// Until then the server sends no more than the first 1 MiB.
async fn paused_part_way(core: &CoreHandle, server: &Server) -> (JobId, u64) {
    let hold = server.hold(server.url().path(), 1024 * KIB as u64);
    let link = format!("{}/watch/1", server.base);
    let id = core
        .add(AddRequest {
            format: Some(OWN.into()),
            ..AddRequest::new(link)
        })
        .await
        .unwrap();
    wait_for(core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(core, id, "pause", is(JobState::Paused)).await;
    assert_eq!(paused.details.format.as_deref(), Some("720p mp4"));
    server.cut_connections();
    hold.open();
    (id, paused.downloaded)
}

/// What the database holds about the job: its selector, the id of its
/// format, and all the rest.
async fn saved(database: &Path, id: JobId) -> (String, String, serde_json::Value) {
    let store = Store::open(database).unwrap();
    let job = store.get_job(id).await.unwrap().unwrap();
    let meta: serde_json::Value = serde_json::from_str(&job.meta.unwrap()).unwrap();
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    assert_eq!(meta["format"]["ids"].as_array().unwrap().len(), 1);
    (
        text(&meta["selector"]),
        text(&meta["format"]["ids"][0]),
        meta,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_job_takes_its_format_again_after_a_restart() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let file = server.url();
    let site = Site::new({
        let file = file.clone();
        move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())])
    });
    let dir = temp_dir("same-format");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = Some(1);
    cfg.extractors = site.registry();

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &server).await;
    core.shutdown().await.unwrap();
    drop(core);
    let database = dir.join("amd.sqlite3");
    let (selector, format, _) = saved(&database, id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));

    // The page now lists a better format, and lists it first. It is another
    // file; the job must not move to it.
    let better: Url = server.url_for("/1080.mp4");
    server.add_file("/1080.mp4", 3000 * KIB, "\"better\"");
    site.set(move |url| {
        page(
            url,
            "Clip",
            vec![
                mp4("1080", 1080, better.clone()),
                mp4("720", 720, file.clone()),
            ],
        )
    });
    let before = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(job(&core, id).await.state, JobState::Paused);
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(
        ranges_since(&server, before),
        [format!("bytes={had}-{}", 2048 * KIB - 1)],
        "the rest of the same file, and nothing of the other"
    );
    core.shutdown().await.unwrap();
    drop(core);
    let (selector, format, _) = saved(&database, id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_format_is_gone_fails_instead_of_switching() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let dir = temp_dir("format-gone");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = Some(1);
    cfg.extractors = site.registry();

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &server).await;
    core.shutdown().await.unwrap();
    drop(core);

    let other: Url = server.url_for("/1080.mp4");
    server.add_file("/1080.mp4", 3000 * KIB, "\"other\"");
    site.set(move |url| page(url, "Clip", vec![mp4("1080", 1080, other.clone())]));
    let requests = server
        .state
        .requests
        .load(std::sync::atomic::Ordering::SeqCst);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    core.resume(id).await.unwrap();
    let reason = expect_failure(&core, id, FailureKind::FormatGone).await;
    assert_eq!(
        reason,
        "the format this download started with (720p mp4) is no longer offered"
    );
    let failed = job(&core, id).await;
    assert_eq!(failed.downloaded, had, "what was downloaded is kept");
    assert_eq!(
        server
            .state
            .requests
            .load(std::sync::atomic::Ordering::SeqCst),
        requests,
        "the other format was not touched"
    );

    // Trying again does not change its mind either.
    core.resume(id).await.unwrap();
    expect_failure(&core, id, FailureKind::FormatGone).await;
    core.shutdown().await.unwrap();
    drop(core);

    // The kind of the failure is part of what is saved.
    let (selector, format, meta) = saved(&dir.join("amd.sqlite3"), id).await;
    assert_eq!((selector.as_str(), format.as_str()), (OWN, "720"));
    assert_eq!(meta["failure"], "format_gone");
}
