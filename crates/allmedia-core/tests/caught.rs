//! Links that a browser caught on a page. The page's site has the first word
//! if it is a known one, and the caught link is there for every other page
//! and for those that have nothing themselves.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::PathBuf;

use allmedia_core::{
    AddRequest, Ask, CaughtPage, Choice, Core, CoreConfig, CoreHandle, FailureKind, Inspection,
    JobId, JobState, JobView, Offers, Quality,
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
    types::{LeftOut, LeftOutReason, MediaInfo},
};
use allmedia_testkit::{Page, Server, ServerConfig, body_salted, serve, serve_pages_logged};
use support::{av::*, *};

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

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_of_the_youtube_extractor_is_final() {
    let s = Setup::of("caught-final", "youtube").await;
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
            let mut request = s.caught(CAUGHT, "/watch/1");
            request.page.as_mut().unwrap().wants_link = wants_link;
            let id = s.add(request).await;
            expect_failure(&s.core, id, kind).await;
        }
    }
    s.has_media();
    let id = s.add(s.caught(CAUGHT, "/watch/1")).await;
    assert!(read(&s.completes(id).await) == s.body(1));
    assert_eq!(s.requests_to(CAUGHT), 0);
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
        request.headers = vec![("Cookie".into(), COOKIE.into())];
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

    let link = format!("{}/7f3a.mp4", cdn.base);
    assert_eq!(get(link.clone(), "/watch/feed").await, "caught");
    assert_eq!(cookies(cdn.requests_to("/7f3a.mp4")), secret);
    assert_eq!(cookies(pages.requests_to("/watch/feed")), [None]);

    // What the page has is the page's, wherever it is.
    assert_eq!(get(link, "/watch/post").await, "own");
    assert_eq!(cookies(pages.requests_to("/watch/post")), [None]);
    assert_eq!(cookies(cdn.requests_to("/own.mp4")), [None]);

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
