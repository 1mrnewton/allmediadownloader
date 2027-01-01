//! Links that a browser caught on a page. The page's site has the first word
//! if it is a known one, and the caught link is there for every other page
//! and for those that have nothing themselves.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, sync::Arc};

use allmedia_core::{
    AddRequest, Ask, AskQuality, CaughtPage, Change, Choice, Core, CoreConfig, CoreHandle,
    FailureKind, Inspection, JobId, JobState, JobView, Offers, Quality,
    settings::{Category, Days, Slot, Time, read_sites, standard},
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
    types::{LeftOut, LeftOutReason, MediaInfo},
};
use allmedia_store::{JobRecord, Store};
use allmedia_testkit::{Page, Server, ServerConfig, body_salted, serve, serve_pages_logged};
use support::{av::*, clock::Fed, *};

const TITLE: &str = "A talk: part 1/2";
const NAMED: &str = "A talk_ part 1_2";

/// Where the site's own media is, and where the caught one.
const OWN: &str = "/own/7f3a.mp4";
const CAUGHT: &str = "/cdn/videoplayback";
const LONG: usize = 1024 * KIB;

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    /// The site's pages are never asked of it: [`Site`] answers for them.
    server: Server,
    site: Site,
    core: CoreHandle,
}

type Answer = Result<Extraction, ExtractError>;
/// What a page of the site says.
type Says = fn(&Url) -> Answer;
type SaysAlso = Box<dyn Fn(&Url) -> Answer + Send + Sync>;

/// A site that is not the test's own, by its id.
struct Named(&'static str, Site);

impl Extractor for Named {
    fn id(&self) -> &'static str {
        self.0
    }

    fn matches(&self, url: &Url) -> bool {
        self.1.matches(url)
    }

    fn extract<'a>(&'a self, cx: &'a ExtractCx, url: &'a Url) -> BoxFuture<'a, Answer> {
        self.1.extract(cx, url)
    }
}

impl Setup {
    async fn new(name: &str) -> Self {
        Self::of(name, Site::ID).await
    }

    async fn of(name: &str, id: &'static str) -> Self {
        let server = serve(ServerConfig::new(KIB)).await;
        for (path, salt) in [(OWN, 1), (CAUGHT, 2)] {
            server.add_body(path, body_salted(LONG, salt), &format!("\"{salt}\""));
            server.set_header(path, "Content-Type", "video/mp4");
        }
        let site = Site::new(|_| Err(ExtractError::NoMedia(link_to_nowhere())));
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.database = Some(dir.join("amd.sqlite3"));
        let mut registry = Registry::new();
        registry.add(Named(id, site.clone()));
        registry.set_fallback(Generic);
        cfg.extractors = registry;
        let core = Core::spawn(cfg.clone()).await.unwrap();
        Self {
            dir,
            cfg,
            server,
            site,
            core,
        }
    }

