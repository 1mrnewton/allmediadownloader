//! What downloads share, tested end to end against the local test server
//! from `allmedia-testkit`: a host's connections, the engine-wide speed
//! limit, and the credentials of a link, which belong to every request for
//! its file.
//!
//! Nothing here fails because something took long: the suite must pass on a
//! machine that is busy with other work. What has to happen in the middle of
//! a download happens while the server holds it. Of a speed limit, only what
//! a busy machine can't break is asserted; see [`Allowance`] and [`window`].

#![allow(clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use allmedia_engine::{
    BoxFuture, DownloadHandle, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome,
    Source, SourceRequest, UrlSource,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Gate, RequestRecord, Server, ServerConfig, serve};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// An engine whose HTTP client allows `per_host` connections to one host.
fn engine(per_host: usize) -> Engine {
    let config = NetConfig {
        max_connections_per_host: per_host,
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        // No test ends because a server that is held says nothing.
        read_timeout: Duration::from_secs(60 * 60),
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

/// The app's defaults (8 connections), with a small `min_split` so that
/// test-sized files still use all of them.
fn options() -> DownloadOptions {
    DownloadOptions {
        min_split: 64 * KIB as u64,
        retry_delay: Duration::from_millis(10),
        ..DownloadOptions::default()
    }
}

/// A fresh temp dir per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "allmedia-sharing-{name}-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(url: Url, dest: &Path) -> DownloadRequest {
    let mut r = DownloadRequest::new(Arc::new(UrlSource::new(url)), dest);
    r.options = options();
    r
}

#[track_caller]
fn assert_file(path: &Path, expected: &[u8]) {
    let got = std::fs::read(path).unwrap();
    assert_eq!(got.len(), expected.len(), "file length");
    if let Some(i) = got.iter().zip(expected).position(|(a, b)| a != b) {
        panic!("byte {i} is {} but the server has {}", got[i], expected[i]);
    }
}

// ---------------------------------------------------------------------------
// Credentials inside a link
// ---------------------------------------------------------------------------

const USER: &str = "user";
const PASSWORD: &str = "s3cr3t-pw";
/// `Basic` and base64 of `user:s3cr3t-pw`.
const BASIC: &str = "Basic dXNlcjpzM2NyM3QtcHc=";

/// `url` with a user name and password in it, as a person pastes it.
fn with_login(url: &Url, user: &str, password: &str) -> Url {
    let mut url = url.clone();
    url.set_username(user).unwrap();
    url.set_password(Some(password)).unwrap();
    url
}

/// Every request must carry the link's credentials, and none was refused.
#[track_caller]
fn assert_all_authorized(server: &Server, requests: &[RequestRecord]) {
    for r in requests {
        assert_eq!(r.header("authorization"), Some(BASIC), "{r:?}");
    }
    assert_eq!(server.state.unauthorized.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn credentials_in_a_link_go_with_every_request() {
    let server = serve(ServerConfig::new(4 * MIB + 17)).await;
    let plain = server.require_basic_auth("/file.bin", USER, PASSWORD);
    let dir = TempDir::new("login");
    let dest = dir.path("out.bin");

    let outcome = engine(16)
        .start(request(with_login(&plain, USER, PASSWORD), &dest))
        .wait()
        .await
        .unwrap();

    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    let seen = server.state.requests_to("/file.bin");
    // The probe and one range per connection, at least.
    assert!(seen.len() >= 9, "{} requests", seen.len());
    assert_all_authorized(&server, &seen);
}

#[tokio::test]
async fn credentials_in_a_link_go_with_a_single_connection_download() {
    let server = serve(ServerConfig {
        ranges: false,
        ..ServerConfig::new(MIB)
    })
    .await;
    let plain = server.require_basic_auth("/file.bin", USER, PASSWORD);
    let dir = TempDir::new("login-single");
    let dest = dir.path("out.bin");

    engine(16)
        .start(request(with_login(&plain, USER, PASSWORD), &dest))
        .wait()
        .await
        .unwrap();

    assert_file(&dest, &server.body);
    let seen = server.state.requests_to("/file.bin");
    assert_eq!(seen.len(), 2, "the probe and the download");
    assert_all_authorized(&server, &seen);
}

#[tokio::test]
async fn escaped_characters_in_credentials_are_sent_as_typed() {
    // `@` and `:` can only be written escaped inside a link. The server must
    // get the characters the user meant.
    let server = serve(ServerConfig::new(MIB)).await;
    let plain = server.require_basic_auth("/file.bin", "us@er", "p:ss w/rd");
    let link = with_login(&plain, "us@er", "p:ss w/rd");
    assert!(link.as_str().contains("us%40er:p%3Ass%20w%2Frd@"), "{link}");
    let dir = TempDir::new("login-escaped");
    let dest = dir.path("out.bin");

    engine(16).start(request(link, &dest)).wait().await.unwrap();

    assert_file(&dest, &server.body);
    assert_eq!(server.state.unauthorized.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn credentials_in_a_link_are_not_sent_on_to_another_host() {
    // The link is on `site` and wants a password; it redirects to `cdn`, a
    // different host (same address, another port).
    let site = serve(ServerConfig::new(16)).await;
    let cdn = serve(ServerConfig::new(3 * MIB)).await;
    site.redirect("/download", cdn.url().as_str());
    let plain = site.require_basic_auth("/download", USER, PASSWORD);
    let dir = TempDir::new("login-cross-host");
    let dest = dir.path("out.bin");

    engine(16)
        .start(request(with_login(&plain, USER, PASSWORD), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &cdn.body);

    let asked = site.state.requests_to("/download");
    assert_eq!(asked.len(), 1, "only the probe goes through the redirect");
    assert_all_authorized(&site, &asked);
    let seen = cdn.state.request_log.lock().unwrap().clone();
    assert!(seen.len() >= 9, "probe and ranges: {}", seen.len());
    for r in &seen {
        assert_eq!(r.header("authorization"), None, "{r:?}");
    }
}

#[tokio::test]
async fn credentials_in_a_link_stay_after_a_redirect_on_the_same_host() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    server.redirect("/download", "/file.bin");
    server.require_basic_auth("/file.bin", USER, PASSWORD);
    let plain = server.require_basic_auth("/download", USER, PASSWORD);
    let dir = TempDir::new("login-same-host");
    let dest = dir.path("out.bin");

    engine(16)
        .start(request(with_login(&plain, USER, PASSWORD), &dest))
        .wait()
        .await
        .unwrap();

    assert_file(&dest, &server.body);
    let seen = server.state.requests_to("/file.bin");
    assert!(seen.len() >= 9, "probe and ranges: {}", seen.len());
    assert_all_authorized(&server, &seen);
}

/// A source whose link expires: `refresh` hands out the server's current
/// link, with the same credentials in it.
struct Relinking {
    first: Url,
    base: String,
    state: Arc<allmedia_testkit::State>,
}

impl std::fmt::Debug for Relinking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Relinking")
    }
}

impl Source for Relinking {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = SourceRequest::new(self.first.clone());
        Box::pin(async move { Ok(req) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let path = self.state.valid_path.lock().unwrap().clone();
        let url = Url::parse(&format!("{}{path}", self.base)).unwrap();
        let req = SourceRequest::new(with_login(&url, USER, PASSWORD));
        Box::pin(async move { Ok(req) })
    }
}

#[tokio::test]
async fn credentials_in_a_link_go_with_requests_after_a_refresh() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = server.hold("/file.bin", 64 * KIB as u64);
    let plain = server.require_basic_auth("/file.bin", USER, PASSWORD);
    server.require_basic_auth("/fresh.bin", USER, PASSWORD);
    let dir = TempDir::new("login-refresh");
    let dest = dir.path("out.bin");
    let source = Arc::new(Relinking {
        first: with_login(&plain, USER, PASSWORD),
        base: server.base.clone(),
        state: server.state.clone(),
    });
    let mut req = DownloadRequest::new(source, &dest);
    req.options = options();

    let handle = engine(16).start(req);
    holds(&gate, 8).await;
    // The link expires: the old path now answers 403.
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    gate.open();
    handle.wait().await.unwrap();

    assert_file(&dest, &server.body);
    let fresh = server.state.requests_to("/fresh.bin");
    assert!(!fresh.is_empty(), "nothing was fetched from the new link");
    assert_all_authorized(&server, &fresh);
    assert_all_authorized(&server, &server.state.requests_to("/file.bin"));
}

/// Everything a failure can show a user or a log: the message, and the
/// debug form with its sources.
fn all_text(e: &EngineError) -> String {
    let mut text = format!("{e} | {e:?}");
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        text.push_str(&format!(" | {s} | {s:?}"));
        source = s.source();
    }
    text
}

#[tokio::test]
async fn a_password_in_a_link_appears_in_no_error_text() {
    // Refused by the server: the password is wrong.
    let server = serve(ServerConfig::new(MIB)).await;
    let plain = server.require_basic_auth("/file.bin", USER, "another");
    let dir = TempDir::new("login-errors");
    let link = with_login(&plain, USER, PASSWORD);
    let err = engine(16)
        .start(request(link.clone(), &dir.path("a.bin")))
        .wait()
        .await
        .unwrap_err();
    let text = all_text(&err);
    assert!(text.contains("401"), "{text}");
    assert!(!text.contains(PASSWORD), "{text}");

    // Refused in mid-download: the probe is let through, the ranges are not.
    let server = serve(ServerConfig::new(MIB)).await;
    let plain = server.url();
    let link_ok = with_login(&plain, USER, PASSWORD);
    let handle_dir = dir.path("b.bin");
    server.state.header_delay_ms.store(50, Ordering::SeqCst);
    let handle = engine(16).start(request(link_ok, &handle_dir));
    server.require_basic_auth("/file.bin", USER, "another");
    let err = handle.wait().await.unwrap_err();
    assert!(!all_text(&err).contains(PASSWORD), "{}", all_text(&err));

    // Never reached: nothing listens on the port.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dead = Url::parse(&format!("http://{USER}:{PASSWORD}@127.0.0.1:{port}/f.bin")).unwrap();
    let err = engine(16)
        .start(request(dead.clone(), &dir.path("c.bin")))
        .wait()
        .await
        .unwrap_err();
    let text = all_text(&err);
    assert!(
        text.contains(&port.to_string()),
        "names the address: {text}"
    );
    assert!(!text.contains(PASSWORD), "{text}");

    // And the request itself, printed for a log.
    let printed = format!(
        "{:?}",
        SourceRequest::new(link).header("Cookie", "sid=abc123")
    );
    assert!(!printed.contains(PASSWORD), "{printed}");
    assert!(!printed.contains("abc123"), "{printed}");
    assert!(
        printed.contains(USER) && printed.contains("/file.bin"),
        "{printed}"
    );
}

#[tokio::test]
async fn a_login_named_by_a_redirect_appears_in_no_error_text() {
    // The link is plain. Where it leads names a user and a password of its
    // own, as a redirect may, and that address fails. The HTTP client
    // followed the redirect, so the error it reports names that address.
    let site = serve(ServerConfig::new(16)).await;
    let cdn = serve(ServerConfig::new(MIB)).await;
    let dir = TempDir::new("login-redirect-errors");
    let check = |text: String, names: &str| {
        assert!(text.contains(names), "names the address: {text}");
        assert!(!text.contains(PASSWORD), "{text}");
        assert!(!text.contains("bob"), "{text}");
    };

    // Refused: the second server has nothing on that path.
    let refused = with_login(&cdn.url_for("/nope"), "bob", PASSWORD);
    let link = site.redirect("/refused", refused.as_str());
    let err = engine(16)
        .start(request(link, &dir.path("a.bin")))
        .wait()
        .await
        .unwrap_err();
    assert!(all_text(&err).contains("403"), "{}", all_text(&err));
    check(all_text(&err), "/nope");
    let asked = cdn.state.requests_to("/nope").len();
    assert_eq!(asked, 4, "a refused probe is repeated three times");

    // Never reached: nothing listens on the port.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dead = format!("http://bob:{PASSWORD}@127.0.0.1:{port}/f.bin");
    let link = site.redirect("/dead", &dead);
    let err = engine(16)
        .start(request(link, &dir.path("b.bin")))
        .wait()
        .await
        .unwrap_err();
    check(all_text(&err), &port.to_string());

    // The same through `Engine::probe`, which the app calls on its own.
    let link = site.url_for("/refused");
    let err = engine(16).probe(&UrlSource::new(link)).await.unwrap_err();
    check(all_text(&err), "/nope");
}

// ---------------------------------------------------------------------------
// A host's connections
// ---------------------------------------------------------------------------

/// How long anything may take. Only there to end a test that hangs.
const HANG: Duration = Duration::from_secs(120);

/// Polls `check` until it returns `Some`.
async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + HANG;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits until the server holds so many transfers at `gate`.
async fn holds(gate: &Gate, transfers: usize) {
    tokio::time::timeout(HANG, gate.holds(transfers))
        .await
        .expect("the transfers arrive at the gate");
}

/// A server with three files, each connection throttled on its own:
/// `/file.bin` of `first` bytes, `/b.bin` and `/c.bin` of `others` bytes.
async fn three_files(first: usize, others: usize, chunk_delay: Duration) -> Server {
    let server = serve(ServerConfig {
        chunk_delay,
        ..ServerConfig::new(first)
    })
    .await;
    server.add_file("/b.bin", others, "\"b\"");
    server.add_file("/c.bin", others, "\"c\"");
    server
}

#[tokio::test]
async fn a_third_download_on_a_host_gets_its_share_of_the_connections() {
    // The app's defaults: 16 connections per host, 8 per download. Each
    // connection carries at most 200 KiB/s, so nothing finishes before the
    // test wants it to.
    let server = three_files(32 * MIB, 32 * MIB, Duration::from_millis(80)).await;
    let dir = TempDir::new("third");
    let engine = engine(16);
    let on = |path: &str| server.state.active_on(path);

    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    // Two downloads on the host: eight connections each, all sixteen taken.
    eventually("a and b on 8 each", || {
        (on("/file.bin") == 8 && on("/b.bin") == 8).then_some(())
    })
    .await;

    // The third must not wait for one of them to finish.
    let c = engine.start(request(server.url_for("/c.bin"), &dir.path("c.bin")));
    eventually("the third gets data", || {
        (c.progress().downloaded > 0).then_some(())
    })
    .await;
    assert!(!a.is_finished() && !b.is_finished());

    // Soon the sixteen are shared evenly: five each and one to spare. It
    // counts as settled when it holds for a while, as the server sees it.
    let fair = |n: usize| (4..=6).contains(&n);
    let mut held = 0;
    eventually("4 to 6 connections each", || {
        let now = [on("/file.bin"), on("/b.bin"), on("/c.bin")];
        let total: usize = now.iter().sum();
        held = if now.iter().all(|&n| fair(n)) && total <= 16 {
            held + 1
        } else {
            0
        };
        (held >= 30).then_some(now)
    })
    .await;
    assert!(!a.is_finished() && !b.is_finished() && !c.is_finished());
    // The downloads say the same of themselves. (A connection is counted
    // from its first header to its last byte, so one that is just being
    // opened is missing for a moment.)
    let mut held = 0;
    eventually("the downloads agree", || {
        let now = [&a, &b, &c].map(|h| usize::from(h.progress().connections));
        let total: usize = now.iter().sum();
        held = if now.iter().all(|&n| fair(n)) && total <= 16 {
            held + 1
        } else {
            0
        };
        (held >= 10).then_some(())
    })
    .await;

    // The first one finishes (its server is slow no longer); the other two
    // take over what it held.
    server.set_chunk_delay("/file.bin", Duration::ZERO);
    let outcome = tokio::time::timeout(HANG, a.wait())
        .await
        .expect("the first download finishes")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dir.path("a.bin"), &server.body);
    eventually("b and c grow to 8 each", || {
        (on("/b.bin") == 8 && on("/c.bin") == 8).then_some(())
    })
    .await;
    assert!(!b.is_finished() && !c.is_finished());

    b.pause();
    c.pause();
    for handle in [b, c] {
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

/// An engine on a host of `per_host` slots where a turn lasts `turn`.
fn engine_with_turns(per_host: usize, turn: Duration) -> Engine {
    let config = NetConfig {
        max_connections_per_host: per_host,
        ..NetConfig::default()
    };
    let net = Net::new(&config).unwrap();
    net.limiter().set_turn(turn);
    Engine::new(net)
}

/// Waits until every download has received `more` bytes beyond what it has
/// now: one round of everybody making progress.
async fn everyone_gains(handles: &[&DownloadHandle], more: u64) {
    let from: Vec<u64> = handles.iter().map(|h| h.progress().downloaded).collect();
    eventually("every download gains", || {
        let connections: u16 = handles.iter().map(|h| h.progress().connections).sum();
        assert!(connections <= 2, "{connections} connections on 2 slots");
        handles
            .iter()
            .zip(&from)
            .all(|(h, from)| h.progress().downloaded >= from + more)
            .then_some(())
    })
    .await;
}

#[tokio::test]
async fn more_downloads_than_slots_take_turns() {
    // Two slots, three downloads: nobody can have a connection all the
    // time, and nobody may have to wait until another download is done.
    let server = three_files(32 * MIB, 32 * MIB, Duration::from_millis(20)).await;
    let dir = TempDir::new("turns");
    let engine = engine_with_turns(2, Duration::from_millis(300));

    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    let c = engine.start(request(server.url_for("/c.bin"), &dir.path("c.bin")));

    // Round after round, each of the three moves on. With two slots that
    // takes a change of hands every time.
    for _ in 0..4 {
        everyone_gains(&[&a, &b, &c], 128 * KIB as u64).await;
    }
    assert!(!a.is_finished() && !b.is_finished() && !c.is_finished());

    // One is paused: the other two no longer have to take turns.
    c.pause();
    assert!(matches!(c.wait().await.unwrap(), Outcome::Paused(Some(_))));
    eventually("a and b on one each", || {
        let now = [&a, &b].map(|h| h.progress().connections);
        (now == [1, 1]).then_some(())
    })
    .await;

    a.pause();
    b.pause();
    for handle in [a, b] {
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

#[tokio::test]
async fn a_turn_goes_to_the_other_download_not_to_the_next_connection_of_the_same() {
    // One slot, two downloads that want eight connections each: seven or
    // eight of each are always waiting. The slot has to change hands with
    // every turn, not after each connection of one download had it. The
    // order of the requests shows that, however slow the machine is.
    let server = three_files(32 * MIB, 32 * MIB, Duration::from_millis(20)).await;
    let dir = TempDir::new("turns-order");
    let engine = engine_with_turns(1, Duration::from_millis(300));

    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    eventually("a is running", || {
        (a.progress().downloaded > 0).then_some(())
    })
    .await;
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));

    // From the newcomer's first request (its probe) on.
    let paths = eventually("a dozen requests", || {
        let log = server.state.request_log.lock().unwrap();
        let paths: Vec<String> = log
            .iter()
            .map(|r| r.path.clone())
            .skip_while(|path| path != "/b.bin")
            .collect();
        (paths.len() >= 12).then_some(paths)
    })
    .await;
    let longest = paths.chunk_by(|x, y| x == y).map(<[_]>::len).max();
    // One each is the rule. A connection that loses its slot before it has
    // sent its request leaves a gap, so allow for a few.
    assert!(longest <= Some(3), "{paths:?}");
    assert!(!a.is_finished() && !b.is_finished());

    a.pause();
    b.pause();
    for handle in [a, b] {
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

#[tokio::test]
async fn a_download_that_cannot_resume_keeps_its_connection_through_the_turns() {
    // Two slots: a stream without ranges and two ordinary downloads. Taking
    // the stream's connection away would throw its bytes away, so the other
    // two take turns on the second slot.
    let server = three_files(64 * KIB, 32 * MIB, Duration::from_millis(20)).await;
    let stream = server.add_stream("/live", 2 * MIB);
    let dir = TempDir::new("turns-stream");
    let engine = engine_with_turns(2, Duration::from_millis(200));

    let live = engine.start(request(server.url_for("/live"), &dir.path("live.bin")));
    eventually("the stream is running", || {
        (live.progress().downloaded > 0).then_some(())
    })
    .await;
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    let c = engine.start(request(server.url_for("/c.bin"), &dir.path("c.bin")));
    for _ in 0..3 {
        everyone_gains(&[&b, &c], 128 * KIB as u64).await;
    }

    let outcome = tokio::time::timeout(HANG, live.wait())
        .await
        .expect("the stream finishes")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dir.path("live.bin"), &stream);
    assert_eq!(
        server.state.requests_to("/live").len(),
        2,
        "the probe and one download: it was never started again"
    );

    b.pause();
    c.pause();
    for handle in [b, c] {
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

#[tokio::test]
async fn a_download_is_done_with_its_last_byte_while_the_others_take_turns() {
    // Two slots, three downloads, turns of the usual two seconds. The small
    // file is fetched by one connection at a time while its other seven
    // wait for a slot. Once it has every byte they have nothing to wait
    // for: it must finish then, not when each of them has won a turn.
    let small = 3000 * KIB;
    let server = three_files(small, 64 * MIB, Duration::from_millis(20)).await;
    let dir = TempDir::new("turns-done");
    let net = Net::new(&NetConfig {
        max_connections_per_host: 2,
        ..NetConfig::default()
    })
    .unwrap();
    let engine = Engine::new(net.clone());

    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    let c = engine.start(request(server.url_for("/c.bin"), &dir.path("c.bin")));

    eventually("the small file has every byte", || {
        (a.progress().downloaded == small as u64).then_some(())
    })
    .await;
    // From here on nobody wins a turn any more: whoever waits for one waits
    // until another download is done.
    net.limiter().set_turn(Duration::from_secs(60 * 60));
    let outcome = tokio::time::timeout(HANG, a.wait())
        .await
        .expect("a download with every byte finishes")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dir.path("a.bin"), &server.body);
    assert!(!b.is_finished() && !c.is_finished());

    // It left the host with that: the two slots are for the other two.
    eventually("b and c on one each", || {
        let now = [&b, &c].map(|h| h.progress().connections);
        (now == [1, 1]).then_some(())
    })
    .await;

    b.pause();
    c.pause();
    for handle in [b, c] {
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

#[tokio::test]
async fn a_download_is_done_with_its_last_byte_while_streams_hold_every_slot() {
    // Two slots. A stream that can't resume has one for good; the small
    // file is fetched on the other, range after range, and a second stream
    // waits. When the file's last range is in, the slot goes to that
    // stream, and neither stream will ever give one up. Seven connections
    // of the finished file are still in the queue: it must not wait there
    // until a stream ends.
    let small = 3000 * KIB;
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(10),
        ..ServerConfig::new(small)
    })
    .await;
    for path in ["/live-1", "/live-2"] {
        server.add_stream(path, 16 * MIB);
        // About 320 KiB/s: neither stream ends while this test runs.
        server.set_chunk_delay(path, Duration::from_millis(50));
    }
    let dir = TempDir::new("streams-done");
    // A turn that never ends: the file keeps its connection to the end.
    let engine = engine_with_turns(2, Duration::from_secs(3600));

    // The second stream is probed now, so that later it only has to wait
    // for a slot.
    let second = server.url_for("/live-2");
    let probed = engine.probe(&UrlSource::new(second.clone())).await.unwrap();

    let first = engine.start(request(server.url_for("/live-1"), &dir.path("1.bin")));
    eventually("the first stream is running", || {
        (first.progress().downloaded > 0).then_some(())
    })
    .await;
    let file = engine.start(request(server.url(), &dir.path("file.bin")));
    eventually("the file is running", || {
        (file.progress().downloaded > 0).then_some(())
    })
    .await;
    let mut waiting = request(second, &dir.path("2.bin"));
    waiting.probe = Some(probed);
    let second = engine.start(waiting);

    eventually("the file has every byte", || {
        (file.progress().downloaded == small as u64).then_some(())
    })
    .await;
    // Before either stream ends: that is asserted below.
    let outcome = tokio::time::timeout(HANG, file.wait())
        .await
        .expect("a download with every byte finishes")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dir.path("file.bin"), &server.body);

    // Its slot went to the stream that waited, and both are still at it.
    eventually("the second stream is running", || {
        (second.progress().downloaded > 0).then_some(())
    })
    .await;
    assert!(!first.is_finished() && !second.is_finished());

    for handle in [first, second] {
        handle.pause();
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(None)
        ));
    }
}

/// A source whose link expires once, and whose fresh link is on another
/// server.
#[derive(Debug)]
struct Moving {
    first: Url,
    then: Url,
}

impl Source for Moving {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = SourceRequest::new(self.first.clone());
        Box::pin(async move { Ok(req) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = SourceRequest::new(self.then.clone());
        Box::pin(async move { Ok(req) })
    }
}

#[tokio::test]
async fn a_download_that_moves_to_another_host_takes_every_connection_along() {
    // Two slots per host, eight connections: two fetch from the first
    // server and six wait for a slot there when its link expires. The fresh
    // link is on a second server (same file, another port). The six must
    // follow the download there and ask for their slots as its connections,
    // not arrive with a slot of the first server and get in as strangers.
    let old = serve(ServerConfig::new(8 * MIB)).await;
    let gate = old.hold("/file.bin", 64 * KIB as u64);
    let new = serve(ServerConfig {
        chunk_delay: Duration::from_millis(20),
        ..ServerConfig::new(8 * MIB)
    })
    .await;
    let net = Net::new(&NetConfig {
        max_connections_per_host: 2,
        ..NetConfig::default()
    })
    .unwrap();
    let engine = Engine::new(net.clone());
    let dir = TempDir::new("moved");
    let dest = dir.path("out.bin");
    let source = Arc::new(Moving {
        first: old.url(),
        then: new.url(),
    });
    let mut req = DownloadRequest::new(source, &dest);
    req.options = options();

    let handle = engine.start(req);
    holds(&gate, 2).await;
    // The link expires: the first server cuts what it was sending and
    // answers 403 from now on.
    *old.state.valid_path.lock().unwrap() = "/gone".into();
    gate.open();

    // On the second server the download is the only party from its first
    // request to its last, so both slots are its share all the time. A
    // connection that got in outside of it would be a second party there,
    // and halve that.
    let limiter = net.limiter();
    let deadline = Instant::now() + HANG;
    let mut most = 0;
    while !handle.is_finished() {
        assert!(Instant::now() < deadline, "{:?}", handle.progress());
        assert_eq!(
            limiter.share(&new.url()).unwrap(),
            2,
            "a connection outside the download"
        );
        most = most.max(2 - limiter.available(&new.url()).unwrap());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let outcome = handle.wait().await.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &new.body);

    assert!(!new.state.requests_to("/file.bin").is_empty());
    // (Not the download's own count: a connection to the first server that
    // has not noticed the cut yet is in it.)
    assert_eq!(most, 2, "it used both slots there");
    // Nothing of it is left on either host.
    for server in [&old, &new] {
        assert_eq!(limiter.available(&server.url_for("/file.bin")).unwrap(), 2);
    }
}

/// A source that asks the file's own host for a fresh link, as one that
/// reads the link from a page there: that request needs a connection slot
/// of the host too.
#[derive(Debug)]
struct AskingTheHost {
    net: Net,
    page: Url,
    first: Url,
    then: Url,
}

impl Source for AskingTheHost {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = SourceRequest::new(self.first.clone());
        Box::pin(async move { Ok(req) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async move {
            // It has something else to do first, such as a request to
            // another host. The download's connections go on meanwhile.
            tokio::time::sleep(Duration::from_millis(300)).await;
            let page = self.net.send_builder(self.net.get(self.page.clone()));
            page.await?.bytes().await?;
            Ok(SourceRequest::new(self.then.clone()))
        })
    }
}

#[tokio::test]
async fn a_fresh_link_can_be_fetched_from_a_host_the_download_fills() {
    // Two slots, eight connections: whenever one lets go of its slot, the
    // next of its download has it. When the link expires, the page with the
    // fresh one is on the same host. The connections have no use for a slot
    // until that link is there, so they must not keep the page from it.
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = server.hold("/file.bin", 64 * KIB as u64);
    server.add_file("/page", 100, "\"page\"");
    let net = Net::new(&NetConfig {
        max_connections_per_host: 2,
        ..NetConfig::default()
    })
    .unwrap();
    let dir = TempDir::new("refresh-full-host");
    let dest = dir.path("out.bin");
    let source = Arc::new(AskingTheHost {
        net: net.clone(),
        page: server.url_for("/page"),
        first: server.url(),
        then: server.url_for("/fresh.bin"),
    });
    let mut req = DownloadRequest::new(source, &dest);
    req.options = options();

    let handle = Engine::new(net.clone()).start(req);
    holds(&gate, 2).await;
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    gate.open();

    let outcome = tokio::time::timeout(HANG, handle.wait())
        .await
        .expect("the download gets its fresh link")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    assert_eq!(server.state.requests_to("/page").len(), 1);
    assert_eq!(net.limiter().available(&server.url()).unwrap(), 2);
}

/// A source whose fresh link never comes.
#[derive(Debug)]
struct NeverAgain(Url);

impl Source for NeverAgain {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = SourceRequest::new(self.0.clone());
        Box::pin(async move { Ok(req) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_pause_does_not_wait_for_a_fresh_link() {
    let server = serve(ServerConfig::new(8 * MIB)).await;
    let gate = server.hold("/file.bin", 64 * KIB as u64);
    let dir = TempDir::new("pause-refresh");
    let engine = engine(4);
    let source = Arc::new(NeverAgain(server.url()));
    let mut req = DownloadRequest::new(source, dir.path("out.bin"));
    req.options = options();

    let handle = engine.start(req);
    eventually("four connections", || {
        (handle.progress().connections == 4).then_some(())
    })
    .await;
    *server.state.valid_path.lock().unwrap() = "/gone".into();
    gate.open();
    eventually("every connection is gone", || {
        (handle.progress().connections == 0).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    handle.pause();
    let outcome = tokio::time::timeout(HANG, handle.wait())
        .await
        .expect("the pause ends the wait for the link")
        .unwrap();
    assert!(matches!(outcome, Outcome::Paused(Some(_))), "{outcome:?}");
}

/// Runs one download on both slots of a host, as `setup` slows it down, and
/// then a small second one. The first receives nothing more, and still the
/// second must get a connection.
async fn a_second_download_gets_past(name: &str, setup: impl FnOnce(&Server, &DownloadOptions)) {
    let server = three_files(8 * MIB, 256 * KIB, Duration::ZERO).await;
    let dir = TempDir::new(name);
    let engine = engine(2);
    let mut first = request(server.url(), &dir.path("a.bin"));
    setup(&server, &first.options);
    first.options.write_buffer = 1;

    let a = engine.start(first);
    eventually("a on both slots", || {
        (a.progress().connections == 2).then_some(())
    })
    .await;
    // Both connections have what they get at first, and wait.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    let outcome = tokio::time::timeout(HANG, b.wait())
        .await
        .expect("the second download gets a connection")
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert!(!a.is_finished());

    a.pause();
    assert!(matches!(a.wait().await.unwrap(), Outcome::Paused(Some(_))));
}

#[tokio::test]
async fn a_connection_that_receives_nothing_is_given_up_too() {
    // The server sends 16 KiB on each connection and then nothing. There is
    // no next chunk after which to look who is waiting.
    a_second_download_gets_past("yield-stalled", |server, _| {
        server.hold("/file.bin", 16 * KIB as u64);
    })
    .await;
}

#[tokio::test]
async fn a_connection_that_waits_for_the_speed_limit_is_given_up_too() {
    // The first download has a limit of its own of one byte per second. What
    // each connection received in one go takes it hours.
    a_second_download_gets_past("yield-limited", |_, options| {
        options.limit.set_rate(1);
    })
    .await;
}

// ---------------------------------------------------------------------------
// The engine-wide speed limit
// ---------------------------------------------------------------------------

/// Low on purpose. Each connection may be ahead of the limit by one piece of
/// 16 KiB, and a download may save up a quarter second. The lower the limit,
/// the longer the moments these two bridge in which the machine has no time
/// for the test.
const LIMIT: u64 = 256 * KIB as u64;

/// What a connection receives, waits for and counts at a time.
const PIECE: u64 = 16 * KIB as u64;

/// Counts every piece as soon as the limit has let it through.
fn counting(mut request: DownloadRequest) -> DownloadRequest {
    request.options.write_buffer = 1;
    request
}

/// Bytes each download has received, as the downloads report it.
fn received(handles: &[&DownloadHandle]) -> Vec<u64> {
    handles.iter().map(|h| h.progress().downloaded).collect()
}

/// The most that some downloads may have received under a limit. The time
/// that has passed is part of it, because a limit is about time. It only
/// errs on the safe side: a busy machine makes downloads receive less, and
/// the time that is measured longer, so this holds on any machine.
struct Allowance {
    /// Received before the limit was set.
    before: u64,
    since: Instant,
    limit: u64,
}

impl Allowance {
    /// Sets the limit, while `handles` run on `connections` connections.
    fn set(engine: &Engine, limit: u64, handles: &[&DownloadHandle], connections: u64) -> Self {
        let since = Instant::now();
        engine.global_limit().set_rate(limit);
        // Pieces that the limit before this one let through are counted a
        // moment later.
        let on_the_way = connections * PIECE;
        Self {
            before: received(handles).iter().sum::<u64>() + on_the_way,
            since,
            limit,
        }
    }

    #[track_caller]
    fn check(&self, handles: &[&DownloadHandle]) {
        let total: u64 = received(handles).iter().sum();
        let seconds = self.since.elapsed().as_secs_f64();
        // A quarter second may be saved up.
        let most = self.before as f64 + self.limit as f64 * (seconds + 0.25);
        assert!(
            total as f64 <= most,
            "{total} bytes after {seconds:.2} s, {most:.0} allowed"
        );
    }
}

/// Looks at `handles` for `length`, again and again, until the speeds they
/// had fit. They are given as parts of `limit`.
///
/// How fast a download is can only be seen in real time, and a machine that
/// is busy with other things can spoil any window. It can't make one fit that
/// the rule under test would never bring about, so one that fits is proof.
/// The callers say what they would see if the rule were broken; the margins
/// to that are wide. The rules themselves are tested to a few percent, on a
/// clock the test moves, in `rate.rs`.
async fn window(
    what: &str,
    handles: &[&DownloadHandle],
    limit: u64,
    length: Duration,
    fits: impl Fn(&[f64]) -> bool,
) {
    let mut seen = Vec::new();
    let deadline = Instant::now() + HANG;
    while Instant::now() < deadline {
        let from = received(handles);
        let start = Instant::now();
        tokio::time::sleep(length).await;
        let seconds = start.elapsed().as_secs_f64();
        let parts: Vec<f64> = received(handles)
            .iter()
            .zip(from)
            .map(|(to, from)| (to - from) as f64 / seconds / limit as f64)
            .collect();
        assert!(!handles.iter().any(|h| h.is_finished()), "over: {seen:.2?}");
        if fits(&parts) {
            println!("{what}: {parts:.2?} after {} others", seen.len());
            return;
        }
        seen.push(parts);
    }
    panic!("never seen: {what}: {seen:.2?}");
}

/// Every part of the whole is between `low` and `high`, and the whole is
/// what the limit allows, give or take 15%.
fn shared(parts: &[f64], low: f64, high: f64) -> bool {
    let total: f64 = parts.iter().sum();
    (0.85..=1.15).contains(&total)
        && parts
            .iter()
            .all(|part| (low..=high).contains(&(part / total)))
}

#[tokio::test]
async fn a_speed_limit_is_shared_evenly_between_downloads() {
    // Two downloads on eight connections each and a stream of unknown
    // length on one. The host has slots for all of them, so nothing here is
    // about connections.
    let server = three_files(24 * MIB, 24 * MIB, Duration::ZERO).await;
    server.add_stream("/live", 24 * MIB);
    let dir = TempDir::new("limit-shared");
    let engine = engine(64);
    let allowance = Allowance::set(&engine, LIMIT, &[], 0);
    let start = |path: &str, name: &str| {
        engine.start(counting(request(server.url_for(path), &dir.path(name))))
    };

    let a = start("/file.bin", "a.bin");
    let b = start("/b.bin", "b.bin");
    let live = start("/live", "live.bin");
    let all = [&a, &b, &live];

    // Divided by connections, the stream would get 6% at most.
    let length = Duration::from_secs(5);
    window("a third each", &all, LIMIT, length, |parts| {
        shared(parts, 0.25, 0.42)
    })
    .await;
    allowance.check(&all);

    // One of the three is paused: the other two share the whole limit. If
    // its part were kept for it, they would get two thirds.
    b.pause();
    assert!(matches!(b.wait().await.unwrap(), Outcome::Paused(Some(_))));
    let two = [&a, &live];
    window("a half each", &two, LIMIT, length, |parts| {
        shared(parts, 0.40, 0.60)
    })
    .await;
    allowance.check(&two);

    a.pause();
    live.pause();
    assert!(matches!(a.wait().await.unwrap(), Outcome::Paused(Some(_))));
    assert!(matches!(live.wait().await.unwrap(), Outcome::Paused(None)));
}

#[tokio::test]
async fn one_connection_gets_as_much_of_the_limit_as_eight_on_another_host() {
    let (many, one) = (
        serve(ServerConfig::new(24 * MIB)).await,
        serve(ServerConfig::new(24 * MIB)).await,
    );
    let dir = TempDir::new("limit-hosts");
    let engine = engine(16);
    engine.global_limit().set_rate(LIMIT);

    let a = engine.start(counting(request(many.url(), &dir.path("a.bin"))));
    let mut single = counting(request(one.url(), &dir.path("b.bin")));
    single.options.connections = 1;
    let b = engine.start(single);
    let both = [&a, &b];
    eventually("both on all connections", || {
        let now = both.map(|h| h.progress().connections);
        (now == [8, 1] && received(&both).iter().all(|&n| n > 0)).then_some(())
    })
    .await;

    // The same again after the limit was raised while they run. Divided by
    // connections, the single one would get 11%.
    for limit in [LIMIT, 2 * LIMIT] {
        let allowance = Allowance::set(&engine, limit, &both, 9);
        window(
            "a half each",
            &both,
            limit,
            Duration::from_secs(4),
            |parts| shared(parts, 0.40, 0.60),
        )
        .await;
        allowance.check(&both);
    }

    for handle in [a, b] {
        handle.pause();
        assert!(matches!(
            handle.wait().await.unwrap(),
            Outcome::Paused(Some(_))
        ));
    }
}

#[tokio::test]
async fn progress_is_steady_under_a_limit() {
    // One download on eight connections to a server far faster than the
    // limit: what a connection takes from it in one go is more than a second
    // of the limit. The bytes still count as they are earned.
    let server = serve(ServerConfig::new(24 * MIB)).await;
    let dir = TempDir::new("limit-steady");
    let engine = engine(16);
    engine.global_limit().set_rate(256 * KIB as u64);
    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    // Past the first chunks, which are small. They grow with every one.
    eventually("a is under way", || {
        (a.progress().downloaded >= MIB as u64).then_some(())
    })
    .await;

    // How often it moves in five seconds. With every connection writing four
    // times a second that is dozens of times; if a connection's whole chunk
    // counted at once, it would be five, or fewer on a busy machine. So one
    // stretch of five seconds with many is proof, and there has to be one.
    let deadline = Instant::now() + HANG;
    let mut counts = Vec::new();
    while counts.last().is_none_or(|&moves| moves < 15) {
        assert!(
            Instant::now() < deadline,
            "in five seconds each: {counts:?}"
        );
        let mut seen = a.progress().downloaded;
        let mut moves = 0;
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let now = a.progress().downloaded;
            moves += usize::from(now > seen);
            seen = now;
        }
        counts.push(moves);
    }
    println!("moves: {counts:?}");

    a.pause();
    assert!(matches!(a.wait().await.unwrap(), Outcome::Paused(Some(_))));
}

#[tokio::test]
async fn the_limit_holds_while_downloads_take_turns() {
    // One slot, two downloads, short turns, and a limit so low that every
    // chunk has to wait for longer than a turn. A connection given up in the
    // middle of that wait must not mean that the next one starts afresh.
    let server = three_files(32 * MIB, 32 * MIB, Duration::ZERO).await;
    let dir = TempDir::new("limit-turns");
    let engine = engine_with_turns(1, Duration::from_millis(100));
    let limit = 4 * KIB as u64;
    let start = Instant::now();
    engine.global_limit().set_rate(limit);

    let a = engine.start(request(server.url(), &dir.path("a.bin")));
    let b = engine.start(request(server.url_for("/b.bin"), &dir.path("b.bin")));
    let both = [&a, &b];
    eventually("both receive", || {
        received(&both).iter().all(|&n| n > 0).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let total: u64 = received(&both).iter().sum();
    // Each may be a chunk or two ahead of what it has earned. The first
    // chunk of a connection is about 8 KiB. (The time measured starts before
    // the first byte and ends after the count: a busy machine only allows
    // more.)
    let allowed = limit as f64 * start.elapsed().as_secs_f64() + 96.0 * KIB as f64;
    println!("{total} bytes, {allowed:.0} allowed");
    assert!(
        total as f64 <= allowed,
        "{total} bytes, {allowed:.0} allowed"
    );

    for handle in [a, b] {
        handle.pause();
        handle.wait().await.unwrap();
    }
}

#[tokio::test]
async fn a_slow_download_leaves_the_rest_of_the_limit_to_the_others() {
    // The stream's server sends at most 50 KiB/s (16 KiB every 320 ms), far
    // less than a third of the limit. It keeps that; the other two divide
    // what it leaves, instead of a third each.
    let limit = 2 * LIMIT;
    let server = three_files(24 * MIB, 24 * MIB, Duration::ZERO).await;
    server.add_stream("/live", 8 * MIB);
    server.set_chunk_delay("/live", Duration::from_millis(320));
    let dir = TempDir::new("limit-slow");
    let engine = engine(64);
    let allowance = Allowance::set(&engine, limit, &[], 0);
    let start = |path: &str, name: &str| {
        engine.start(counting(request(server.url_for(path), &dir.path(name))))
    };

    let a = start("/file.bin", "a.bin");
    let b = start("/b.bin", "b.bin");
    let live = start("/live", "live.bin");
    let all = [&a, &b, &live];

    // The stream isn't held back, so it gets about a tenth, what its server
    // sends. Both others get more than a third.
    let length = Duration::from_secs(6);
    window("what the stream leaves", &all, limit, length, |parts| {
        let whole: f64 = parts.iter().sum();
        (0.85..=1.15).contains(&whole)
            && (0.06..=0.13).contains(&parts[2])
            && parts[..2].iter().all(|&part| part >= 0.37)
    })
    .await;
    allowance.check(&all);

    for handle in [a, b, live] {
        handle.pause();
        handle.wait().await.unwrap();
    }
}

#[tokio::test]
async fn the_limit_can_be_changed_and_lifted_while_downloads_run() {
    let server = three_files(24 * MIB, 24 * MIB, Duration::ZERO).await;
    let dir = TempDir::new("limit-live");
    let engine = engine(64);
    let low = 64 * KIB as u64;
    let allowance = Allowance::set(&engine, low, &[], 0);

    let start = |path: &str, name: &str| {
        engine.start(counting(request(server.url_for(path), &dir.path(name))))
    };
    let a = start("/file.bin", "a.bin");
    let b = start("/b.bin", "b.bin");
    let both = [&a, &b];
    eventually("both on all connections", || {
        let now = both.map(|h| h.progress().connections);
        (now == [8, 8]).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    allowance.check(&both);

    // Four times the rate. At the old one they would get a quarter of it.
    let high = 4 * low;
    let allowance = Allowance::set(&engine, high, &both, 16);
    window(
        "the higher rate",
        &both,
        high,
        Duration::from_secs(3),
        |parts| parts.iter().sum::<f64>() >= 0.8,
    )
    .await;
    allowance.check(&both);

    // An eighth of that, from this moment on. At the old rate they would
    // get twice as much in four seconds as they may.
    let allowance = Allowance::set(&engine, high / 8, &both, 16);
    assert_eq!(engine.global_limit().rate(), high / 8);
    tokio::time::sleep(Duration::from_secs(4)).await;
    allowance.check(&both);

    // No limit. The one just before it would make the rest take hours, so
    // if it arrives at all, the limit was lifted.
    engine.global_limit().set_rate(KIB as u64);
    engine.global_limit().set_rate(0);
    for (handle, name) in [(a, "a.bin"), (b, "b.bin")] {
        let outcome = tokio::time::timeout(HANG, handle.wait())
            .await
            .expect("the limit is lifted")
            .unwrap();
        assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
        assert!(dir.path(name).exists());
    }
    assert_file(&dir.path("a.bin"), &server.body);
}
