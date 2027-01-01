//! Cookies that the user hands over: how they are kept, and which requests
//! they go with. All of them are made up, and every server is this test.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

use allmedia_core::{
    AddRequest, CaughtPage, CookieReason, CookieSource, CookiesError, CookiesFrom, Core,
    CoreConfig, CoreError, CoreHandle, FailureKind, Inspection, JobState,
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
    types::FormatKind,
};
use allmedia_testkit::{RequestRecord, Server, ServerConfig, serve};
use support::{av::*, warnings::Warnings, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::watch,
};

/// In the value of every cookie here, and in nothing else.
const SECRET: &str = "HUNTER2";

/// All that the tests of this file write to the log.
static LOG: LazyLock<Warnings> = LazyLock::new(Warnings::everything);

/// The value of a cookie is in no word a person or a log gets to see.
fn hides(thing: &impl Debug) {
    for shown in [format!("{thing:?}"), format!("{thing:#?}")] {
        assert!(!shown.contains(SECRET), "{shown}");
    }
}

fn hides_in_error(error: &CoreError) {
    hides(error);
    let mut cause: Option<&dyn std::error::Error> = Some(error);
    while let Some(error) = cause {
        assert!(!error.to_string().contains(SECRET), "{error}");
        hides(&error);
        cause = error.source();
    }
}

fn log_hides() {
    // It does listen: these are of the core, and of what sends requests.
    assert!(!LOG.with("message").is_empty());
    assert_eq!(LOG.with(SECRET), [""; 0]);
}

/// One line for each cookie: host, name, value.
fn cookies_txt(dir: &Path, name: &str, cookies: &[(&str, &str, &str)]) -> PathBuf {
    let mut text = String::from("# Netscape HTTP Cookie File\n");
    for (host, name, value) in cookies {
        text += &format!("{host}\tFALSE\t/\tFALSE\t4102444800\t{name}\t{value}-{SECRET}\n");
    }
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    path
}

fn with_database(dir: &Path) -> CoreConfig {
    let mut cfg = config(dir);
    let data = dir.join("data");
    fs::create_dir_all(&data).unwrap();
    cfg.database = Some(data.join("jobs.sqlite3"));
    cfg
}

fn saved(dir: &Path) -> PathBuf {
    dir.join("data/cookies.json")
}

/// The files with cookies in them beside the database.
fn cookie_files(dir: &Path) -> Vec<String> {
    let files = fs::read_dir(dir.join("data")).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<_> = names.filter(|name| name.starts_with("cookies")).collect();
    names.sort();
    names
}

async fn import(core: &CoreHandle, file: &Path, site: &str) {
    let source = CookiesFrom::File(file.to_owned());
    let imported = core.import_cookies(source, site).await.unwrap();
    assert_eq!(imported.site, site);
    hides(&imported);
}

async fn sites(core: &CoreHandle) -> Vec<(String, usize)> {
    let sites = core.cookie_sites().await.unwrap();
    hides(&sites);
    (sites.into_iter())
        .map(|site| (site.site, site.cookies))
        .collect()
}

/// A page whose text is the link to its video, or to several streams, or to a
/// silent stream and then its sound. Without the right cookie it answers 403,
/// which is this site's way to ask for a login.
struct Members;

impl Extractor for Members {
    fn id(&self) -> &'static str {
        "members"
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
            let response = cx.get_any(url, &[]).await?;
            if response.status().as_u16() == 403 {
                return Err(ExtractError::LoginRequired);
            }
            let (page_url, text) = cx.read_text(response).await?;
            let links = text.lines().map(|link| page_url.join(link).unwrap());
            let mut formats: Vec<_> = (links.enumerate())
                .map(|(nth, media)| {
                    let id = nth.to_string();
                    match media.path().rsplit_once('.').unwrap().1 {
                        "m3u8" => hls(&id, 720, media),
                        "m4a" => aac(&id, media),
                        _ => mp4(&id, 720, media),
                    }
                })
                .collect();
            if formats.iter().any(|f| f.kind == FormatKind::AudioOnly) {
                formats[0].kind = FormatKind::VideoOnly;
                formats[0].acodec = None;
            }
            page(url, "Clip", formats)
        })
    }
}

fn members() -> Registry {
    let mut registry = Registry::new();
    registry.add(Members);
    registry.set_fallback(Generic);
    registry
}

/// A server that answers each request, given to the last byte, with a status
/// and a text. Returns where it is.
async fn answering<A>(answer: impl Fn(String) -> A + Send + Sync + 'static) -> String
where
    A: Future<Output = (u16, String)> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let Ok(byte) = socket.read_u8().await else {
                        return;
                    };
                    request.push(byte);
                }
                let (status, body) = answer(String::from_utf8(request).unwrap()).await;
                let head = format!(
                    "HTTP/1.1 {status} Status\r\nContent-Type: text/plain\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all((head + &body).as_bytes()).await;
            });
        }
    });
    base
}

