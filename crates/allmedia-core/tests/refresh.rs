//! A download link from a page stops working in the middle of a download:
//! the core looks at the page again and carries on with the fresh link.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use allmedia_core::{AddRequest, Core, CoreHandle, FailureKind, JobId, JobState};
use allmedia_extract::{ExtractError, Extraction, Url, types::FileInfo};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::files_in, *};

const SIZE: usize = 2048 * KIB;

/// A site whose page offers one format at whatever link `link` holds, the
/// way a site signs a new link at every visit.
fn site_with_link(link: &Arc<Mutex<Url>>) -> Site {
    let link = link.clone();
    Site::new(move |url| {
        let file = link.lock().unwrap().clone();
        page(url, "Clip", vec![mp4("720", 720, file)])
    })
}

/// A core with one job for a page of `site`, caught part-way through the
/// file.
async fn part_way(name: &str, server: &Server, site: &Site) -> (TestDir, CoreHandle, JobId) {
    hold_back(server);
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new(format!("{}/watch/1", server.base)))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    (dir, core, id)
}

/// The link the download runs on starts answering 403; the file itself is
/// now at `/signed-again.bin`.
fn expire_link(server: &Server) {
    *server.state.valid_path.lock().unwrap() = "/signed-again.bin".into();
    let_through(server);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_media_link_is_found_again_on_the_page() {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = site_with_link(&link);
    let (_dir, core, id) = part_way("refresh", &server, &site).await;
    assert_eq!(site.extractions(), 1);

    // The page hands out the new link from now on.
    *link.lock().unwrap() = server.url_for("/signed-again.bin");
    let before = server.state.range_log.lock().unwrap().len();
    expire_link(&server);

    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(done.downloaded, SIZE as u64);
    assert_eq!(site.extractions(), 2, "the page was looked at once more");
    assert!(
        !server.state.requests_to("/signed-again.bin").is_empty(),
        "the rest came from the fresh link"
    );
    let asked = ranges_since(&server, before);
    assert!(
        asked.iter().all(|r| range_start(r) > 0),
        "the download carried on; it did not start over ({asked:?})"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_link_to_another_file_fails_as_file_changed() {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = site_with_link(&link);
    let (_dir, core, id) = part_way("refresh-other-file", &server, &site).await;

    // The same format id now leads to other bytes (the uploader replaced
    // the video). Mixing the two would give a broken file.
    server.add_file("/replaced.bin", SIZE + 7, "\"other\"");
    *link.lock().unwrap() = server.url_for("/replaced.bin");
    expire_link(&server);

    let reason = expect_failure(&core, id, FailureKind::FileChanged).await;
    assert!(reason.contains("changed on the server"), "{reason}");
    assert_eq!(site.extractions(), 2);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_no_longer_answers_says_why_there_is_no_fresh_link() {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = site_with_link(&link);
    let (_dir, core, id) = part_way("refresh-refused", &server, &site).await;

    site.set(|_| Err(ExtractError::LoginRequired));
    expire_link(&server);
    let reason = expect_failure(&core, id, FailureKind::SignInNeeded).await;
    assert_eq!(reason, "this media requires signing in");
    let failed = job(&core, id).await;
    assert!(failed.downloaded > 0, "what was downloaded is kept");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_kept_of_media_that_becomes_protected() {
    // In the middle of the download, and during a pause.
    for paused in [false, true] {
        let server = serve(ServerConfig::new(SIZE)).await;
        let link = Arc::new(Mutex::new(server.url()));
        let site = site_with_link(&link);
        let name = format!("refresh-drm-{paused}");
        let (dir, core, id) = part_way(&name, &server, &site).await;
        let downloads = dir.join("downloads");
        if paused {
            core.pause(id).await.unwrap();
            wait_for(&core, id, "pause", is(JobState::Paused)).await;
        }
        assert!(!files_in(&downloads).is_empty());

        site.set(|_| Err(ExtractError::Drm));
        expire_link(&server);
        if paused {
            core.resume(id).await.unwrap();
        }
        expect_failure(&core, id, FailureKind::Drm).await;
        assert_eq!(files_in(&downloads), [""; 0], "paused: {paused}");
        assert_eq!(job(&core, id).await.downloaded, 0);
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_refuses_is_asked_once_for_all_connections() {
    let server = serve(ServerConfig::new(4 * SIZE)).await;
    hold_back(&server);
    let link = Arc::new(Mutex::new(server.url()));
    let site = site_with_link(&link);
    let dir = temp_dir("refresh-once");
    let mut cfg = config(&dir);
    cfg.connections = Some(4);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new(format!("{}/watch/1", server.base)))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;

    site.set(|_| Err(ExtractError::LoginRequired));
    expire_link(&server);
    expect_failure(&core, id, FailureKind::SignInNeeded).await;
    assert_eq!(site.extractions(), 2, "one look to start, one to refresh");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_format_that_left_the_page_mid_download_is_gone() {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = site_with_link(&link);
    let (_dir, core, id) = part_way("refresh-gone", &server, &site).await;

    let other = server.url_for("/signed-again.bin");
    site.set(move |url| page(url, "Clip", vec![mp4("1080", 1080, other.clone())]));
    expire_link(&server);
    expect_failure(&core, id, FailureKind::FormatGone).await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_link_to_a_shared_file_is_found_again() {
    let server = serve(ServerConfig::new(SIZE)).await;
    let link = Arc::new(Mutex::new(server.url()));
    let site = Site::new({
        let link = link.clone();
        move |url| {
            let file = link.lock().unwrap().clone();
            let shared = FileInfo::new(Site::ID, "Quarterly report.tar.gz", file, url.clone());
            Ok(Extraction::File(Box::new(shared)))
        }
    });
    let (_dir, core, id) = part_way("refresh-shared-file", &server, &site).await;

    *link.lock().unwrap() = server.url_for("/signed-again.bin");
    expire_link(&server);
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Quarterly report.tar.gz");
    assert_eq!(done.details.site.as_deref(), Some(Site::ID));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(site.extractions(), 2);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_link_that_expires_cannot_be_refreshed() {
    let server = serve(ServerConfig::new(SIZE)).await;
    hold_back(&server);
    let dir = temp_dir("refresh-plain");
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;

    expire_link(&server);
    let reason = expect_failure(&core, id, FailureKind::LinkExpired).await;
    assert!(reason.contains("expired"), "{reason}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direct_media_link_that_expires_fails_as_expired() {
    // The link is a video file, so "the page" that is looked at again is
    // the file itself, and it refuses that look too.
    let server = serve(ServerConfig::new(SIZE)).await;
    *server.state.valid_path.lock().unwrap() = "/clip.mp4".into();
    hold_back(&server);
    let dir = temp_dir("refresh-direct");
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    let running = wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    assert_eq!(running.details.site.as_deref(), Some("generic"));

    expire_link(&server);
    let reason = expect_failure(&core, id, FailureKind::LinkExpired).await;
    assert!(reason.contains("expired"), "{reason}");
    assert!(job(&core, id).await.downloaded > 0, "the progress is kept");
    core.shutdown().await.unwrap();
}
