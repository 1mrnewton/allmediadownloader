//! What `JobView::details` tells about a job, and that it is still there
//! after a restart.

#![allow(clippy::unwrap_used)]

mod support;

use std::{sync::atomic::Ordering, time::Duration};

use allmedia_core::{
    AddRequest, Core, CoreEvent, FailureKind, Inspection, JobDetails, JobState, LeftOut,
    LeftOutReason,
};
use allmedia_extract::{ExtractError, Extraction, types::Thumbnail};
use allmedia_store::{JobRecord, Store};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use support::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_media_job_keeps_what_the_page_told() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let file = server.url();
    let thumbnail = server.url_for("/thumb.jpg");
    let site = Site::new({
        let thumbnail = thumbnail.clone();
        move |url| {
            let mut info = media(url, "Sunset: Part 1", vec![mp4("hd", 1080, file.clone())]);
            info.duration_ms = Some(61_000);
            info.thumbnails = vec![Thumbnail {
                url: thumbnail.clone(),
                width: Some(640),
                height: Some(360),
            }];
            Ok(Extraction::Media(Box::new(info)))
        }
    });
    let dir = temp_dir("details");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();

    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let id = core
        .add(AddRequest::new(format!("{}/watch/1", server.base)))
        .await
        .unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Sunset_ Part 1.mp4");
    let d = &done.details;
    assert_eq!(d.title.as_deref(), Some("Sunset: Part 1"));
    assert_eq!(d.site.as_deref(), Some(Site::ID));
    assert_eq!(d.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(d.thumbnail.as_deref(), Some(thumbnail.as_str()));
    assert_eq!(d.duration_ms, Some(61_000));
    assert_eq!(d.format.as_deref(), Some("1080p mp4"));
    assert_eq!(d.failure, None);
    assert_eq!(d.queue_position, None);
    let completed_at = d.completed_at.unwrap();
    assert!(completed_at >= started, "{completed_at} < {started}");

    // The title is shown as soon as the page has been read, before the
    // download starts.
    let mut titled_while_probing = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Changed(j) = event
            && j.state == JobState::Probing
            && j.details.title.is_some()
        {
            titled_while_probing = true;
            assert_eq!(j.details.format.as_deref(), Some("1080p mp4"));
        }
    }
    assert!(titled_while_probing);
    core.shutdown().await.unwrap();
    drop(core);

    // Nothing of it is asked of the site again: it comes from the database.
    let looked = site.extractions();
    let core = Core::spawn(cfg).await.unwrap();
    let again = job(&core, id).await;
    assert_eq!(again, done);
    assert_eq!(site.extractions(), looked);
    core.shutdown().await.unwrap();
}

/// A playlist under DRM.
fn protected_stream() -> String {
    const KEY: &str =
        r#"METHOD=SAMPLE-AES,URI="skd://k/1",KEYFORMAT="com.apple.streamingkeydelivery""#;
    format!("#EXTM3U\n#EXT-X-KEY:{KEY}\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n")
}

/// The page of a protected film whose trailer is free: the job is the trailer,
/// and says so for as long as it is in the list.
#[tokio::test(flavor = "multi_thread")]
async fn the_only_video_that_can_be_had_says_what_became_of_the_others() {
    let film = protected_stream();
    let html = r#"<title>Film</title><video title="The film" src="/film.m3u8"></video>
                  <video title="Trailer" src="/trailer.mp4"></video>"#;
    let base = serve_pages(vec![
        Page::new("/watch", "text/html", html),
        Page::new("/film.m3u8", "application/vnd.apple.mpegurl", film),
        Page::new("/trailer.mp4", "video/mp4", "the trailer"),
    ])
    .await;
    let link = format!("{base}/watch");
    let dir = temp_dir("details-left-out");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let is_film = |left_out: &[LeftOut]| {
        let [film] = left_out else {
            panic!("{left_out:?}");
        };
        assert_eq!((&*film.id, film.index), ("/film.m3u8", 0));
        assert_eq!(film.reason, LeftOutReason::Protected);
        assert_eq!(film.message, ExtractError::Drm.to_string());
    };

    let looked = core.inspect(&link).await.unwrap();
    let Inspection::Media { info, .. } = looked else {
        panic!("no media: {looked:?}");
    };
    is_film(&info.left_out);
    let id = core.add(AddRequest::new(&link)).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Trailer.mp4");
    assert_eq!(
        std::fs::read(done.dest.as_ref().unwrap()).unwrap(),
        b"the trailer"
    );
    is_film(&done.details.left_out);
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(job(&core, id).await, done);
    core.shutdown().await.unwrap();
}