/// A site that shows its page and its file only with the right cookie. It
/// keeps every request to the last byte.
struct MembersOnly {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl MembersOnly {
    async fn start(cookie: Option<String>) -> Self {
        let requests = Arc::<Mutex<Vec<String>>>::default();
        let log = requests.clone();
        let base = answering(move |request| {
            let may = (cookie.as_ref()).is_none_or(|cookie| request.contains(cookie));
            let is_page = request.starts_with("GET /watch/");
            log.lock().unwrap().push(request);
            std::future::ready(match (may, is_page) {
                (false, _) => (403, "sign in".into()),
                (true, true) => (200, "/clip.mp4".into()),
                (true, false) => (200, "the video".into()),
            })
        })
        .await;
        Self { base, requests }
    }

    fn page(&self) -> String {
        format!("{}/watch/1", self.base)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn after_an_import_a_retry_gets_past_the_login() {
    LazyLock::force(&LOG);
    let site = MembersOnly::start(Some(format!("sid=right-{SECRET}"))).await;
    let dir = temp_dir("cookies-login");
    let mut cfg = with_database(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();

    let id = core.add(AddRequest::new(site.page())).await.unwrap();
    expect_failure(&core, id, FailureKind::SignInNeeded).await;
    assert!(!job(&core, id).await.details.facts.cookies_sent);

    // A login that has ended, or of somebody who may not see this.
    let old = cookies_txt(&dir, "old.txt", &[("127.0.0.1", "sid", "wrong")]);
    import(&core, &old, "127.0.0.1").await;
    core.resume(id).await.unwrap();
    let failed = wait_for(&core, id, "a failure with cookies", |job| {
        matches!(job.state, JobState::Failed { .. }) && job.details.facts.cookies_sent
    })
    .await;
    assert_eq!(failed.details.failure, Some(FailureKind::SignInNeeded));
    hides(&failed);
    // A look says the same.
    let CoreError::Failed(failure) = core.inspect(&site.page()).await.unwrap_err() else {
        panic!("another error");
    };
    assert_eq!(failure.kind, FailureKind::SignInNeeded);
    assert!(failure.facts.cookies_sent);

    // The new ones are in the place of the old ones.
    let new = cookies_txt(&dir, "new.txt", &[("127.0.0.1", "sid", "right")]);
    import(&core, &new, "127.0.0.1").await;
    let looked = core.inspect(&site.page()).await.unwrap();
    assert!(matches!(looked, Inspection::Media { .. }), "{looked:?}");
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(fs::read(done.dest.unwrap()).unwrap(), b"the video");
    assert!(!done.details.facts.cookies_sent);

    // Once they are removed, the next one asks again.
    assert_eq!(core.remove_cookies("127.0.0.1").await.unwrap(), 1);
    let id = core.add(AddRequest::new(site.page())).await.unwrap();
    expect_failure(&core, id, FailureKind::SignInNeeded).await;
    assert!(!job(&core, id).await.details.facts.cookies_sent);
    core.shutdown().await.unwrap();
    log_hides();
}

/// The site whose cookies are saved is fine, and another one refuses, which has
/// got none: that says nothing about the saved login.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_got_no_cookies_says_nothing_about_them() {
    LazyLock::force(&LOG);
    let own = serve(ServerConfig::new(1000)).await;
    let other = MembersOnly::start(Some(format!("sid=right-{SECRET}"))).await;
    let base = other.base.replace("127.0.0.1", "localhost");
    for path in ["/watch/moved", "/moved.bin"] {
        own.redirect(path, &format!("{base}{path}"));
    }
    let media = format!("{base}/clip.mp4");
    own.add_body("/watch/fine", media.into(), "\"page\"");

    let dir = temp_dir("cookies-elsewhere");
    let mut cfg = with_database(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();
    let file = cookies_txt(&dir, "c.txt", &[("127.0.0.1", "sid", "saved")]);
    import(&core, &file, "127.0.0.1").await;
    for (path, kind, status) in [
        ("/watch/moved", FailureKind::SignInNeeded, None),
        ("/moved.bin", FailureKind::Server, Some(403)),
        ("/watch/fine", FailureKind::Server, Some(403)),
    ] {
        let link = AddRequest::new(own.url_for(path));
        let id = core.add(link).await.unwrap();
        expect_failure(&core, id, kind).await;
        let facts = job(&core, id).await.details.facts;
        assert_eq!(
            (facts.status, facts.cookies_sent),
            (status, false),
            "{path}"
        );
        for request in own.state.requests_to(path) {
            let saved = format!("sid=saved-{SECRET}");
            assert_eq!(request.header("cookie"), Some(&*saved), "{path}");
        }
    }
    let CoreError::Failed(failure) =
        (core.inspect(own.url_for("/watch/moved").as_str()).await).unwrap_err()
    else {
        panic!("another error");
    };
    assert_eq!(failure.kind, FailureKind::SignInNeeded);
    assert!(!failure.facts.cookies_sent);
    let asked = other.requests();
    assert!(asked.len() >= 4, "{asked:?}");
    assert!(asked.iter().all(|request| !request.contains("cookie")));

    // The same refusal of a file by the site they are of.
    let id = core
        .add(AddRequest::new(format!("{}/file.bin", other.base)))
        .await
        .unwrap();
    expect_failure(&core, id, FailureKind::Server).await;
    let facts = job(&core, id).await.details.facts;
    assert_eq!((facts.status, facts.cookies_sent), (Some(403), true));
    core.shutdown().await.unwrap();
    log_hides();
}

/// A site can show what the file is to anybody it knows, and give it only to
/// some: the look goes through, and the torrent file is refused after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_file_that_is_refused_tells_of_the_cookies_too() {
    LazyLock::force(&LOG);
    for (host, status, was_sent) in [
        ("127.0.0.1", 403, true),
        ("127.0.0.1", 401, true),
        // This one has got none.
        ("localhost", 403, false),
        // And this has nothing to do with a login.
        ("127.0.0.1", 500, false),
    ] {
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let log = asked.clone();
        let base = answering(move |request| {
            // One asks for a page, and the engine for a part of the file.
            let asked = request.to_lowercase();
            let is_look = asked.contains("text/html") || asked.contains("\r\nrange:");
            log.lock().unwrap().push(request);
            std::future::ready(match is_look {
                true => (200, "d4:infode".into()),
                false => (status, "sign in".into()),
            })
        })
        .await;
        let dir = temp_dir("cookies-torrent");
        let core = Core::spawn(with_database(&dir)).await.unwrap();
        let file = cookies_txt(&dir, "c.txt", &[("127.0.0.1", "sid", "saved")]);
        import(&core, &file, "127.0.0.1").await;
        let base = base.replace("127.0.0.1", host);
        let link = AddRequest::new(format!("{base}/a.torrent"));
        let id = core.add(link).await.unwrap();
        expect_failure(&core, id, FailureKind::Server).await;
        let facts = job(&core, id).await.details.facts;
        assert_eq!(
            (facts.status, facts.cookies_sent),
            (Some(status), was_sent),
            "{host}"
        );
        let asked = asked.lock().unwrap().len();
        assert!(asked >= 3, "{asked}");
        core.shutdown().await.unwrap();
    }
    log_hides();
}

/// The picture and the sound come from two servers at the same time. One
/// refuses while the other is still being asked: only the one that refused
/// counts, whichever was asked last.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_parts_only_the_one_that_was_refused_counts() {
    LazyLock::force(&LOG);
    // For each request for the sound so many pieces of the picture are
    // answered: more than are ever on their way at once.
    const ROUND: usize = 10;
    for (saved, status, is_tried) in [
        ("127.0.0.1", 403, false),
        ("localhost", 403, true),
        ("127.0.0.1", 401, false),
        ("localhost", 401, true),
    ] {
        // How often the sound was asked for, and pieces of the picture.
        let (seen, _) = watch::channel((0, 0));
        let seen = Arc::new(seen);

        let (news, sound_cookies) = (seen.clone(), Arc::<Mutex<Vec<bool>>>::default());
        let got = sound_cookies.clone();
        let sound = answering(move |request| {
            let has_cookie = request.to_lowercase().contains("\r\ncookie:");
            got.lock().unwrap().push(has_cookie);
            let mut round = 0;
            news.send_modify(|(sounds, _)| {
                *sounds += 1;
                round = *sounds;
            });
            let mut news = news.subscribe();
            async move {
                // The last piece of this round is asked for once another one
                // of it has been answered, so later than this.
                let _ = news.wait_for(|(_, pieces)| *pieces >= round * ROUND).await;
                (status, "sign in".into())
            }
        })
        .await
        .replace("127.0.0.1", "localhost");

        let news = seen.clone();
        let own = answering(move |request| {
            let path = request.split(' ').nth(1).unwrap().to_owned();
            let is_piece = path.starts_with("/piece");
            let mut nth = 0;
            if is_piece {
                news.send_modify(|(_, pieces)| {
                    *pieces += 1;
                    nth = *pieces;
                });
            }
            let (mut news, sound) = (news.subscribe(), sound.clone());
            async move {
                if is_piece {
                    let _ = news.wait_for(|(sounds, _)| nth <= *sounds * ROUND).await;
                    return (200, "a piece".into());
                }
                let text = match path.as_str() {
                    "/watch/parts" => format!("/picture.m3u8\n{sound}/sound.m4a"),
                    _ => {
                        let mut list = String::from(
                            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
                             #EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"piece-init\"\n",
                        );
                        for nth in 0..1000 {
                            list += &format!("#EXTINF:1,\npiece{nth}\n");
                        }
                        list + "#EXT-X-ENDLIST\n"
                    }
                };
                (200, text)
            }
        })
        .await;

        let dir = temp_dir(&format!("cookies-parts-{status}-{is_tried}"));
        let mut cfg = config(&dir);
        cfg.extractors = members();
        let core = Core::spawn(cfg).await.unwrap();
        let file = cookies_txt(&dir, "c.txt", &[(saved, "sid", "saved")]);
        import(&core, &file, saved).await;
        let link = AddRequest::new(format!("{own}/watch/parts"));
        let id = core.add(link).await.unwrap();
        expect_failure(&core, id, FailureKind::Server).await;
        let facts = job(&core, id).await.details.facts;
        assert_eq!(
            (facts.status, facts.cookies_sent),
            (Some(status), is_tried),
            "cookies for {saved}"
        );
        let got = sound_cookies.lock().unwrap().clone();
        assert!(!got.is_empty() && got.iter().all(|got| *got == is_tried));
        core.shutdown().await.unwrap();
    }
    log_hides();
}

/// The pieces of a stream are refused, first and after every fresh look at the
/// page: that is no link that has run out, and the failure knows who said so.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_a_streams_server_refuses_is_named() {
    LazyLock::force(&LOG);
    for (saved, status, page_goes_too, is_tried) in [
        ("localhost", 403, false, true),
        ("localhost", 401, false, true),
        ("127.0.0.1", 403, false, false),
        // The link of a playlist is its own page.
        ("localhost", 403, true, true),
        ("127.0.0.1", 403, true, false),
    ] {
        // Answers no piece, and no playlist either after the first piece was
        // asked for.
        let cookies = Arc::<Mutex<Vec<bool>>>::default();
        let got = cookies.clone();
        let own = answering(move |request| {
            let path = request.split(' ').nth(1).unwrap();
            let mut got = got.lock().unwrap();
            let answer = match path {
                "/watch/clip" => (200, "/list.m3u8".into()),
                "/list.m3u8" if !page_goes_too || got.is_empty() => {
                    let (_, host) = request.split_once("127.0.0.1:").unwrap();
                    let port = host.split("\r\n").next().unwrap();
                    let list = format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\n\
                         http://localhost:{port}/piece\n#EXT-X-ENDLIST\n"
                    );
                    (200, list)
                }
                "/list.m3u8" => (status, "sign in".into()),
                _ => {
                    got.push(request.to_lowercase().contains("\r\ncookie:"));
                    (status, "sign in".into())
                }
            };
            std::future::ready(answer)
        })
        .await;