    /// The media that the site has on its post.
    fn has_media(&self) {
        let own = self.server.url_for(OWN);
        self.site
            .set(move |url| page(url, "Sunset", vec![mp4("720", 720, own.clone())]));
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn add(&self, request: AddRequest) -> JobId {
        self.core.add(request).await.unwrap()
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }

    fn body(&self, salt: usize) -> Vec<u8> {
        body_salted(LONG, salt)
    }

    fn requests_to(&self, path: &str) -> usize {
        self.server.state.requests_to(path).len()
    }

    /// The link at `path`, caught on the page at `on`.
    fn caught(&self, path: &str, on: &str) -> AddRequest {
        caught(self.server.url_for(path), self.server.url_for(on))
    }

    fn downloads(&self) -> PathBuf {
        self.dir.join("downloads")
    }
}

fn link_to_nowhere() -> Url {
    Url::parse("https://site.example/").unwrap()
}

fn caught(link: impl Into<String>, on: impl Into<String>) -> AddRequest {
    AddRequest {
        page: Some(CaughtPage {
            url: on.into(),
            title: Some(TITLE.into()),
            ..CaughtPage::default()
        }),
        ..AddRequest::new(link)
    }
}

fn read(job: &JobView) -> Vec<u8> {
    std::fs::read(job.dest.as_ref().unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_link_is_taken_after_a_pause_and_a_restart() {
    enum Has {
        Media,
        Nothing,
    }
    let own = Some(("Sunset.mp4", OWN, 1));
    let link = Some((concat!("A talk_ part 1_2", ".mp4"), CAUGHT, 2));
    for (name, on, has, path, expected) in [
        ("post", "/watch/post", Has::Media, CAUGHT, own),
        ("feed", "/watch/feed", Has::Nothing, CAUGHT, link),
        ("unknown", "/blog/7", Has::Nothing, CAUGHT, link),
        (
            "unknown-hls",
            "/blog/7",
            Has::Nothing,
            "/hls/index.m3u8",
            None,
        ),
    ] {
        let mut s = Setup::new(&format!("caught-again-{name}")).await;
        serve_stream(&s.server, "/hls/", "");
        if matches!(has, Has::Media) {
            s.has_media();
        }
        let held = expected.map_or("/hls/seg1.m4s", |(_, path, _)| path);
        let gate = s.server.hold(held, 0);
        let id = s.add(s.caught(path, on)).await;
        // The look at the link meets the gate as well, before the download.
        wait_for(&s.core, id, "the download", |j| {
            j.state == JobState::Downloading
        })
        .await;
        gate.holds(1).await;
        s.core.pause(id).await.unwrap();
        wait_for(&s.core, id, "pause", is(JobState::Paused)).await;

        // The page of the feed has a post now, and it is not the one that
        // was caught.
        if matches!(has, Has::Nothing) {
            s.has_media();
        }
        s.restart().await;
        let paused = job(&s.core, id).await;
        assert_eq!(paused.details.page_host.as_deref(), Some("127.0.0.1"));
        gate.open();
        s.core.resume(id).await.unwrap();
        let done = s.completes(id).await;
        match expected {
            Some((file, _, salt)) => {
                assert_eq!(done.name, file, "{name}");
                assert!(read(&done) == s.body(salt), "{name}");
            }
            None => {
                assert_eq!(done.name, format!("{NAMED}.mp4"), "{name}");
                assert_eq!(movie(&read(&done)), streamed(), "{name}");
            }
        }
        let other = if name == "post" { CAUGHT } else { OWN };
        assert_eq!(s.requests_to(other), 0, "{name}");
        assert_eq!(files_in(&s.downloads()), [done.name], "{name}");
        s.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_without_media_leaves_the_caught_link() {
    let s = Setup::new("caught-nothing").await;
    let answers: [Says; 7] = [
        |url| Err(ExtractError::NoMedia(url.clone())),
        |url| Err(ExtractError::Unsupported(url.clone())),
        |_| Err(ExtractError::NotSupported("profile pages")),
        |_| Err(ExtractError::NotFound),
        |_| Err(ExtractError::LoginRequired),
        |url| list(url, Some("Nobody's posts"), vec![]),
        // The page is a file itself, which is not what was caught there.
        |url| Err(ExtractError::PlainFile(url.clone())),
    ];
    for (n, answer) in answers.into_iter().enumerate() {
        s.site.set(answer);
        let id = s.add(s.caught(CAUGHT, "/watch/feed")).await;
        let done = s.completes(id).await;
        assert!(read(&done) == s.body(2), "{n}");
        assert_eq!(done.details.title.as_deref(), Some(TITLE), "{n}");
        assert_eq!(s.site.extractions(), n + 1);
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn any_other_failure_of_the_page_stays_that_failure() {
    let s = Setup::new("caught-failure").await;
    let answers: [(Says, FailureKind); 5] = [
        (|_| Err(ExtractError::Drm), FailureKind::Drm),
        (|_| Err(ExtractError::GeoBlocked), FailureKind::GeoBlocked),
        (|_| Err(ExtractError::RateLimited), FailureKind::RateLimited),
        (
            |_| Err(ExtractError::Refused("too young".into())),
            FailureKind::Refused,
        ),
        (
            |_| Err(ExtractError::parse("testsite", "no player")),
            FailureKind::Internal,
        ),
    ];
    for (answer, kind) in answers {
        s.site.set(answer);
        let id = s.add(s.caught(CAUGHT, "/watch/post")).await;
        expect_failure(&s.core, id, kind).await;
    }
    assert_eq!(s.requests_to(CAUGHT), 0);

    // The site was only busy. Nothing had been settled by that.
    let (id, own) = (s.core.list().await.unwrap()[2].id, 1);
    s.has_media();
    s.core.resume(id).await.unwrap();
    assert!(read(&s.completes(id).await) == s.body(own));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn protected_media_is_not_fetched_by_its_caught_link() {
    let s = Setup::new("caught-drm").await;
    let own = s.server.url_for(OWN);
    // The site may say it itself, or have a media whose formats are.
    let protected = move |url: &Url| -> Answer {
        let formats = vec![mp4("720", 720, own.clone())];
        Ok(Extraction::Media(Box::new(MediaInfo {
            drm: true,
            ..media(url, "Sunset", formats)
        })))
    };
    // Or it is a post none of whose videos can be had, one of them for that.
    let post = |url: &Url| -> Answer {
        let left_out = |id: &str, index, reason| LeftOut::new(id, index, reason, "not to be had");
        let Ok(Extraction::Playlist(mut post)) = list(url, Some("A post"), vec![]) else {
            unreachable!()
        };
        post.left_out = vec![
            left_out("a", 0, LeftOutReason::Gone),
            left_out("b", 1, LeftOutReason::Protected),
        ];
        Ok(Extraction::Playlist(post))
    };
    let answers: [SaysAlso; 3] = [
        Box::new(|_| Err(ExtractError::Drm)),
        Box::new(protected),
        Box::new(post),
    ];
    for answer in answers {
        s.site.set(answer);
        let id = s.add(s.caught(CAUGHT, "/watch/film")).await;
        expect_failure(&s.core, id, FailureKind::Drm).await;
        // Nor by another try, whatever the page says by then.
        s.site.set(|url| Err(ExtractError::NoMedia(url.clone())));
        s.core.resume(id).await.unwrap();
        expect_failure(&s.core, id, FailureKind::NoMedia).await;
    }
    assert_eq!(s.requests_to(CAUGHT), 0);
    assert_eq!(s.requests_to(OWN), 0);
    s.core.shutdown().await.unwrap();
}

/// A media of YouTube's, which nobody ever asks for by its caught link.
const STREAM: &str = "http://r1.googlevideo.com/videoplayback";

/// All requests go to a server of this test, which stands in for a proxy. So
/// none leaves this machine, whoever a link is for.
async fn on_youtube(name: &str) -> Setup {
    let mut s = Setup::of(name, "youtube").await;
    s.cfg.net.proxy = Some(s.server.url_for("/"));
    s.restart().await;
    s
}

/// `link`, caught on the page `on`.
fn wanted(link: &str, on: &str, wants_link: bool) -> AddRequest {
    let mut request = caught(link, on);
    request.page.as_mut().unwrap().wants_link = wants_link;
    request
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_of_the_youtube_extractor_is_final() {
    let s = on_youtube("caught-final").await;
    let page_link = "https://www.youtube.com/watch/1";
    let answers: [(Says, FailureKind); 5] = [
        (
            |_| Err(ExtractError::NotSupported("these videos")),
            FailureKind::Unsupported,
        ),
        (
            |url| Err(ExtractError::NoMedia(url.clone())),
            FailureKind::NoMedia,
        ),
        (
            |_| Err(ExtractError::LoginRequired),
            FailureKind::SignInNeeded,
        ),
        (|_| Err(ExtractError::NotFound), FailureKind::NotFound),
        (
            |url| Err(ExtractError::PlainFile(url.clone())),
            FailureKind::NoMedia,
        ),
    ];
    for (answer, kind) in answers {
        for wants_link in [false, true] {
            s.site.set(answer);
            let id = s.add(wanted(STREAM, page_link, wants_link)).await;
            expect_failure(&s.core, id, kind).await;
        }
    }
    // Short links are the extractor's as well.
    let id = s
        .add(wanted(STREAM, "https://youtu.be/watch/1", true))
        .await;
    expect_failure(&s.core, id, FailureKind::NoMedia).await;

    let own = "http://r1.googlevideo.com/own/7f3a.mp4";
    // A proxy is asked for the whole link.
    s.server.add_body(own, s.body(1), "\"1\"");
    s.site.set(move |url| {
        let own = Url::parse(own).unwrap();
        page(url, "Sunset", vec![mp4("720", 720, own)])
    });
    for wants_link in [false, true] {
        let id = s.add(wanted(STREAM, page_link, wants_link)).await;
        assert!(read(&s.completes(id).await) == s.body(1));
    }
    assert_eq!(s.requests_to(STREAM), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_from_elsewhere_that_was_chosen_on_a_youtube_page_is_taken() {
    let s = on_youtube("caught-elsewhere").await;
    s.has_media();
    let page_link = "https://www.youtube.com/watch/1";
    // Without a word of the user's the name has to say that no player loads
    // it.
    for (link, wants_link) in [
        ("http://files.example/project.zip", true),
        ("http://files.example/project.zip", false),
        ("http://files.example/get?id=7", true),
    ] {
        s.server.add_body(link, s.body(4), "\"4\"");
        let id = s.add(wanted(link, page_link, wants_link)).await;
        let done = s.completes(id).await;
        assert!(read(&done) == s.body(4), "{link}");
        if link.ends_with(".zip") {
            let ext = done.dest.as_ref().unwrap().extension().unwrap();
            assert_eq!(ext, "zip");
        }
    }
    assert_eq!(s.site.extractions(), 0);
    assert_eq!(s.requests_to(STREAM), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_of_youtube_that_no_extractor_knows_is_no_way_around_it() {
    let s = on_youtube("caught-final-host").await;
    let add = async |link: &str, on: &str, wants_link| s.add(wanted(link, on, wants_link)).await;
    for (link, on) in [
        (STREAM, "https://www.youtube.com/"),
        (STREAM, "https://www.youtube.com/clip/7"),
        (STREAM, "https://m.youtube.com/"),
        (STREAM, "https://music.youtube.com/library"),
        (STREAM, "https://www.youtube-nocookie.com/"),
        ("http://googlevideo.com/videoplayback", "http://youtube.com"),
        (
            "http://www.youtube.com/videoplayback",
            "https://www.youtube.com/",
        ),
    ] {
        for wants_link in [false, true] {
            let id = add(link, on, wants_link).await;
            expect_failure(&s.core, id, FailureKind::Unsupported).await;
        }
    }
    assert_eq!(s.server.state.request_log.lock().unwrap().len(), 0);

    // A file from elsewhere, one's own video, and another site.
    for (link, on) in [
        (
            "http://files.example/videoplayback",
            "https://www.youtube.com/",
        ),
        (STREAM, "https://studio.youtube.com/"),
        (STREAM, "https://notyoutube.com/"),
        (
            "http://notgooglevideo.com/videoplayback",
            "https://www.youtube.com/",
        ),
    ] {
        // A proxy is asked for the whole link.
        s.server.add_body(link, s.body(4), "\"4\"");
        let before = s.requests_to(link);
        for wants_link in [false, true] {
            let id = add(link, on, wants_link).await;
            assert!(read(&s.completes(id).await) == s.body(4), "{link} {on}");
        }
        assert!(s.requests_to(link) > before);
    }
    assert_eq!(s.site.extractions(), 0);
    s.core.shutdown().await.unwrap();
}

/// Reads the pages under `/watch/`. The text of one is the link to its video,
/// or nothing.
struct Reader;

impl Extractor for Reader {
    fn id(&self) -> &'static str {
        "reader"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/watch/")
    }

    fn extract<'a>(&'a self, cx: &'a ExtractCx, url: &'a Url) -> BoxFuture<'a, Answer> {
        Box::pin(async move {
            let (_, text) = cx.get_text(url, &[]).await?;
            if text.is_empty() {
                return Err(ExtractError::NoMedia(url.clone()));
            }
            page(url, "Clip", vec![mp4("720", 720, url.join(&text).unwrap())])
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_headers_of_a_caught_link_stay_on_its_origin() {
    const COOKIE: &str = "sid=t0psecret";
    /// What the browser said to the server of the link, and to no other.
    const SEEN: &str = "https://seen.example/";
    let cdn = serve_pages_logged(vec![
        Page::new("/7f3a.mp4", "video/mp4", "caught"),
        Page::new("/own.mp4", "video/mp4", "own"),
    ])
    .await;
    let own = format!("{}/own.mp4", cdn.base);
    let pages = serve_pages_logged(vec![
        Page::new("/watch/feed", "text/html", ""),
        Page::new("/watch/post", "text/html", own.clone()),
        Page::new("/watch/here", "text/html", "/here.mp4"),
        Page::new("/here.mp4", "video/mp4", "here"),
        Page::new("/other.mp4", "video/mp4", "other"),
    ])
    .await;
    let dir = temp_dir("caught-headers");
    let mut cfg = config(&dir);
    let mut registry = Registry::new();
    registry.add(Reader);
    registry.set_fallback(Generic);
    cfg.extractors = registry;
    let core = Core::spawn(cfg).await.unwrap();
    let get = async |link: String, on: &str| {
        let mut request = caught(link, format!("{}{on}", pages.base));
        let headers = [("Cookie", COOKIE), ("Referer", SEEN), ("User-Agent", SEEN)];
        request.headers = headers.map(|(k, v)| (k.into(), v.into())).to_vec();
        let id = core.add(request).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        String::from_utf8(read(&done)).unwrap()
    };
    let cookies = |of: Vec<allmedia_testkit::RequestRecord>| {
        assert!(!of.is_empty());
        let cookies = of.iter().map(|r| r.header("cookie").map(str::to_owned));
        let mut cookies: Vec<_> = cookies.collect();
        cookies.dedup();
        cookies
    };
    let secret = [Some(COOKIE.to_owned())];
    let is_told = |of: Vec<allmedia_testkit::RequestRecord>| {
        let names = ["referer", "user-agent"];
        of.iter()
            .any(|r| names.iter().any(|name| r.header(name) == Some(SEEN)))
    };

    let link = format!("{}/7f3a.mp4", cdn.base);
    assert_eq!(get(link.clone(), "/watch/feed").await, "caught");
    assert_eq!(cookies(cdn.requests_to("/7f3a.mp4")), secret);
    assert!(is_told(cdn.requests_to("/7f3a.mp4")));
    assert_eq!(cookies(pages.requests_to("/watch/feed")), [None]);
    assert!(!is_told(pages.requests_to("/watch/feed")));

    // What the page has is the page's, wherever it is.
    assert_eq!(get(link, "/watch/post").await, "own");
    assert_eq!(cookies(pages.requests_to("/watch/post")), [None]);
    assert_eq!(cookies(cdn.requests_to("/own.mp4")), [None]);
    assert!(!is_told(pages.requests_to("/watch/post")) && !is_told(cdn.requests_to("/own.mp4")));

    // On one origin they are for the page too.
    let link = format!("{}/other.mp4", pages.base);
    assert_eq!(get(link, "/watch/here").await, "here");
    assert_eq!(cookies(pages.requests_to("/watch/here")), secret);
    assert_eq!(cookies(pages.requests_to("/here.mp4")), secret);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_title_of_the_page_names_what_has_no_name() {
    let s = Setup::new("caught-names").await;
    let list = String::from_utf8(playlist("", "").into_bytes()).unwrap();
    for piece in PIECES {
        let body = fixture(&format!("segments/{piece}"));
        s.server.add_body(&format!("/abc/{piece}"), body, "\"p\"");
    }
    for name in ["master.m3u8", "Harbour.m3u8"] {
        let path = format!("/abc/{name}");
        s.server.add_body(&path, list.clone().into(), "\"l\"");
    }
    let hash = "/v/d41d8cd98f00b204e9800998ecf8427e.mp4";
    let said = "/v/7.mp4";
    for path in [hash, said, "/v/harbour.mp4", "/v/report.pdf"] {
        s.server.add_body(path, body_salted(KIB, 9), "\"n\"");
    }
    s.server.set_header(
        said,
        "Content-Disposition",
        "attachment; filename=\"Sea.mp4\"",
    );

    let named = |ext: &str| format!("{NAMED}.{ext}");
    for (path, row, file) in [
        ("/abc/master.m3u8", NAMED, named("mp4")),
        ("/abc/Harbour.m3u8", "Harbour.m3u8", "Harbour.mp4".into()),
        (hash, NAMED, named("mp4")),
        ("/v/harbour.mp4", "harbour.mp4", "harbour.mp4".into()),
        (said, NAMED, "Sea.mp4".into()),
        ("/v/report.pdf", "report.pdf", "report.pdf".into()),
    ] {
        let mut request = s.caught(path, "/blog/7");
        request.paused = true;
        // The extension repeats the end of the link as a name.
        request.filename = path.rsplit('/').next().map(str::to_owned);
        let id = s.add(request).await;
        assert_eq!(job(&s.core, id).await.name, row, "{path}");
        s.core.resume(id).await.unwrap();
        let done = s.completes(id).await;
        assert_eq!(done.name, file, "{path}");
        s.core.remove(id, true).await.unwrap();
    }

    // The browser's own name for its download is the best there is.
    let mut request = s.caught(hash, "/blog/7");
    request.filename = Some("video.mp4".into());
    let id = s.add(request).await;
    assert_eq!(s.completes(id).await.name, "video.mp4");
    // Without a page a name is what the user wants, also this one.
    let request = AddRequest {
        filename: Some("7.mp4".into()),
        ..AddRequest::new(s.server.url_for(said))
    };
    let id = s.add(request).await;
    assert_eq!(s.completes(id).await.name, "7.mp4");
    s.core.shutdown().await.unwrap();
}

/// A caught link that only leads to the file, on a host that has no name for
/// it, or none that says anything.
#[tokio::test(flavor = "multi_thread")]
async fn the_title_of_the_page_names_what_a_link_led_to() {
    let s = Setup::new("caught-led").await;
    // The server under another name, which counts as another host.
    let elsewhere = |path: &str| {
        let mut url = s.server.url_for(path);
        url.set_host(Some("localhost")).unwrap();
        url
    };
    for (to, title, name) in [
        ("/", TITLE, format!("{NAMED}.mp4")),
        ("/v/videoplayback", TITLE, format!("{NAMED}.mp4")),
        ("/v/7.mp4", TITLE, format!("{NAMED}.mp4")),
        ("/v/harbour.mp4", "harbour", "harbour.mp4".into()),
    ] {
        s.server.add_body(to, s.body(5), "\"5\"");
        s.server.set_header(to, "Content-Type", "video/mp4");
        let asked = s.server.redirect("/get/abc", elsewhere(to).as_str());
        let id = s.add(caught(asked, s.server.url_for("/blog/7"))).await;
        let done = s.completes(id).await;
        assert_eq!(done.details.title.as_deref(), Some(title), "{to}");
        assert_eq!(done.name, name, "{to}");
        assert!(read(&done) == s.body(5), "{to}");
        s.core.remove(id, true).await.unwrap();
    }
    s.core.shutdown().await.unwrap();
}

/// A caught link to a page without a title that has two videos, one of them
/// under DRM. The other is all there is to have, and its number on the page
/// says as little as the address.
#[tokio::test(flavor = "multi_thread")]
async fn the_title_of_the_page_names_the_video_that_is_left() {
    let s = Setup::new("caught-left").await;
    let key = "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://k/1\",\
               KEYFORMAT=\"com.apple.streamingkeydelivery\"";
    let locked =
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:6\n{key}\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n");
    s.server.add_body("/f.m3u8", locked.into(), "\"f\"");
    s.server.add_body("/a.mp4", s.body(5), "\"5\"");
    s.server.set_header("/a.mp4", "Content-Type", "video/mp4");

    let players = r#"<video src="/f.m3u8"></video><video src="/a.mp4"></video>"#;
    let titled = format!("<title>1984</title>{players}");
    for (path, page, title, name) in [
        ("/w/8", players, TITLE, format!("{NAMED}.mp4")),
        ("/w/", players, TITLE, format!("{NAMED}.mp4")),
        // What the page says itself stays.
        ("/w/9", &titled, "1984 (2)", "1984 (2).mp4".into()),
    ] {
        s.server.add_body(path, page.into(), "\"w\"");
        s.server.set_header(path, "Content-Type", "text/html");
        let mut elsewhere = s.server.url_for(path);
        elsewhere.set_host(Some("localhost")).unwrap();
        let led = s.server.redirect("/get/abc", elsewhere.as_str());
        for link in [s.server.url_for(path), led] {
            let id = s.add(caught(link, s.server.url_for("/blog/7"))).await;
            let done = s.completes(id).await;
            assert_eq!(done.details.title.as_deref(), Some(title), "{path}");
            assert_eq!(done.name, name, "{path}");
            assert!(read(&done) == s.body(5), "{path}");
            s.core.remove(id, true).await.unwrap();
        }
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_was_wanted_itself_is_taken_as_it_is() {
    let s = Setup::new("caught-wanted").await;
    s.has_media();
    let mut request = s.caught(CAUGHT, "/watch/release");
    request.page.as_mut().unwrap().wants_link = true;
    let id = s.add(request).await;
    assert!(read(&s.completes(id).await) == s.body(2));
    assert_eq!(s.site.extractions(), 0);

    // A file that no player loads was chosen from the page's menu.
    for name in ["slides.pdf", "code.tar.gz", "Photo.JPG"] {
        let path = format!("/files/{name}");
        s.server.add_body(&path, s.body(4), "\"4\"");
        let id = s.add(s.caught(&path, "/watch/release")).await;
        let done = s.completes(id).await;
        assert_eq!(done.name, name);
        assert!(read(&done) == s.body(4));
    }
    assert_eq!(s.site.extractions(), 0);

    // A link to another post of the site was not caught from a player.
    let own = s.server.url_for(OWN);
    s.site.set(move |url| match url.path() {
        "/watch/linked" => page(url, "Linked", vec![mp4("720", 720, own.clone())]),
        _ => Err(ExtractError::NotFound),
    });
    let id = s.add(s.caught("/watch/linked", "/watch/feed")).await;
    assert_eq!(s.completes(id).await.name, "Linked.mp4");
    assert_eq!(s.site.extractions(), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_is_a_list_is_offered_as_one() {
    let s = Setup::new("caught-list").await;
    let [own, other] = [OWN, "/other.bin"].map(|path| s.server.url_for(path));
    s.server
        .add_body("/other.bin", body_salted(LONG, 3), "\"3\"");
    let entries = move |url: &Url| {
        let part = |id: &str, title: &str, link: &Url| MediaInfo {
            id: id.into(),
            ..media(url, title, vec![mp4("720", 720, link.clone())])
        };
        let entries = [part("a", "One", &own), part("b", "Two", &other)];
        list(url, Some("A post"), entries.map(whole).to_vec())
    };
    s.site.set(entries);

    // The jobs for its items go by the page from then on.
    let asks = |path| AddRequest {
        ask: Ask::Always,
        ..s.caught(path, "/watch/post")
    };
    let id = s.add(asks(CAUGHT)).await;
    let waits = wait_for(&s.core, id, "a choice", |j| j.details.awaiting_choice).await;
    assert_eq!(waits.details.host.as_deref(), Some("127.0.0.1"));
    let Inspection::Playlist(found) = s.core.choices(id).await.unwrap() else {
        panic!("no list");
    };
    assert_eq!(found.entries.len(), 2);
    let choice = Choice::Items {
        items: vec![1],
        selector: None,
    };
    s.core.choose(id, choice).await.unwrap();
    let all_done = |jobs: &[JobView]| jobs.iter().all(|j| j.state == JobState::Completed);
    let jobs = wait_for_list(&s.core, "the item", all_done).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "Two.mp4");
    assert_eq!(jobs[0].url, s.server.url_for("/watch/post").as_str());
    assert!(read(&jobs[0]) == s.body(3));
    s.core.remove(jobs[0].id, true).await.unwrap();

    // One of its videos is exactly the one that was caught.
    let id = s.add(s.caught(OWN, "/watch/post")).await;
    let done = s.completes(id).await;
    assert_eq!(done.name, "One.mp4");
    assert_eq!(s.core.list().await.unwrap().len(), 1);
    assert_eq!(s.requests_to(CAUGHT), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_a_choice_offers_the_same_after_a_restart() {
    let mut s = Setup::new("caught-choice").await;
    let own = s.server.url_for(OWN);
    let entries = move |url: &Url| {
        let part = |id: &str, title: &str, link: Url| MediaInfo {
            id: id.into(),
            ..media(url, title, vec![mp4("720", 720, link)])
        };
        let other = own.join("/other.mp4").unwrap();
        let entries = [part("a", "One", other), part("b", "Two", own.clone())];
        match url.path() {
            "/watch/list" => list(url, None, entries.map(whole).to_vec()),
            "/watch/post" => page(url, "Sunset", vec![mp4("720", 720, own.clone())]),
            _ => Err(ExtractError::NotFound),
        }
    };
    s.site.set(entries);
    let stream = serve_stream(&s.server, "/hls/", "");
    let mut waiting = Vec::new();
    for (link, on, title) in [
        (s.server.url_for(CAUGHT), "/watch/post", "Sunset"),
        (s.server.url_for(OWN), "/watch/list", "Two"),
        (stream.clone(), "/watch/feed", TITLE),
        (stream, "/blog/7", TITLE),
    ] {
        let request = AddRequest {
            ask: Ask::Always,
            ..caught(link, s.server.url_for(on))
        };
        let id = s.add(request).await;
        wait_for(&s.core, id, "a choice", |j| j.details.awaiting_choice).await;
        waiting.push((id, title));
    }
    for _ in 0..2 {
        for (id, title) in &waiting {
            let offers = s.core.offers(*id, vec![Quality::Best]).await.unwrap();
            let Offers::Media { info, .. } = offers else {
                panic!("{title}: {offers:?}");
            };
            assert_eq!(info.title, *title);
        }
        // Nothing is in memory any more.
        s.restart().await;
    }
    for (id, title) in waiting {
        let choice = Choice::Selector("b".into());
        s.core.choose(id, choice).await.unwrap();
        let done = s.completes(id).await;
        let file = if title == TITLE { NAMED } else { title };
        assert!(done.name.starts_with(file), "{title}: {}", done.name);
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn links_that_have_run_out_are_found_again_on_the_same_way() {
    let mut s = Setup::new("caught-expired").await;
    s.cfg.connections = Some(1);
    s.restart().await;
    let base = s.server.url_for("/");
    let signed = |n: usize| format!("/signed/{n}.mp4");
    for n in 0..2 {
        s.server.add_body(&signed(n), body_salted(LONG, 5), "\"5\"");
    }
    let looks = std::sync::atomic::AtomicUsize::new(0);
    s.site.set(move |url| {
        let n = looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let link = base.join(&signed(n.min(1))).unwrap();
        page(url, "Sunset", vec![mp4("720", 720, link)])
    });
    let first = signed(0);
    let gate = s.server.hold(&first, 64 * KIB as u64);
    let id = s.add(s.caught(CAUGHT, "/watch/post")).await;
    gate.holds(1).await;
    s.server.expire(&first);
    s.server.cut_connections();
    gate.open();
    let done = s.completes(id).await;
    assert!(read(&done) == body_salted(LONG, 5));
    assert_eq!(s.site.extractions(), 2);
    assert_eq!(s.requests_to(CAUGHT), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_is_no_link_still_has_a_title() {
    let s = Setup::new("caught-odd-page").await;
    for on in ["", "about:blank", "file:///home/me/page.html", "no link"] {
        let id = s.add(caught(s.server.url_for(CAUGHT), on)).await;
        let done = s.completes(id).await;
        assert!(done.name.starts_with(NAMED), "{on}: {}", done.name);
        assert_eq!(done.details.page_host, None, "{on}");
    }
    s.core.shutdown().await.unwrap();
}

// ---- with the user's categories and times ------------------------------------------

/// Midnight in UTC, some day.
const MIDNIGHT: i64 = 1_804_464_000;
const HOUR: i64 = 60 * 60;

impl Setup {
    /// The same with the user's categories and times, by this clock.
    async fn by(&mut self, clock: &Fed) {
        self.cfg.timetable = true;
        self.cfg.clock = Arc::new(clock.clone());
        self.restart().await;
    }

    async fn change(&self, change: Change) {
        self.core.change_setting(change).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caught_link_goes_to_the_folder_of_its_category() {
    let mut s = Setup::new("caught-sorted").await;
    s.by(&Fed::new(MIDNIGHT, |_| 0)).await;
    let own = Category {
        name: "Talks".into(),
        sites: read_sites("talks.example").unwrap(),
        folder: Some("Talks".into()),
        ..Category::default()
    };
    // The rules for the types come first.
    let mut categories = standard();
    categories.push(own.clone());
    s.change(Change::Categories(categories)).await;

    let stream = serve_stream(&s.server, "/abc/", "");
    let master = s.server.url_for("/abc/master.m3u8");
    let list = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,CODECS=\"avc1.64000a\"\n";
    let list = format!("{list}{stream}\n");
    s.server.add_body(master.path(), list.into(), "\"m\"");
    s.server.add_body("/v/7", s.body(6), "\"6\"");
    for (link, on, folder, file) in [
        (master.path(), "https://blog.example/7", "Video", "mp4"),
        (CAUGHT, "https://blog.example/7", "Video", "mp4"),
        // Nothing tells what it is but the site of its page.
        ("/v/7", "https://talks.example/7", "Talks", ""),
    ] {
        let named = match file {
            "" => NAMED.to_owned(),
            ext => format!("{NAMED}.{ext}"),
        };
        let mut request = caught(s.server.url_for(link), on);
        request.paused = true;
        let id = s.add(request).await;
        let before = job(&s.core, id).await;
        assert_eq!(before.name, NAMED, "{link}");
        if link != CAUGHT {
            // It is only the server that says what the other one is.
            let expected = Some(s.downloads().join(folder));
            assert_eq!(before.details.folder, expected, "{link}");
            assert_eq!(before.details.category.as_deref(), Some(folder), "{link}");
        }
        s.core.resume(id).await.unwrap();
        let done = s.completes(id).await;
        assert_eq!(done.dest, Some(s.downloads().join(folder).join(named)));
        assert_eq!(done.details.category.as_deref(), Some(folder), "{link}");
        s.core.remove(id, true).await.unwrap();
    }

    // The site of the page counts for what its extractor found, too.
    s.change(Change::Categories(vec![own])).await;
    s.has_media();
    for wants_link in [false, true] {
        let mut request = caught(s.server.url_for(CAUGHT), "https://talks.example/watch/1");
        request.page.as_mut().unwrap().wants_link = wants_link;
        let id = s.add(request).await;
        let done = s.completes(id).await;
        assert_eq!(done.details.category.as_deref(), Some("Talks"));
        let folder = done.dest.as_ref().unwrap().parent().unwrap().to_owned();
        assert_eq!(folder, s.downloads().join("Talks"));
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_caught_link_waits_for_its_time_like_any_other() {
    let mut s = Setup::new("caught-times").await;
    let clock = Fed::new(MIDNIGHT + 9 * HOUR, |_| 0);
    s.by(&clock).await;
    s.change(Change::Times(vec![Slot {
        days: Days::EVERY,
        start: Time::parse("20:00").unwrap(),
        stop: Time::parse("21:00").unwrap(),
        limit: None,
    }]))
    .await;
    s.change(Change::Scheduled(true)).await;
    s.change(Change::AskQuality(AskQuality::Playlists)).await;
    serve_stream(&s.server, "/hls/", "");
    let stream = "/hls/index.m3u8";
    let evening = Some((MIDNIGHT + 20 * HOUR) * 1000);
    let waits = |j: &JobView| {
        j.state == JobState::Queued && j.details.scheduled && j.details.starts_at == evening
    };
    let add = async |ask, link, on| {
        let request = AddRequest {
            ask,
            ..s.caught(link, on)
        };
        s.add(request).await
    };

    // Nobody is asked about this one, so nothing is read for it either.
    let quiet = add(Ask::Never, stream, "/watch/feed").await;
    let view = job(&s.core, quiet).await;
    assert!(waits(&view), "{view:?}");
    assert_eq!(view.name, NAMED);
    assert_eq!(view.details.category.as_deref(), Some("Video"));
    assert_eq!(s.site.extractions(), 0);

    // The page has nothing, and the link has something to choose from.
    let asked = add(Ask::Always, stream, "/watch/feed").await;
    wait_for(&s.core, asked, "the question", |j| {
        j.details.awaiting_choice
    })
    .await;
    assert_eq!(s.site.extractions(), 1);
    let choice = Choice::Selector("b".into());
    s.core.choose(asked, choice).await.unwrap();
    assert!(waits(&job(&s.core, asked).await));

    // It would be asked about if it were a list. It is a file.
    let looked_at = add(Ask::AsSet, CAUGHT, "/watch/feed").await;
    let named = format!("{NAMED}.mp4");
    let view = wait_for(&s.core, looked_at, "the look at it", |j| {
        waits(j) && j.name == named
    })
    .await;
    assert_eq!(view.details.category.as_deref(), Some("Video"));
    assert_eq!(s.site.extractions(), 2);
    assert_eq!(s.requests_to("/hls/seg1.m4s"), 0);
    assert!(!s.downloads().exists());

    // The page has a post by the evening. The two that were looked at have
    // gone for the link, and go on with that also after a restart.
    s.has_media();
    s.restart().await;
    clock.pass_to(MIDNIGHT + 20 * HOUR).await;
    let folder = s.downloads().join("Video");
    let done = s.completes(looked_at).await;
    assert_eq!(done.dest.as_ref().unwrap().parent(), Some(&*folder));
    assert!(read(&done) == s.body(2));
    let done = s.completes(asked).await;
    assert_eq!(movie(&read(&done)), streamed());
    assert!(done.name.starts_with(NAMED), "{}", done.name);
    let done = s.completes(quiet).await;
    assert_eq!(done.name, "Sunset.mp4");
    s.core.shutdown().await.unwrap();
}

// ---- records -------------------------------------------------------------------------

/// What the version before wrote about a paused download, letter for letter:
/// it knew nothing of pages.
const BEFORE: &str =
    r#"{"title":"Sunset","site":"testsite","format":{"ids":["720"],"label":"720p mp4"},"batch":1}"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_record_without_a_page_opens_and_goes_on() {
    let mut s = Setup::new("caught-older").await;
    s.has_media();
    s.core.shutdown().await.unwrap();
    let rec = JobRecord {
        state: JobState::Paused,
        meta: Some(BEFORE.into()),
        ..JobRecord::new(s.server.url_for("/watch/post"), s.downloads())
    };
    let id = rec.id;
    let store = Store::open(s.cfg.database.as_deref().unwrap()).unwrap();
    store.insert_job(rec).await.unwrap();
    store.close().await;
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    let before = job(&s.core, id).await;
    assert_eq!(before.name, "Sunset");
    assert_eq!(before.details.page_host, None);
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset.mp4");
    assert!(read(&done) == s.body(1));

    // And one of a link without a page is still written as it was.
    let id = s.add(AddRequest::new(s.server.url_for(CAUGHT))).await;
    s.completes(id).await;
    s.core.shutdown().await.unwrap();
    let store = Store::open(s.cfg.database.as_deref().unwrap()).unwrap();
    let written = store.list_jobs().await.unwrap();
    let written = written.iter().find(|rec| rec.id == id).unwrap();
    assert!(!written.meta.as_ref().unwrap().contains("caught"));
    store.close().await;
}
