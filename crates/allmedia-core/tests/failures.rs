//! Every way a download can fail ends with its own kind in the job's
//! details and with words in its state.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreError, CoreHandle, FailureKind, JobId, JobState,
};
use allmedia_extract::{
    ExtractError, Extraction,
    types::{FormatKind, Playlist, Protocol},
};
use allmedia_testkit::{Page, Server, ServerConfig, serve, serve_pages};
use support::*;

/// A core whose only site is `site`, and a job for one of its pages.
async fn job_for_page(name: &str, site: &Site) -> (TestDir, CoreHandle, JobId) {
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new("http://127.0.0.1:9/watch/1"))
        .await
        .unwrap();
    (dir, core, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_needed() {
    let site = Site::new(|_| Err(ExtractError::LoginRequired));
    let (_dir, core, id) = job_for_page("fail-sign-in", &site).await;
    let reason = expect_failure(&core, id, FailureKind::SignInNeeded).await;
    assert_eq!(reason, "this media requires signing in");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn not_found() {
    let site = Site::new(|_| Err(ExtractError::NotFound));
    let (_dir, core, id) = job_for_page("fail-not-found", &site).await;
    let reason = expect_failure(&core, id, FailureKind::NotFound).await;
    assert!(reason.contains("deleted"), "{reason}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn drm() {
    // The page is found and lists a file, but says it is protected: the
    // file must not be asked for.
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| {
        let mut info = media(url, "A film", vec![mp4("hd", 1080, file.clone())]);
        info.drm = true;
        Ok(Extraction::Media(Box::new(info)))
    });
    let (_dir, core, id) = job_for_page("fail-drm", &site).await;
    let reason = expect_failure(&core, id, FailureKind::Drm).await;
    assert!(reason.contains("DRM"), "{reason}");
    assert_eq!(
        job(&core, id).await.details.title.as_deref(),
        Some("A film")
    );
    assert_eq!(requests(&server), 0);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn media_that_is_only_a_dash_stream() {
    let site = Site::new(|url| {
        let mut dash = mp4("dash", 720, url.join("/manifest.mpd").unwrap());
        dash.protocol = Protocol::Dash;
        page(url, "Live show", vec![dash])
    });
    let (_dir, core, id) = job_for_page("fail-stream", &site).await;
    let reason = expect_failure(&core, id, FailureKind::NeedsStreams).await;
    assert!(reason.contains("stream"), "{reason}");
    // What the page told is kept although nothing could be downloaded.
    let details = job(&core, id).await.details;
    assert_eq!(details.title.as_deref(), Some("Live show"));
    assert_eq!(details.site.as_deref(), Some(Site::ID));
    assert_eq!(details.format, None);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn video_and_sound_that_only_ffmpeg_can_join() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| {
        let mut video = mp4("v", 1080, file.clone());
        video.kind = FormatKind::VideoOnly;
        let mut sound = mp4("a", 0, file.clone());
        sound.kind = FormatKind::AudioOnly;
        (sound.width, sound.height) = (None, None);
        video.vcodec = Some("vp09.00.50.08".into());
        (sound.ext, sound.acodec) = ("m4a".into(), Some("opus".into()));
        page(url, "Clip", vec![video, sound])
    });
    let (_dir, core, id) = job_for_page("fail-separate", &site).await;
    let reason = expect_failure(&core, id, FailureKind::NeedsFfmpeg).await;
    assert!(reason.contains("ffmpeg"), "{reason}");
    assert_eq!(requests(&server), 0, "neither part was downloaded");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_clip_downloads_its_video() {
    // No format has sound: the video file is all there is to the media.
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| {
        let mut video = mp4("v", 480, file.clone());
        video.kind = FormatKind::VideoOnly;
        page(url, "A loop", vec![video])
    });
    let (_dir, core, id) = job_for_page("silent-clip", &site).await;
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.format.as_deref(), Some("480p mp4, no sound"));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_with_nothing_in_it() {
    let site = Site::new(|url| {
        Ok(Extraction::Playlist(Playlist {
            extractor: Site::ID.into(),
            id: "1".into(),
            title: None,
            webpage_url: url.clone(),
            entries: Vec::new(),
            left_out: vec![],
        }))
    });
    let (_dir, core, id) = job_for_page("fail-empty-list", &site).await;
    let reason = expect_failure(&core, id, FailureKind::NoMedia).await;
    assert_eq!(reason, "there is nothing in this list");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_without_media() {
    // Through the generic extractor, which reads the page itself.
    let pages = serve_pages(vec![Page::new("/blog", "text/html", "<p>just words</p>")]).await;
    let dir = temp_dir("fail-no-media");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let id = core
        .add(AddRequest::new(format!("{pages}/blog")))
        .await
        .unwrap();
    let reason = expect_failure(&core, id, FailureKind::NoMedia).await;
    assert!(reason.contains("no video or audio"), "{reason}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reason_shows_no_more_of_a_link_than_its_path() {
    let page = Page::new("/blog?key=t0psecret", "text/html", "<p>just words</p>");
    let pages = serve_pages(vec![page]).await;
    let dir = temp_dir("fail-secret");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let with_login = pages.replace("http://", "http://me:hunter2@");
    for (path, kind) in [
        ("/blog", FailureKind::NoMedia),
        ("/gone.zip", FailureKind::Server),
    ] {
        let id = core
            .add(AddRequest::new(format!("{with_login}{path}?key=t0psecret")))
            .await
            .unwrap();
        let reason = expect_failure(&core, id, kind).await;
        assert!(reason.contains(&format!("{pages}{path}")), "{reason}");
        assert!(!reason.contains("t0psecret"), "{reason}");
        assert!(!reason.contains("hunter2"), "{reason}");
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_file_the_server_does_not_have() {
    let pages = serve_pages(Vec::new()).await;
    let dir = temp_dir("fail-404");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let id = core
        .add(AddRequest::new(format!("{pages}/gone.zip")))
        .await
        .unwrap();
    let reason = expect_failure(&core, id, FailureKind::Server).await;
    assert!(reason.contains("404"), "{reason}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_cannot_be_reached() {
    // A port nothing listens on: taken from the system, then given back.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dir = temp_dir("fail-refused");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let id = core
        .add(AddRequest::new(format!("http://127.0.0.1:{port}/file.zip")))
        .await
        .unwrap();
    expect_failure(&core, id, FailureKind::Network).await;
    core.shutdown().await.unwrap();
}

/// A server that gives each link out once: a second request for it gets
/// `status`. Returns the start of its links.
async fn serve_once(status: u16, mime: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut given = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match socket.read_u8().await {
                    Ok(byte) => request.push(byte),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8(request).unwrap();
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            let answer = if given.contains(&path) {
                format!("HTTP/1.1 {status} No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                given.push(path);
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: 4\r\n\
                     Connection: close\r\n\r\nabcd"
                )
            };
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    base
}

/// A config whose core asks as often as ever, and hardly waits in between.
/// The engine still does before it asks once more what a file is: 3.5 s
/// altogether.
fn without_patience(dir: &Path) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.waits.looks = [10, 20, 40].map(Duration::from_millis);
    cfg.waits.retry = Some(Duration::from_millis(10));
    cfg
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_works_only_once() {
    let dir = temp_dir("fail-once");
    let mut cfg = without_patience(&dir);
    cfg.max_active = Some(3);
    let core = Core::spawn(cfg).await.unwrap();
    let fails = async |status: u16, mime, name| {
        let base = serve_once(status, mime).await;
        let link = format!("{base}/{name}?token=x");
        let id = core.add(AddRequest::new(&link)).await.unwrap();
        let reason = expect_failure(&core, id, FailureKind::LinkExpired).await;
        assert!(reason.contains("only once"), "{reason}");
        assert!(reason.contains("fresh link"), "{reason}");
        assert_eq!(job(&core, id).await.dest, None);
        // Used up, it is refused at the first look like any dead link.
        core.resume(id).await.unwrap();
        let reason = expect_failure(&core, id, FailureKind::Server).await;
        assert!(reason.contains(&status.to_string()), "{reason}");
    };
    let inspected = async {
        let base = serve_once(403, "application/zip").await;
        match core.inspect(&format!("{base}/b.zip")).await {
            Err(CoreError::Failed(failure)) => {
                assert_eq!(failure.kind, FailureKind::LinkExpired);
                assert!(failure.message.contains("only once"), "{failure}");
            }
            other => panic!("{other:?}"),
        }
    };
    // Each waits for itself, so all at once.
    tokio::join!(
        fails(403, "application/zip", "a.zip"),
        fails(410, "application/zip", "a.zip"),
        fails(403, "video/mp4", "a.mp4"),
        inspected,
    );
    core.shutdown().await.unwrap();
}

/// The look at the link is the first to ask after a pause, and a server that
/// allows one connection turns it away while it counts the old one.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_still_counts_the_connection_before_a_pause() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let gate = server.hold("/file.bin", 300 * KIB as u64);
    let dir = temp_dir("fail-lingers");
    let mut cfg = without_patience(&dir);
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let link = server.url();
    let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    server.state.cap_status.store(403, Ordering::SeqCst);
    server.count_ended(3).await;

    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", |j| j.state == JobState::Paused).await;
    gate.open();
    core.resume(id).await.unwrap();
    wait_for(&core, id, "the file", |j| {
        assert!(!matches!(j.state, JobState::Failed { .. }), "{:?}", j.state);
        j.state == JobState::Completed
    })
    .await;
    // The look, the question what the file is and the download: each was the
    // first to ask after another one, and each was refused as often as the
    // core has patience for.
    assert_eq!(server.state.rejected.load(Ordering::SeqCst), 3 * 3);
    let dest = job(&core, id).await.dest.unwrap();
    assert!(std::fs::read(dest).unwrap() == *server.body);

    // One that is dead costs four requests, and says what the server said.
    server.count_ended(0).await;
    let before = requests(&server);
    let dead = server.url_for("/dead.bin");
    let id = core.add(AddRequest::new(dead.as_str())).await.unwrap();
    let reason = expect_failure(&core, id, FailureKind::Server).await;
    assert!(reason.contains("403"), "{reason}");
    assert_eq!(requests(&server) - before, 4);
    core.shutdown().await.unwrap();
}

/// The pause before a request is repeated is the one that the core was given.
/// Nothing is timed: another core, with the pause that an app has, repeats its
/// own requests three times in the meantime.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_asked_for_again_after_the_pause_that_was_set() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    server.add_file("/other.bin", 2048 * KIB, "\"other\"");
    hold_back(&server);
    let repeats = |path: &str| {
        let asked = server.state.requests_to(path);
        let ranges = asked.iter().filter_map(|request| request.header("range"));
        ranges.filter(|range| range_start(range) > 0).count()
    };
    let start = async |name: &str, path: &str, retry| {
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = Some(1);
        cfg.waits.retry = retry;
        let core = Core::spawn(cfg).await.unwrap();
        let link = server.url_for(path);
        let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
        wait_for(&core, id, "some of it", |j| j.downloaded > 0).await;
        (dir, core, id)
    };

    let hour = Some(Duration::from_secs(3600));
    let (_dir, patient, id) = start("fail-patient", "/file.bin", hour).await;
    let is_cut = || server.state.active_on("/file.bin") == 0;
    wait_until("the cut", is_cut).await;
    let (_other_dir, usual, _) = start("fail-usual", "/other.bin", None).await;
    wait_until("three repeats", || repeats("/other.bin") >= 3).await;

    assert_eq!(
        repeats("/file.bin"),
        0,
        "it did not wait as long as it was told"
    );
    let state = job(&patient, id).await.state;
    assert_eq!(state, JobState::Downloading);
    patient.shutdown().await.unwrap();
    usual.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_replaced_during_the_download() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("fail-replaced");
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;

    // The site publishes another file on the same link.
    server.replace_file(2048 * KIB, "\"v2\"");
    let_through(&server);
    let reason = expect_failure(&core, id, FailureKind::FileChanged).await;
    assert!(reason.contains("changed on the server"), "{reason}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_asks_for_an_hour_says_when_to_try_again() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    let gate = server.hold("/file.bin", 300 * KIB as u64);
    *server.state.retry_after.lock().unwrap() = "3600".into();
    let dir = temp_dir("fail-limited");
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    cfg.resume_on_start = false;
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;

    let now = || {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        i64::try_from(now.as_secs()).unwrap()
    };
    let before = now();
    server.answer_only(0);
    server.cut_connections();
    gate.open();
    let reason = expect_failure(&core, id, FailureKind::RateLimited).await;
    assert_eq!(reason, "127.0.0.1 is limiting downloads");
    assert_eq!(server.state.rejected.load(Ordering::SeqCst), 1);
    let failed = job(&core, id).await;
    assert!(failed.downloaded > 0);
    let facts = failed.details.facts.clone();
    assert_eq!(facts.status, Some(429));
    let retry_at = facts.retry_at.unwrap();
    assert!((before + 3600..=now() + 3601).contains(&retry_at));
    // That is over, and nothing waits for the server.
    assert_eq!(core.limited(), None);
    core.shutdown().await.unwrap();

    // All of that is there after a restart, and the download goes on.
    let core = Core::spawn(cfg).await.unwrap();
    let again = job(&core, id).await;
    assert_eq!(again.details.facts, facts);
    assert_eq!(again.downloaded, failed.downloaded);
    server.answer_only(None);
    let seen = server.state.range_log.lock().unwrap().len();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(done.details.facts.retry_at, None);
    let asked = ranges_since(&server, seen);
    assert!(asked.iter().all(|r| range_start(r) > 0), "{asked:?}");
    core.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_that_cannot_be_opened_keeps_its_progress() {
    use std::os::unix::fs::PermissionsExt;

    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("fail-read-only");
    let mut cfg = config(&dir);
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "pause", is(JobState::Paused)).await;
    let_through(&server);

    let part = dir.join("downloads/file.bin.amdpart");
    let writable = |on| {
        let mode = if on { 0o644 } else { 0o444 };
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    writable(false);
    core.resume(id).await.unwrap();
    expect_failure(&core, id, FailureKind::Disk).await;
    assert_eq!(job(&core, id).await.downloaded, paused.downloaded);

    writable(true);
    let before = server.state.range_log.lock().unwrap().len();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    let asked = ranges_since(&server, before);
    assert!(
        asked.iter().all(|r| range_start(r) > 0),
        "it carried on ({asked:?})"
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn trying_again_clears_the_kind() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let site = Site::new(|_| Err(ExtractError::RateLimited));
    let (_dir, core, id) = job_for_page("fail-then-fine", &site).await;
    expect_failure(&core, id, FailureKind::RateLimited).await;

    let file = server.url();
    site.set(move |url| page(url, "Clip", vec![mp4("sd", 480, file.clone())]));
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.failure, None);
    core.shutdown().await.unwrap();
}

fn requests(server: &Server) -> usize {
    server
        .state
        .requests
        .load(std::sync::atomic::Ordering::SeqCst)
}