        let what = format!("cookies for {saved}, {status}, page goes too: {page_goes_too}");
        let dir = temp_dir(&format!("cookies-pieces-{saved}-{status}-{page_goes_too}"));
        let mut cfg = config(&dir);
        cfg.extractors = members();
        let core = Core::spawn(cfg).await.unwrap();
        let file = cookies_txt(&dir, "c.txt", &[(saved, "sid", "saved")]);
        import(&core, &file, saved).await;
        let path = if page_goes_too {
            "list.m3u8"
        } else {
            "watch/clip"
        };
        let link = AddRequest::new(format!("{own}/{path}"));
        let id = core.add(link).await.unwrap();
        expect_failure(&core, id, FailureKind::LinkExpired).await;
        let facts = job(&core, id).await.details.facts;
        assert_eq!(
            (facts.status, facts.cookies_sent),
            (Some(status), is_tried),
            "{what}"
        );
        let got = cookies.lock().unwrap().clone();
        assert!(got.iter().all(|got| *got == is_tried), "{what}: {got:?}");
        // A fresh link was asked for as ever, and each time there was one.
        let tries = if page_goes_too { 1 } else { 4 };
        assert_eq!(got.len(), tries, "{what}");
        core.shutdown().await.unwrap();
    }
    log_hides();
}

