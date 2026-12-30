//! The headers that came with a link (a browser's cookie, the page it was
//! on) reach the link's own server, for the page and for the media, and no
//! other server. Another port is another server.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use allmedia_core::{AddRequest, Core, Inspection, JobState};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
};
use allmedia_testkit::{
    Page, PageServer, RequestRecord, ServerConfig, serve, serve_pages, serve_pages_logged,
};
use support::*;

const COOKIE: &str = "sid=t0psecret";
const REFERER: &str = "https://forum.example/thread/7";

fn given() -> Vec<(String, String)> {
    [
        ("Cookie", COOKIE),
        ("Referer", REFERER),
        // Of the browser's own request; harmful in ours.
        ("Host", "forum.example"),
        ("Range", "bytes=5-9"),
        ("Accept-Encoding", "br"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .to_vec()
}

fn with_headers(url: impl Into<String>) -> AddRequest {
    AddRequest {
        headers: given(),
        ..AddRequest::new(url)
    }
}

fn page_with(video: &str) -> String {
    format!(
        r#"<meta property="og:title" content="Clip">
           <meta property="og:video" content="{video}">
           <meta property="og:video:type" content="video/mp4">"#
    )
}

/// At least one request, and each of them carries both headers.
fn assert_carries(requests: &[RequestRecord]) {
    assert!(!requests.is_empty());
    for r in requests {
        assert_eq!(r.header("cookie"), Some(COOKIE), "{r:?}");
        assert_eq!(r.header("referer"), Some(REFERER), "{r:?}");
        assert_ne!(r.header("host"), Some("forum.example"), "{r:?}");
        assert_ne!(r.header("range"), Some("bytes=5-9"), "{r:?}");
        assert_ne!(r.header("accept-encoding"), Some("br"), "{r:?}");
    }
}

/// At least one request, and none of them carries anything that was given.
fn assert_carries_nothing(requests: &[RequestRecord]) {
    assert!(!requests.is_empty());
    for r in requests {
        assert_eq!(r.header("cookie"), None, "{r:?}");
        assert_ne!(r.header("referer"), Some(REFERER), "{r:?}");
    }
}

fn log(server: &PageServer) -> Vec<RequestRecord> {
    server.request_log.lock().unwrap().clone()
}

/// Reads pages whose text is the link to their video, and says nothing about
/// headers.
struct Reader;

impl Extractor for Reader {
    fn id(&self) -> &'static str {
        "reader"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/watch/")
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let (_, text) = cx.get_text(url, &[]).await?;
            page(url, "Clip", vec![mp4("720", 720, url.join(&text).unwrap())])
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn they_reach_the_page_and_its_media_on_the_first_server_only() {
    let second = serve_pages_logged(vec![Page::new("/clip.mp4", "video/mp4", "second")]).await;
    let elsewhere = format!("{}/clip.mp4", second.base);
    let first = serve_pages_logged(vec![
        Page::new("/watch/here", "text/html", "/clip.mp4"),
        Page::new("/watch/there", "text/html", elsewhere.clone()),
        // Reads as a video link, and the video is on the other server.
        Page::redirect("/moved", &elsewhere),
        Page::new("/clip.mp4", "video/mp4", "first"),
    ])
    .await;
    let dir = temp_dir("headers-two-servers");
    let mut cfg = config(&dir);
    let mut registry = Registry::new();
    registry.add(Reader);
    registry.set_fallback(Generic);
    cfg.extractors = registry;
    let core = Core::spawn(cfg).await.unwrap();

    for (path, body) in [
        ("/watch/here", "first"),
        ("/watch/there", "second"),
        ("/moved", "second"),
    ] {
        let id = core
            .add(with_headers(format!("{}{path}", first.base)))
            .await
            .unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(std::fs::read_to_string(done.dest.unwrap()).unwrap(), body);
        assert_carries(&first.requests_to(path));
    }
    assert_carries(&first.requests_to("/clip.mp4"));
    assert_carries(&log(&first));
    assert_carries_nothing(&log(&second));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_header_the_extractor_sets_for_the_media_wins() {
    // The generic extractor sends the page as the `Referer` of its media.
    let pages = serve_pages_logged(vec![
        Page::new("/watch", "text/html", page_with("/clip.mp4")),
        Page::new("/clip.mp4", "video/mp4", "video"),
    ])
    .await;
    let dir = temp_dir("headers-extractor");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let link = format!("{}/watch", pages.base);
    let id = core.add(with_headers(&link)).await.unwrap();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;

    assert_carries(&pages.requests_to("/watch"));
    let media = pages.requests_to("/clip.mp4");
    assert!(!media.is_empty());
    for r in media {
        let sent: Vec<_> = r
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("referer"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(sent, [link.as_str()]);
        assert_eq!(r.header("cookie"), Some(COOKIE));
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_file_gets_all_of_them() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let dir = temp_dir("headers-plain");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let id = core.add(with_headers(server.url())).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_carries(&server.state.request_log.lock().unwrap());
    core.shutdown().await.unwrap();
}

/// A site that lets nobody at its files who did not come through its link: the
/// redirect sets a cookie, and the file is refused without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_media_file_behind_a_redirect_that_sets_a_cookie() {
    let server = serve(ServerConfig::new(KIB)).await;
    let clip = server.add_file("/files/clip.mp4", 3000 * KIB, "\"c\"");
    server.set_header("/files/clip.mp4", "Content-Type", "video/mp4");
    server.require_cookie("/files/clip.mp4", "pass=1");
    let link = server.redirect("/get", "/files/clip.mp4");
    server.set_header("/get", "Set-Cookie", "pass=1; Path=/; HttpOnly");
    let dir = temp_dir("headers-pass");
    let core = Core::spawn(config(&dir)).await.unwrap();

    let looked = core.inspect(link.as_str()).await.unwrap();
    let Inspection::Media { info, .. } = looked else {
        panic!("no media: {looked:?}");
    };
    // What it is called and how large it is: known from the file itself.
    assert_eq!(info.title, "clip");
    assert_eq!(info.formats[0].filesize, Some(clip.len() as u64));
    assert_eq!(info.formats[0].ext, "mp4");

    // Stopped on the way, so that a second run finds the way by itself.
    let gate = server.hold("/files/clip.mp4", 32 * KIB as u64);
    let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
    wait_for(&core, id, "some of it", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    wait_for(&core, id, "pause", is(JobState::Paused)).await;
    gate.open();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "clip.mp4");
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *clip);
    core.shutdown().await.unwrap();
}

/// The user name and the password in a link are for every request for the file.
#[tokio::test(flavor = "multi_thread")]
async fn a_media_file_behind_a_link_with_a_login() {
    let server = serve(ServerConfig::new(KIB)).await;
    let clip = server.add_file("/clip.mp4", 300 * KIB, "\"c\"");
    server.set_header("/clip.mp4", "Content-Type", "video/mp4");
    let mut link = server.require_basic_auth("/clip.mp4", "user", "word");
    link.set_username("user").unwrap();
    link.set_password(Some("word")).unwrap();
    let dir = temp_dir("headers-login");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let id = core.add(AddRequest::new(link.as_str())).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "clip.mp4");
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *clip);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_without_a_download_uses_them_too() {
    let file = serve(ServerConfig::new(64 * KIB)).await;
    let pages = serve_pages_logged(vec![Page::new(
        "/watch",
        "text/html",
        page_with("/clip.mp4"),
    )])
    .await;
    let dir = temp_dir("headers-inspect");
    let core = Core::spawn(config(&dir)).await.unwrap();

    let link = format!("{}/watch", pages.base);
    let looked = core.inspect_with(&link, given()).await.unwrap();
    assert!(matches!(looked, Inspection::Media { .. }), "{looked:?}");
    assert_carries(&log(&pages));

    let link = file.url();
    let looked = core.inspect_with(link.as_str(), given()).await.unwrap();
    assert!(
        matches!(looked, Inspection::Plain { size: Some(n), .. } if n == 64 * KIB as u64),
        "{looked:?}"
    );
    assert_carries(&file.state.request_log.lock().unwrap());
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refreshed_link_follows_the_same_rule() {
    const SIZE: usize = 2048 * KIB;
    let first = serve(ServerConfig::new(SIZE)).await;
    // The same file (its bytes and ETag are the same) on another server.
    let second = serve(ServerConfig::new(SIZE)).await;
    for (name, fresh) in [
        ("headers-refresh-same", first.url_for("/signed-again.bin")),
        ("headers-refresh-other", second.url()),
    ] {
        *first.state.valid_path.lock().unwrap() = "/file.bin".into();
        hold_back(&first);
        let link = Arc::new(Mutex::new(first.url()));
        let site = Site::new({
            let link = link.clone();
            move |url| {
                let file = link.lock().unwrap().clone();
                page(url, "Clip", vec![mp4("720", 720, file)])
            }
        });
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = Some(1);
        cfg.extractors = site.registry();
        let core = Core::spawn(cfg).await.unwrap();
        let id = core
            .add(with_headers(format!("{}/watch/1", first.base)))
            .await
            .unwrap();
        wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;

        *link.lock().unwrap() = fresh;
        *first.state.valid_path.lock().unwrap() = "/signed-again.bin".into();
        let_through(&first);
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *first.body);
        core.shutdown().await.unwrap();
    }
    assert_carries(&first.state.requests_to("/signed-again.bin"));
    assert_carries(&first.state.request_log.lock().unwrap());
    assert_carries_nothing(&second.state.request_log.lock().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_without_headers_sends_none() {
    // The rule above would hold trivially if the test server lost headers
    // or the core made some up.
    let pages = serve_pages(vec![Page::new("/x.zip", "application/zip", "zip")]).await;
    let server = serve(ServerConfig::new(64 * KIB)).await;
    let dir = temp_dir("headers-none");
    let core = Core::spawn(config(&dir)).await.unwrap();
    for link in [format!("{pages}/x.zip"), server.url().to_string()] {
        let id = core.add(AddRequest::new(link)).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    assert_carries_nothing(&server.state.request_log.lock().unwrap());
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_list_they_go_to_the_items_on_its_own_server_only() {
    let clip = |path: &str, text: &str| Page::new(path, "video/mp4", text);
    let second = serve_pages_logged(vec![clip("/there.mp4", "second")]).await;
    let first =
        serve_pages_logged(vec![clip("/here.mp4", "first"), clip("/item.mp4", "item")]).await;
    let at =
        |server: &PageServer, path: &str| Url::parse(&format!("{}{path}", server.base)).unwrap();
    let (here, there) = (at(&first, "/here.mp4"), at(&second, "/there.mp4"));
    let item = at(&first, "/item.mp4");
    let site = Site::new(move |url| {
        let info = media(url, "Item", vec![mp4("720", 720, item.clone())]);
        list(url, None, vec![link(&here), link(&there), whole(info)])
    });
    let dir = temp_dir("headers-list");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    core.add(with_headers(format!("{}/watch/list", first.base)))
        .await
        .unwrap();
    let done = wait_for_list(&core, "all items", |jobs| {
        jobs.len() == 3 && jobs.iter().all(|j| j.state == JobState::Completed)
    });
    for (job, body) in done.await.iter().zip(["first", "second", "item"]) {
        let file = job.dest.as_ref().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), body);
    }
    assert_carries(&first.requests_to("/here.mp4"));
    assert_carries(&first.requests_to("/item.mp4"));
    assert_carries_nothing(&log(&second));
    core.shutdown().await.unwrap();
}
