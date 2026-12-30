//! Looking at a link without downloading it.
//!
//! Only `allmedia_core`'s own names are used for what `inspect` answers
//! with: an app reads the result without depending on the extractor crates.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::Ordering;

use allmedia_core::{
    AddRequest, Core, CoreError, CoreEvent, FailureKind, Inspection, JobState, Protocol,
};
use allmedia_extract::{
    ExtractError, Extraction,
    types::{FileInfo, Playlist},
};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use support::*;
use tokio::sync::broadcast;

/// Whether nothing was told about a job. How much room is left on the disk is
/// told as soon as that is known.
fn assert_no_job(events: &mut broadcast::Receiver<CoreEvent>) {
    while let Ok(event) = events.try_recv() {
        assert!(matches!(event, CoreEvent::Conditions(_)), "{event:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn media_comes_with_the_format_a_download_takes() {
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
    let dir = temp_dir("inspect-media");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    // The app's own choice, not the best: the answer must follow it.
    cfg.format = Some("b[height<=360]".into());
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let link = format!("{}/watch/1", server.base);

    let Inspection::Media { info, pick, .. } = core.inspect(&link).await.unwrap() else {
        panic!("not media");
    };
    assert_eq!(info.title, "Two sizes");
    assert_eq!(info.formats.len(), 2, "every format is listed");
    let pick = pick.unwrap();
    assert_eq!(pick.ids, ["360"]);
    assert_eq!(pick.label, "360p mp4");

    // Looking is not adding: no job, no event, no byte of the media.
    assert!(core.list().await.unwrap().is_empty());
    assert_no_job(&mut events);
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 0);

    // A download of the same link takes exactly that format.
    let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.format.as_deref(), Some(pick.label.as_str()));
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *small);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn media_that_cannot_be_downloaded_comes_with_the_failure() {
    let site = Site::new(|url| {
        let mut dash = mp4("dash", 720, url.join("/manifest.mpd").unwrap());
        dash.protocol = Protocol::Dash;
        page(url, "Live show", vec![dash])
    });
    let dir = temp_dir("inspect-stream");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();

    let looked = core.inspect("http://127.0.0.1:9/watch/1").await.unwrap();
    let Inspection::Media { info, pick, .. } = looked else {
        panic!("not media");
    };
    assert_eq!(info.title, "Live show");
    assert_eq!(info.formats[0].protocol, Protocol::Dash);
    let failure = pick.unwrap_err();
    assert_eq!(failure.kind, FailureKind::NeedsStreams);
    assert!(failure.message.contains("stream"), "{failure}");

    // The same words and kind a download of it ends with.
    let id = core
        .add(AddRequest::new("http://127.0.0.1:9/watch/1"))
        .await
        .unwrap();
    let reason = expect_failure(&core, id, FailureKind::NeedsStreams).await;
    assert_eq!(reason, failure.message);

    // A protected media is told apart the same way.
    site.set(|url| {
        let mut info = media(url, "A film", vec![mp4("hd", 1080, url.clone())]);
        info.drm = true;
        Ok(Extraction::Media(Box::new(info)))
    });
    let looked = core.inspect("http://127.0.0.1:9/watch/1").await.unwrap();
    let Inspection::Media { pick, .. } = looked else {
        panic!("not media");
    };
    assert_eq!(pick.unwrap_err().kind, FailureKind::Drm);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_file_comes_with_its_name_and_size() {
    let server = serve(ServerConfig {
        content_disposition: Some("attachment; filename=\"Setup 2.1.zip\"".into()),
        ..ServerConfig::new(300 * KIB)
    })
    .await;
    let dir = temp_dir("inspect-plain");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let mut events = core.subscribe();

    let looked = core.inspect(server.url().as_str()).await.unwrap();
    let Inspection::Plain {
        name,
        size,
        resumable,
        url,
        ..
    } = looked
    else {
        panic!("not a plain file: {looked:?}");
    };
    assert_eq!(name, "Setup 2.1.zip");
    assert_eq!(size, Some(300 * KIB as u64));
    assert!(resumable);
    assert_eq!(url, server.url());

    assert!(core.list().await.unwrap().is_empty());
    assert_no_job(&mut events);
    // One look at what the link is and one byte to learn its size; no part
    // of the file is asked for.
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 2);
    assert!(ranges_since(&server, 0).is_empty());
    assert!(!dir.join("downloads").exists(), "nothing was written");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_files_and_lists_come_as_they_are() {
    let site = Site::new(|url| {
        if url.path().ends_with("/file") {
            let mut file = FileInfo::new(
                Site::ID,
                "notes.pdf",
                url.join("/cdn/notes.pdf").unwrap(),
                url.clone(),
            );
            file.size = Some(42);
            Ok(Extraction::File(Box::new(file)))
        } else {
            Ok(Extraction::Playlist(Playlist {
                extractor: Site::ID.into(),
                id: "album".into(),
                title: Some("Holiday".into()),
                webpage_url: url.clone(),
                entries: Vec::new(),
                left_out: vec![],
            }))
        }
    });
    let dir = temp_dir("inspect-file-list");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();

    match core.inspect("http://127.0.0.1:9/watch/file").await.unwrap() {
        Inspection::File(file) => {
            assert_eq!(file.name, "notes.pdf");
            assert_eq!(file.size, Some(42));
        }
        other => panic!("not a file: {other:?}"),
    }
    match core
        .inspect("http://127.0.0.1:9/watch/album")
        .await
        .unwrap()
    {
        Inspection::Playlist(list) => assert_eq!(list.title.as_deref(), Some("Holiday")),
        other => panic!("not a list: {other:?}"),
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_cannot_be_looked_at_fails_with_its_kind() {
    let pages = serve_pages(vec![Page::new("/blog", "text/html", "<p>just words</p>")]).await;
    let site = Site::new(|url| {
        if url.path().ends_with("/crash") {
            panic!("an extractor bug, made up for this test");
        }
        Err(ExtractError::LoginRequired)
    });
    let dir = temp_dir("inspect-fails");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();

    let kind = |result: Result<Inspection, CoreError>| match result {
        Err(CoreError::Failed(failure)) => {
            assert!(failure.message.contains(' '), "{failure:?}");
            failure.kind
        }
        other => panic!("not a failure with a kind: {other:?}"),
    };
    let private = core.inspect("http://127.0.0.1:9/watch/1").await;
    assert_eq!(kind(private), FailureKind::SignInNeeded);
    let words = core.inspect(&format!("{pages}/blog")).await;
    assert_eq!(kind(words), FailureKind::NoMedia);
    let missing = core.inspect(&format!("{pages}/gone.zip")).await;
    assert_eq!(kind(missing), FailureKind::Server);
    // A crash in an extractor is an answer, and the core lives on.
    let crash = core.inspect("http://127.0.0.1:9/watch/crash").await;
    assert_eq!(kind(crash), FailureKind::Internal);

    for bad in ["not a link", "note: buy milk", "file:///etc/hosts", ""] {
        let refused = core.inspect(bad).await;
        assert!(matches!(refused, Err(CoreError::InvalidUrl(_))), "{bad}");
        let refused = core.add(AddRequest::new(bad)).await;
        assert!(matches!(refused, Err(CoreError::InvalidUrl(_))), "{bad}");
    }
    // There is no page behind it. It can be added, if it names a torrent.
    let magnet = " MAGNET:?xt=urn:btih:abc ";
    let refused = core.inspect(magnet).await;
    assert!(matches!(
        refused,
        Err(CoreError::UnsupportedLink { scheme: "magnet" })
    ));
    let refused = core.add(AddRequest::new(magnet)).await;
    assert!(matches!(refused, Err(CoreError::InvalidUrl(_))));
    for (link, kind) in [
        ("ftp://x.test/a", "ftp"),
        ("ftps://bob:hunter2@x.test/a", "ftps"),
    ] {
        for refused in [
            core.inspect(link).await.map(|_| ()),
            core.add(AddRequest::new(link)).await.map(|_| ()),
        ] {
            let Err(e @ CoreError::UnsupportedLink { scheme }) = refused else {
                panic!("{link}: {refused:?}")
            };
            assert_eq!(scheme, kind);
            assert_eq!(e.to_string(), format!("{kind} links aren't supported yet"));
        }
    }
    assert!(core.list().await.unwrap().is_empty());
    assert_no_job(&mut events);
    core.shutdown().await.unwrap();
    assert!(matches!(
        core.inspect("http://127.0.0.1:9/watch/1").await,
        Err(CoreError::Shutdown)
    ));
}