/// What the extension sends goes the same way.
#[tokio::test(flavor = "multi_thread")]
async fn the_extension_can_hand_them_over() {
    LazyLock::force(&LOG);
    let site = MembersOnly::start(Some(format!("sid=right-{SECRET}"))).await;
    let dir = temp_dir("cookies-extension");
    let mut cfg = config(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();
    let json = format!(
        r#"[{{"name":"sid","value":"right-{SECRET}","domain":"127.0.0.1","hostOnly":true,
             "path":"/","secure":false,"httpOnly":true,"session":true}}]"#
    );
    let sent = CookiesFrom::Extension(json.into_bytes());
    hides(&sent);
    // A window looks into it first, and names the site as it is listed.
    let read = core.read_cookies(sent.clone()).await.unwrap();
    hides(&read);
    let named: Vec<_> = read.sites.iter().map(|site| site.site.as_str()).collect();
    assert_eq!((named, read.refused), (vec!["127.0.0.1"], 0));
    assert_eq!(core.cookie_sites().await.unwrap(), []);
    let imported = core.import_cookies(sent, site.page()).await.unwrap();
    assert_eq!(imported.site, "127.0.0.1");
    assert_eq!(imported.source, Some(CookieSource::Extension));
    assert!(imported.added_at > 1_700_000_000_000 && !imported.all_expired);
    core.inspect(&site.page()).await.unwrap();
    core.shutdown().await.unwrap();
    log_hides();
}

