//! A job's format: its own selector, and the choice that stays with it.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Core, CoreError, FailureKind, JobState};
use allmedia_extract::Url;
use allmedia_store::Store;
use allmedia_testkit::{ServerConfig, serve};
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
    assert_eq!(
        cfg.format,
        allmedia_core::DEFAULT_FORMAT,
        "the app wants the best"
    );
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
    assert_eq!(
        core.list().await.unwrap().len(),
        before,
        "nothing was added"
    );
    core.shutdown().await.unwrap();
}

/// A page with one 720p file, part of which a paused job has on disk when
/// the core stops. Returns the job and what it had downloaded.
async fn paused_part_way(
    core: &allmedia_core::CoreHandle,
    link: &str,
) -> (allmedia_core::JobId, u64) {
    let id = core.add(AddRequest::new(link)).await.unwrap();
    wait_for(core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(core, id, "pause", is(JobState::Paused)).await;
    assert_eq!(paused.details.format.as_deref(), Some("720p mp4"));
    (id, paused.downloaded)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_job_takes_its_format_again_after_a_restart() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let file = server.url();
    let site = Site::new({
        let file = file.clone();
        move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())])
    });
    let dir = temp_dir("same-format");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = 1;
    cfg.extractors = site.registry();
    let link = format!("{}/watch/1", server.base);

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &link).await;
    core.shutdown().await.unwrap();
    drop(core);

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
    let_through(&server);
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
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_format_is_gone_fails_instead_of_switching() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let dir = temp_dir("format-gone");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.connections = 1;
    cfg.extractors = site.registry();
    let link = format!("{}/watch/1", server.base);

    let core = Core::spawn(cfg.clone()).await.unwrap();
    let (id, had) = paused_part_way(&core, &link).await;
    core.shutdown().await.unwrap();
    drop(core);

    let other: Url = server.url_for("/1080.mp4");
    server.add_file("/1080.mp4", 3000 * KIB, "\"other\"");
    site.set(move |url| page(url, "Clip", vec![mp4("1080", 1080, other.clone())]));
    let_through(&server);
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
    let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
    let saved = store.get_job(id).await.unwrap().unwrap();
    let meta: serde_json::Value = serde_json::from_str(&saved.meta.unwrap()).unwrap();
    assert_eq!(meta["failure"], "format_gone");
    assert_eq!(meta["format"]["ids"][0], "720");
}