/// The trailer is in a player on another page, which has a protected video of
/// its own. There is one job, and it names both that are missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_video_in_a_player_elsewhere_says_what_both_pages_left_out() {
    let hls = "application/vnd.apple.mpegurl";
    let player = r#"<video title="Trailer" src="/trailer.mp4"></video>
                    <video title="Bonus" src="/bonus.m3u8"></video>"#;
    let other = serve_pages(vec![
        Page::new("/player", "text/html", player),
        Page::new("/bonus.m3u8", hls, protected_stream()),
        Page::new("/trailer.mp4", "video/mp4", "the trailer"),
    ])
    .await;
    let html = format!(
        r#"<title>Film</title><script type="application/ld+json">[
            {{"@type":"VideoObject","name":"The film","contentUrl":"/film.m3u8"}},
            {{"@type":"VideoObject","name":"Trailer","embedUrl":"{other}/player"}}]</script>"#
    );
    let base = serve_pages(vec![
        Page::new("/watch", "text/html", html),
        Page::new("/film.m3u8", hls, protected_stream()),
    ])
    .await;
    let dir = temp_dir("details-left-out-twice");
    let core = Core::spawn(config(&dir)).await.unwrap();

    let id = core.add(AddRequest::new(format!("{base}/watch"))).await;
    let id = id.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Trailer.mp4");
    let file = std::fs::read(done.dest.as_ref().unwrap()).unwrap();
    assert_eq!(file, b"the trailer");
    let missing = done.details.left_out.iter();
    let missing: Vec<_> = missing.map(|m| (&*m.id, m.index, m.reason)).collect();
    let why = LeftOutReason::Protected;
    assert_eq!(missing, [("/film.m3u8", 0, why), ("/bonus.m3u8", 2, why)]);
    assert_eq!(core.list().await.unwrap().len(), 1);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_jobs_know_their_place() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    // The server is slow to answer: the first job holds the only slot.
    server.state.header_delay_ms.store(30_000, Ordering::SeqCst);
    let dir = temp_dir("queue-position");
    let mut cfg = config(&dir);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();

    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(
            core.add(AddRequest::new(server.url().as_str()))
                .await
                .unwrap(),
        );
    }
    let places = |jobs: Vec<allmedia_core::JobView>| -> Vec<Option<usize>> {
        jobs.iter().map(|j| j.details.queue_position).collect()
    };
    assert_eq!(job(&core, ids[0]).await.state, JobState::Probing);
    assert_eq!(
        places(core.list().await.unwrap()),
        [None, Some(1), Some(2), Some(3)],
        "the running job has no place; the one behind two others is third"
    );
    assert_eq!(job(&core, ids[3]).await.details.queue_position, Some(3));

    // A job ahead leaves the queue: the ones behind it move up, and the UIs
    // are told about each of them although their state did not change.
    let mut events = core.subscribe();
    core.pause(ids[1]).await.unwrap();
    assert_eq!(
        places(core.list().await.unwrap()),
        [None, None, Some(1), Some(2)]
    );
    let mut told = Vec::new();
    while told.len() < 3 {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("not every job was told its place");
        if let CoreEvent::Changed(j) = event.unwrap() {
            told.push((j.id, j.state, j.details.queue_position));
        }
    }
    assert_eq!(
        told,
        [
            (ids[1], JobState::Paused, None),
            (ids[2], JobState::Queued, Some(1)),
            (ids[3], JobState::Queued, Some(2)),
        ]
    );

    // Back in the queue, it keeps its place in the list's order.
    core.resume(ids[1]).await.unwrap();
    assert_eq!(
        places(core.list().await.unwrap()),
        [None, Some(1), Some(2), Some(3)]
    );
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_from_before_the_details_loads_and_its_jobs_run() {
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("old-database");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));

    // Jobs as the app wrote them before it kept anything about them, and
    // one whose saved knowledge cannot be read at all.
    let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
    let queued = JobRecord::new(server.url().as_str(), dir.join("downloads"));
    let mut paused = JobRecord::new(server.url().as_str(), dir.join("downloads"));
    paused.state = JobState::Paused;
    let mut failed = JobRecord::new(server.url().as_str(), dir.join("downloads"));
    failed.state = JobState::Failed {
        reason: "server returned 500".into(),
    };
    let mut garbled = JobRecord::new(server.url().as_str(), dir.join("downloads"));
    garbled.meta = Some("{not json".into());
    for rec in [&queued, &paused, &failed, &garbled] {
        assert!(rec.meta.is_none() || rec.id == garbled.id);
        store.insert_job(rec.clone()).await.unwrap();
    }
    drop(store);

    let core = Core::spawn(cfg).await.unwrap();
    let jobs = core.list().await.unwrap();
    assert_eq!(jobs.len(), 4);
    let old = job(&core, failed.id).await;
    assert_eq!(
        old.details,
        {
            let mut d = JobDetails::default();
            d.host = Some("127.0.0.1".into());
            d.folder = Some(dir.join("downloads"));
            d
        },
        "a failure from before has words but no kind"
    );
    assert!(matches!(old.state, JobState::Failed { .. }));

    core.resume_all().await.unwrap();
    core.resume(failed.id).await.unwrap();
    for id in [queued.id, paused.id, failed.id, garbled.id] {
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
        assert!(done.details.completed_at.is_some());
        assert_eq!(done.details.title, None, "a plain file has no title");
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_without_a_file_yet_has_a_readable_name() {
    // Takes connections and never says a word, so no server names the file.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", silent.local_addr().unwrap());
    let dir = temp_dir("readable-name");
    let mut cfg = config(&dir);
    cfg.max_active = Some(1);
    cfg.net.read_timeout = std::time::Duration::from_millis(300);
    let core = Core::spawn(cfg).await.unwrap();

    // The first job holds the only slot while the second waits.
    let first = core
        .add(AddRequest::new(format!("{base}/first.bin")))
        .await
        .unwrap();
    let id = core
        .add(AddRequest::new(format!("{base}/A%20long%20title.mp4")))
        .await
        .unwrap();
    let queued = job(&core, id).await;
    assert_eq!(queued.state, JobState::Queued);
    assert_eq!(queued.name, "A long title.mp4");

    core.remove(first, false).await.unwrap();
    expect_failure(&core, id, FailureKind::Network).await;
    assert_eq!(job(&core, id).await.name, "A long title.mp4");
    core.shutdown().await.unwrap();
}