/// The bytes of all requests for a page and its file.
async fn requests_of(name: &str, prepare: impl AsyncFnOnce(&Path, &CoreHandle)) -> Vec<String> {
    let site = MembersOnly::start(None).await;
    let dir = temp_dir(name);
    let mut cfg = with_database(&dir);
    cfg.extractors = members();
    cfg.connections = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    prepare(&dir, &core).await;
    core.inspect(&site.page()).await.unwrap();
    for path in ["/watch/1", "/file.mp4"] {
        let link = format!("{}{path}", site.base);
        let id = core.add(AddRequest::new(link)).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
    // The port is another one each time.
    let own = site.base.strip_prefix("http://").unwrap();
    let requests = site.requests().into_iter();
    requests
        .map(|request| request.replace(own, "the.host"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn without_cookies_the_requests_are_as_they_were() {
    LazyLock::force(&LOG);
    let plain = requests_of("cookies-none", async |_, _| {}).await;
    // To the byte, what was sent before there were any cookies.
    let page = "accept-encoding: gzip\r\naccept: */*";
    let link = "accept: text/html,application/xhtml+xml,*/*;q=0.8\r\naccept-encoding: gzip";
    let probe = "accept-encoding: identity\r\nrange: bytes=0-0\r\naccept: */*";
    let file = "accept-encoding: identity\r\naccept: */*";
    let expected = [
        ("/watch/1", page),
        ("/watch/1", page),
        ("/clip.mp4", probe),
        ("/clip.mp4", file),
        ("/file.mp4", link),
        ("/file.mp4", probe),
        ("/file.mp4", file),
    ];
    let agent = allmedia_net::DEFAULT_USER_AGENT;
    let expected = expected.map(|(path, headers)| {
        format!("GET {path} HTTP/1.1\r\n{headers}\r\nuser-agent: {agent}\r\nhost: the.host\r\n\r\n")
    });
    assert_eq!(plain, expected);
    let of_another = requests_of("cookies-other", async |dir, core| {
        let file = cookies_txt(dir, "c.txt", &[("other.example", "a", "b")]);
        import(core, &file, "other.example").await;
    })
    .await;
    assert_eq!(of_another, plain);
    let removed = requests_of("cookies-gone", async |dir, core| {
        let file = cookies_txt(dir, "c.txt", &[("127.0.0.1", "a", "b")]);
        import(core, &file, "127.0.0.1").await;
        core.remove_cookies("127.0.0.1").await.unwrap();
    })
    .await;
    assert_eq!(removed, plain);
    log_hides();
}

/// The same server under a third name.
async fn over_ipv6(server: &Server) -> String {
    let to = server.base.strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("[::1]:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut from, _) = listener.accept().await.unwrap();
            let to = to.clone();
            tokio::spawn(async move {
                let mut to = TcpStream::connect(to).await.unwrap();
                let _ = copy_bidirectional(&mut from, &mut to).await;
            });
        }
    });
    base
}

/// From the first site over the second and the third back to the first.
#[tokio::test(flavor = "multi_thread")]
async fn on_the_way_round_every_site_gets_its_own_cookies() {
    LazyLock::force(&LOG);
    const LEN: usize = 4 * 1024 * 1024;
    let mut servers = Vec::new();
    for _ in 0..3 {
        servers.push(serve(ServerConfig::new(LEN)).await);
    }
    let [a, b, c] = &servers[..] else {
        unreachable!();
    };
    let base_a = a.base.clone();
    let base_b = b.base.replace("127.0.0.1", "localhost");
    let base_c = over_ipv6(c).await;

    // Each of these links goes all the way round.
    let mut links = vec!["/clip.mp4".to_owned(), "/hls/index.m3u8".to_owned()];
    links.extend(PIECES.map(|piece| format!("/hls/{piece}")));
    for path in &links {
        a.redirect(path, &format!("{base_b}{path}"));
        b.redirect(path, &format!("{base_c}{path}"));
        c.redirect(path, &format!("{base_a}/at{path}"));
    }
    a.add_body("/at/clip.mp4", a.body.as_ref().clone(), "\"clip\"");
    a.add_body(
        "/at/hls/index.m3u8",
        // The pieces begin their own way round.
        playlist("", "")
            .replace("URI=\"", "URI=\"/hls/")
            .replace("\nseg", "\n/hls/seg")
            .into_bytes(),
        "\"list\"",
    );
    for piece in PIECES {
        let body = fixture(&format!("segments/{piece}"));
        a.add_body(&format!("/at/hls/{piece}"), body, "\"piece\"");
    }
    for (page, media) in [
        ("/watch/file", "/clip.mp4"),
        ("/watch/stream", "/hls/index.m3u8"),
    ] {
        a.redirect(page, &format!("{base_b}{page}"));
        b.redirect(page, &format!("{base_c}{page}"));
        c.redirect(page, &format!("{base_a}/at{page}"));
        a.add_body(&format!("/at{page}"), media.into(), "\"page\"");
    }

    let dir = temp_dir("cookies-round");
    let mut cfg = config(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();
    let file = cookies_txt(
        &dir,
        "cookies.txt",
        &[("127.0.0.1", "a", "of-a"), ("localhost", "b", "of-b")],
    );
    import(&core, &file, "127.0.0.1").await;
    import(&core, &file, "localhost").await;
    for page in ["/watch/file", "/watch/stream"] {
        let id = core
            .add(AddRequest::new(format!("{base_a}{page}")))
            .await
            .unwrap();
        let done = wait_for(&core, id, "an end", |job| {
            matches!(job.state, JobState::Completed | JobState::Failed { .. })
        })
        .await;
        assert_eq!(done.state, JobState::Completed);
        if page == "/watch/file" {
            assert_eq!(fs::read(done.dest.unwrap()).unwrap(), *a.body);
        }
    }

    let log = |server: &Server| server.state.request_log.lock().unwrap().clone();
    let all_have = |log: &[RequestRecord], cookies: Option<&str>| {
        for request in log {
            let sent: Vec<_> = (request.headers.iter())
                .filter(|(name, _)| name.eq_ignore_ascii_case("cookie"))
                .map(|(_, value)| value.as_str())
                .collect();
            assert_eq!(sent, Vec::from_iter(cookies), "{}", request.path);
        }
    };
    all_have(&log(a), Some(&format!("a=of-a-{SECRET}")));
    all_have(&log(b), Some(&format!("b=of-b-{SECRET}")));
    all_have(&log(c), None);
    // All of them had their turn with everything.
    let pages = ["/watch/file", "/watch/stream"].map(str::to_owned);
    for path in links.iter().chain(&pages) {
        for server in &servers {
            assert!(!server.state.requests_to(path).is_empty(), "{path}");
        }
    }
    let ranges = a.state.requests_to("/at/clip.mp4");
    let mut ranges: Vec<_> = ranges.iter().filter_map(|r| r.header("range")).collect();
    ranges.sort();
    ranges.dedup();
    assert!(ranges.len() >= 4, "{ranges:?}");
    core.shutdown().await.unwrap();
    log_hides();
}

/// A `Cookie` header that came with a link is what the browser had just then.
#[tokio::test(flavor = "multi_thread")]
async fn a_cookie_that_came_with_the_link_wins_at_its_own_server() {
    LazyLock::force(&LOG);
    let (own, other) = (
        serve(ServerConfig::new(1000)).await,
        serve(ServerConfig::new(1000)).await,
    );
    // Cookies know no ports, and headers do: the other server is another one
    // for the header, and the same for the jar.
    own.redirect("/watch/1", &format!("{}/watch/1", other.base));
    other.add_body("/watch/1", format!("{}/clip.mp4", own.base).into(), "\"p\"");
    own.add_body("/clip.mp4", b"clip".to_vec(), "\"c\"");
    // And one that leads away and back.
    own.redirect("/round.bin", &format!("{}/round.bin", other.base));
    other.redirect("/round.bin", &format!("{}/back.bin", own.base));
    own.add_body("/back.bin", b"back".to_vec(), "\"b\"");
    let dir = temp_dir("cookies-own");
    let mut cfg = config(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();
    let file = cookies_txt(&dir, "c.txt", &[("127.0.0.1", "sid", "saved")]);
    import(&core, &file, "127.0.0.1").await;
    for path in ["/watch/1", "/round.bin"] {
        let with_cookie = AddRequest {
            headers: vec![("cookie".into(), "sid=fresh".into())],
            ..AddRequest::new(own.url_for(path))
        };
        let id = core.add(with_cookie).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();

    let saved = format!("sid=saved-{SECRET}");
    for (server, cookie) in [(&own, "sid=fresh"), (&other, saved.as_str())] {
        let log = server.state.request_log.lock().unwrap().clone();
        assert!(!log.is_empty());
        for request in log {
            // The header stayed behind, and no other login is in its place.
            let cookie = (request.path != "/back.bin").then_some(cookie);
            assert_eq!(request.header("cookie"), cookie, "{}", request.path);
        }
    }
    assert!(!own.state.requests_to("/back.bin").is_empty());
    log_hides();
}

/// A video that was caught in the browser: the page it was on is read first,
/// with that site's cookies, and not with those that came with the video.
#[tokio::test(flavor = "multi_thread")]
async fn the_page_of_a_caught_link_gets_them() {
    LazyLock::force(&LOG);
    let site = MembersOnly::start(Some(format!("sid=right-{SECRET}"))).await;
    let cdn = serve(ServerConfig::new(1000)).await;
    let caught = cdn.base.replace("127.0.0.1", "localhost") + "/caught.mp4";
    let dir = temp_dir("cookies-caught");
    let mut cfg = config(&dir);
    cfg.extractors = members();
    let core = Core::spawn(cfg).await.unwrap();
    let file = cookies_txt(&dir, "c.txt", &[("127.0.0.1", "sid", "right")]);
    import(&core, &file, "127.0.0.1").await;
    let request = AddRequest {
        headers: vec![("Cookie".into(), "cdn=1".into())],
        page: Some(CaughtPage {
            url: site.page(),
            title: None,
            wants_link: false,
        }),
        ..AddRequest::new(caught)
    };
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(fs::read(done.dest.unwrap()).unwrap(), b"the video");
    core.shutdown().await.unwrap();
    let cookie = format!("\r\ncookie: sid=right-{SECRET}\r\n");
    for request in site.requests() {
        assert!(request.contains(&cookie) && !request.contains("cdn=1"));
    }
    assert!(cdn.state.request_log.lock().unwrap().is_empty());
    log_hides();
}

/// The picture of a page is there for everybody.
#[tokio::test(flavor = "multi_thread")]
async fn pictures_are_asked_for_without() {
    LazyLock::force(&LOG);
    let server = serve(ServerConfig::new(1000)).await;
    server.add_body("/clip.mp4", b"clip".to_vec(), "\"c\"");
    server.add_body("/picture.jpg", b"no picture".to_vec(), "\"i\"");
    let site = Site::new({
        let (video, picture) = (server.url_for("/clip.mp4"), server.url_for("/picture.jpg"));
        move |url| {
            let mut info = media(url, "Clip", vec![mp4("720", 720, video.clone())]);
            info.thumbnails = vec![allmedia_extract::types::Thumbnail {
                url: picture.clone(),
                width: None,
                height: None,
            }];
            Ok(Extraction::Media(Box::new(info)))
        }
    });
    let dir = temp_dir("cookies-picture");
    let mut cfg = with_database(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let file = cookies_txt(&dir, "c.txt", &[("127.0.0.1", "sid", "saved")]);
    import(&core, &file, "127.0.0.1").await;
    let link = format!("{}/watch/1", server.base);
    let id = core.add(AddRequest::new(link)).await.unwrap();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;
    wait_until("the picture is asked for", || {
        !server.state.requests_to("/picture.jpg").is_empty()
    })
    .await;
    core.shutdown().await.unwrap();
    for request in server.state.requests_to("/picture.jpg") {
        assert_eq!(request.header("cookie"), None);
    }
    for request in server.state.requests_to("/clip.mp4") {
        assert!(request.header("cookie").is_some());
    }
    log_hides();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_chosen_site_is_kept_and_removing_it_leaves_nothing() {
    LazyLock::force(&LOG);
    let dir = temp_dir("cookies-three");
    let cfg = with_database(&dir);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    assert_eq!(sites(&core).await, []);
    assert_eq!(cookie_files(&dir), [""; 0]);

    let file = cookies_txt(
        &dir,
        "three.txt",
        &[
            ("www.one.example", "a", "one"),
            ("one.example", "b", "one"),
            ("two.example", "a", "two"),
            ("three.example", "a", "three"),
        ],
    );
    let bad = format!("four.example\tmaybe\t/\tFALSE\t0\tsid\t{SECRET}\n");
    let past = format!("five.example\tFALSE\t/\tFALSE\t1000\tsid\t{SECRET}\n");
    let text = fs::read_to_string(&file).unwrap() + &bad + &past;
    fs::write(&file, text).unwrap();

    let read = core.read_cookies_file(&file).await.unwrap();
    hides(&read);
    let in_file: Vec<_> = (read.sites.iter())
        .map(|site| (site.site.as_str(), site.cookies, site.all_expired))
        .collect();
    assert_eq!(
        in_file,
        [
            ("five.example", 1, true),
            ("one.example", 2, false),
            ("three.example", 1, false),
            ("two.example", 1, false),
        ]
    );
    assert_eq!((read.refused, read.refused_lines.len()), (1, 1));
    assert!(matches!(read.refused_lines[0].reason, CookieReason::Flag));
    assert!(!read.refused_lines[0].to_string().contains(SECRET));
    // To look is not to keep.
    assert_eq!(sites(&core).await, []);
    assert_eq!(cookie_files(&dir), [""; 0]);

    import(&core, &file, "one.example").await;
    let kept = fs::read_to_string(saved(&dir)).unwrap();
    assert!(kept.contains(&format!("one-{SECRET}")), "it is there");
    for other in ["two", "three", "five"] {
        assert!(!kept.contains(other), "{other}");
    }
    import(&core, &file, "two.example").await;
    let both = [("one.example".to_owned(), 2), ("two.example".to_owned(), 1)];
    assert_eq!(sites(&core).await, both);
    core.shutdown().await.unwrap();

    // They are there again after a restart.
    let core = Core::spawn(cfg.clone()).await.unwrap();
    assert_eq!(sites(&core).await, both);
    assert_eq!(core.remove_cookies("one.example").await.unwrap(), 2);
    assert_eq!(core.remove_cookies("one.example").await.unwrap(), 0);
    let kept = fs::read_to_string(saved(&dir)).unwrap();
    assert!(!kept.contains("one"), "a byte is left");
    assert!(kept.contains(&format!("two-{SECRET}")));
    core.remove_cookies("two.example").await.unwrap();
    assert!(!fs::read_to_string(saved(&dir)).unwrap().contains(SECRET));
    assert_eq!(cookie_files(&dir), ["cookies.json"]);

    // What can't be done changes nothing.
    import(&core, &file, "one.example").await;
    let before = fs::read(saved(&dir)).unwrap();
    for (from, site) in [
        (file.clone(), "nowhere.example"),
        (file.clone(), SECRET),
        (dir.join("not-there.txt"), "one.example"),
        (dir.to_path_buf(), "one.example"),
    ] {
        let source = CookiesFrom::File(from);
        hides_in_error(&core.import_cookies(source, site).await.unwrap_err());
    }
    let source = CookiesFrom::Extension(format!("[{SECRET}").into_bytes());
    hides_in_error(
        &core
            .import_cookies(source, "one.example")
            .await
            .unwrap_err(),
    );
    assert_eq!(fs::read(saved(&dir)).unwrap(), before);
    core.shutdown().await.unwrap();
    assert!(matches!(
        core.cookie_sites().await,
        Err(CoreError::Shutdown)
    ));
    log_hides();
}

/// Without a database there is no file either, and neither where an app wants
/// none.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_place_they_are_kept_in_memory() {
    LazyLock::force(&LOG);
    let dir = temp_dir("cookies-memory");
    let file = cookies_txt(&dir, "c.txt", &[("one.example", "a", "b")]);
    let mut without = with_database(&dir);
    without.cookies = false;
    for cfg in [config(&dir), without] {
        let core = Core::spawn(cfg.clone()).await.unwrap();
        import(&core, &file, "one.example").await;
        assert_eq!(sites(&core).await, [("one.example".to_owned(), 1)]);
        core.shutdown().await.unwrap();
        let core = Core::spawn(cfg).await.unwrap();
        assert_eq!(sites(&core).await, []);
        core.shutdown().await.unwrap();
        assert_eq!(cookie_files(&dir), [""; 0]);
    }
    log_hides();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_crash_or_a_fault_has_left_does_not_stop_the_core() {
    LazyLock::force(&LOG);
    let dir = temp_dir("cookies-damaged");
    let cfg = with_database(&dir);
    let file = cookies_txt(&dir, "c.txt", &[("one.example", "a", "b")]);
    let damaged = dir.join("data/cookies.json.aside");

    // Killed after the new file was written, and before it was renamed.
    let half = dir.join("data/cookies.json.4242-1700000000000000000.new");
    fs::write(&half, SECRET).unwrap();
    // And the file itself was cut.
    fs::write(saved(&dir), format!("{{\"version\":1,\"x\":\"{SECRET}")).unwrap();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    assert_eq!(cookie_files(&dir), ["cookies.json.aside"]);
    assert_eq!(sites(&core).await, []);
    let told = LOG.with(&damaged.display().to_string());
    assert_eq!(told.len(), 1, "{told:?}");

    // The next change writes a whole one, and there is no need for the other.
    import(&core, &file, "one.example").await;
    assert_eq!(cookie_files(&dir), ["cookies.json"]);
    core.shutdown().await.unwrap();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    assert_eq!(sites(&core).await, [("one.example".to_owned(), 1)]);
    core.shutdown().await.unwrap();

    // Something else is in its place: it stays there, and what can't be
    // saved is not taken.
    fs::remove_file(saved(&dir)).unwrap();
    fs::create_dir(saved(&dir)).unwrap();
    let core = Core::spawn(cfg).await.unwrap();
    let source = CookiesFrom::File(file.clone());
    let refused = core.import_cookies(source, "one.example").await;
    assert!(matches!(
        refused,
        Err(CoreError::Cookies(CookiesError::NotAFile))
    ));
    assert_eq!(sites(&core).await, []);
    // The next try finds it gone.
    fs::remove_dir(saved(&dir)).unwrap();
    import(&core, &file, "one.example").await;
    core.shutdown().await.unwrap();
    log_hides();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt;

    LazyLock::force(&LOG);
    let dir = temp_dir("cookies-private");
    let cfg = with_database(&dir);
    let file = cookies_txt(&dir, "c.txt", &[("one.example", "a", "b")]);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    let open = |path: &Path| {
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode(path), 0o644);
    };

    let core = Core::spawn(cfg.clone()).await.unwrap();
    import(&core, &file, "one.example").await;
    assert_eq!(mode(&saved(&dir)), 0o600);
    // By a save, and by a start.
    open(&saved(&dir));
    import(&core, &file, "one.example").await;
    assert_eq!(mode(&saved(&dir)), 0o600);
    core.shutdown().await.unwrap();
    open(&saved(&dir));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    assert_eq!(mode(&saved(&dir)), 0o600);
    core.shutdown().await.unwrap();
    // Also one that is set aside.
    fs::write(saved(&dir), SECRET).unwrap();
    open(&saved(&dir));
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(mode(&dir.join("data/cookies.json.aside")), 0o600);
    core.shutdown().await.unwrap();
    log_hides();
}

/// Whoever opens a pipe that has no writer waits for one, for ever.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_named_pipe_is_refused_and_the_core_answers_meanwhile() {
    LazyLock::force(&LOG);
    let dir = temp_dir("cookies-pipe");
    let pipe = dir.join("cookies.txt");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let core = Core::spawn(config(&dir)).await.unwrap();
    let source = CookiesFrom::File(pipe.clone());
    let all = async {
        tokio::join!(
            core.read_cookies_file(&pipe),
            core.import_cookies(source, "one.example"),
            core.list(),
        )
    };
    let (read, imported, listed) = tokio::time::timeout(LONGEST_WAIT, all).await.unwrap();
    assert!(listed.unwrap().is_empty());
    for refused in [read.unwrap_err(), imported.unwrap_err()] {
        let CoreError::Cookies(CookiesError::NotAFile) = refused else {
            panic!("{refused:?}");
        };
        hides_in_error(&refused);
    }
    core.shutdown().await.unwrap();
    log_hides();
}
