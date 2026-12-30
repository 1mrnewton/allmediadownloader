//! Servers that allow only a few connections, and links that expire: a `403`
//! can mean either.

#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_engine::{
    BoxFuture, DownloadControl, DownloadHandle, DownloadOptions, DownloadRequest, Engine,
    EngineError, Outcome, Source, SourceRequest,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Gate, Server, ServerConfig, serve};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// How often the HTTP layer sends a request that is turned away with a 429
/// or a 503, before the engine hears of it. A 403 it doesn't repeat.
const ATTEMPTS: usize = 2;

fn engine() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: ATTEMPTS as u32,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        // No test ends because a server that is held says nothing.
        read_timeout: Duration::from_secs(60 * 60),
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

/// What each connection gets before the server holds it: less than an eighth
/// of the smallest file here, so no download is over before the test lets it.
const HELD_AT: u64 = 64 * KIB as u64;

/// Waits for something that has to happen, however busy the machine is. The
/// time limit is only there to end a test that hangs.
async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(120), future).await {
        Ok(value) => value,
        Err(_) => panic!("never happened: {what}"),
    }
}

/// Waits until `there` is true.
async fn until(what: &str, there: impl Fn() -> bool) {
    soon(what, async {
        while !there() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// Waits until the server has let `cap` of the eight connections in, which
/// `gate` holds, and refused the others so often that the engine hears of
/// it. With the gate open any earlier, a repeat of the HTTP layer could find
/// a place, and the engine would never see a refusal.
async fn cap_met(server: &Server, gate: &Gate, cap: usize) {
    soon("the cap is full", gate.holds(cap)).await;
    let attempts = match server.state.cap_status.load(Ordering::SeqCst) {
        403 => 1,
        _ => ATTEMPTS,
    };
    until("the others are refused for good", || {
        server.state.rejected.load(Ordering::SeqCst) >= (8 - cap) * attempts
    })
    .await;
}

/// A folder of its own per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("limits-{name}-{}", std::process::id()));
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

/// The server's file. A fresh link leads to `fresh`, if there is one.
#[derive(Debug)]
struct Link {
    url: Url,
    fresh: Option<Url>,
    refreshes: AtomicUsize,
    /// The download, to see what it is doing when it asks for a link.
    control: OnceLock<DownloadControl>,
    receiving_at_refresh: AtomicU16,
}

impl Link {
    fn new(server: &Server, fresh: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            url: server.url(),
            fresh: fresh.map(|path| server.url_for(path)),
            refreshes: AtomicUsize::new(0),
            control: OnceLock::new(),
            receiving_at_refresh: AtomicU16::new(0),
        })
    }

    fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }
}

impl Source for Link {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async { Ok(SourceRequest::new(self.url.clone())) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        let receiving = self.control.get().unwrap().progress().connections;
        self.receiving_at_refresh.store(receiving, Ordering::SeqCst);
        Box::pin(async {
            let url = self.fresh.clone().ok_or(EngineError::LinkExpired)?;
            Ok(SourceRequest::new(url))
        })
    }
}

/// Starts a download that asks for eight connections.
fn start(link: &Arc<Link>, dir: &TempDir) -> DownloadHandle {
    start_with(link, dir, Duration::from_millis(10))
}

/// The same with another wait before a connection that failed tries again.
fn start_with(link: &Arc<Link>, dir: &TempDir, retry_delay: Duration) -> DownloadHandle {
    let mut request = DownloadRequest::new(link.clone(), dir.path("out.bin"));
    request.options = DownloadOptions {
        connections: 8,
        min_split: 128 * KIB as u64,
        write_buffer: 64 * KIB,
        retry_delay,
        ..DownloadOptions::default()
    };
    let handle = engine().start(request);
    link.control.set(handle.control()).unwrap();
    handle
}

#[track_caller]
fn assert_complete(result: Result<Outcome, EngineError>, dir: &TempDir, expected: &[u8]) {
    let outcome = result.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    let got = std::fs::read(dir.path("out.bin")).unwrap();
    // Not `assert_eq!`, which would print megabytes.
    assert!(got == expected, "the bytes differ from the server's");
}

async fn capped(status: u16, cap: usize) {
    let server = serve(ServerConfig::new(3 * MIB + 77)).await;
    let gate = server.hold("/file.bin", HELD_AT);
    server.state.max_conns.store(cap, Ordering::SeqCst);
    server.state.cap_status.store(status, Ordering::SeqCst);
    let dir = TempDir::new(&format!("cap-{status}-{cap}"));
    let link = Link::new(&server, None);

    // A 429 or 503 makes a connection step aside at once. If it came back
    // after a wait instead, the download would never end. A 403 can also
    // stand for an expired link, and is asked about again after a wait.
    let retry_delay = match status {
        403 => Duration::from_millis(10),
        _ => Duration::from_secs(60 * 60),
    };
    let handle = start_with(&link, &dir, retry_delay);
    cap_met(&server, &gate, cap).await;
    gate.open();
    let result = soon("the download", handle.wait()).await;

    assert_complete(result, &dir, &server.body);
    assert_eq!(link.refreshes(), 0, "the link never expired");
}

#[tokio::test]
async fn a_cap_answered_with_403_is_kept_to() {
    for cap in [1, 2, 4] {
        capped(403, cap).await;
    }
}

#[tokio::test]
async fn a_cap_answered_with_429_is_kept_to() {
    for cap in [1, 2, 4] {
        capped(429, cap).await;
    }
}

#[tokio::test]
async fn a_cap_answered_with_503_is_kept_to() {
    for cap in [1, 2, 4] {
        capped(503, cap).await;
    }
}

#[tokio::test]
async fn a_refusal_that_arrives_before_the_first_byte_is_still_a_cap() {
    // The refusals are there at once, the connections that got in hear
    // nothing for much longer than all retries of a refused one take.
    for status in [403, 429, 503] {
        let server = serve(ServerConfig::new(MIB)).await;
        let gate = server.hold("/file.bin", 0);
        server.state.max_conns.store(2, Ordering::SeqCst);
        server.state.cap_status.store(status, Ordering::SeqCst);
        let dir = TempDir::new(&format!("early-{status}"));
        let link = Link::new(&server, None);

        let handle = start(&link, &dir);
        cap_met(&server, &gate, 2).await;
        // Time for a wrong conclusion. The right one doesn't depend on it.
        tokio::time::sleep(Duration::from_millis(500)).await;
        gate.open();
        let result = soon("the download", handle.wait()).await;
        assert_complete(result, &dir, &server.body);
        assert_eq!(link.refreshes(), 0);
    }
}

#[tokio::test]
async fn a_pause_does_not_wait_for_the_verdict_on_a_refusal() {
    let server = serve(ServerConfig::new(MIB)).await;
    // Never opened: there is no verdict. If the pause gets through, it
    // didn't wait for one.
    let gate = server.hold("/file.bin", 0);
    server.state.max_conns.store(2, Ordering::SeqCst);
    server.state.cap_status.store(403, Ordering::SeqCst);
    let dir = TempDir::new("pause");
    let link = Link::new(&server, None);
    let handle = start(&link, &dir);
    cap_met(&server, &gate, 2).await;

    handle.pause();
    let outcome = soon("the pause", handle.wait()).await.unwrap();

    assert!(matches!(outcome, Outcome::Paused(Some(_))), "{outcome:?}");
}

/// A download whose link dies on the way, while the server holds all eight
/// connections. With `run_on` they deliver what they were asked for all the
/// same. The one for the start of the file is held longer: the others run out
/// of work, and ask for more on the dead link, while that one is still
/// receiving.
async fn expire(name: &str, status: u16, run_on: bool, fresh: bool) -> (Arc<Link>, TempDir) {
    let server = serve(ServerConfig::new(8 * MIB + 77)).await;
    let slow_one = server.hold_first("/file.bin", HELD_AT);
    let others = server.hold("/file.bin", HELD_AT);
    server.state.expired_status.store(status, Ordering::SeqCst);
    server.state.expired_run_on.store(run_on, Ordering::SeqCst);
    let dir = TempDir::new(name);
    let link = Link::new(&server, fresh.then_some("/fresh.bin"));

    let handle = start(&link, &dir);
    let receiving = || handle.progress().connections;
    soon("all are held", async {
        tokio::join!(slow_one.holds(1), others.holds(7))
    })
    .await;
    until("all have received something", || receiving() == 8).await;
    let asked = || server.state.requests_to("/file.bin").len();
    let asked_before = asked();
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    others.open();
    if run_on && status == 403 {
        // Refused, and the slow one is still at it: that looks like a cap,
        // so the others leave, and the link is kept.
        until("the others are refused and leave", || {
            asked() > asked_before && receiving() == 1
        })
        .await;
        assert_eq!(link.refreshes(), 0);
    } else if run_on {
        until("a fresh link is asked for", || link.refreshes() > 0).await;
    }
    slow_one.open();
    let result = soon("the download goes on or ends", handle.wait()).await;

    assert_eq!(link.refreshes(), 1);
    if fresh {
        assert_complete(result, &dir, &server.body);
        let on_the_fresh_link = server.state.bytes_served_on("/fresh.bin");
        assert!(on_the_fresh_link > 0);
    } else {
        let error = result.unwrap_err();
        assert!(matches!(error, EngineError::LinkExpired), "{error:?}");
        assert!(!dir.path("out.bin").exists());
    }
    (link, dir)
}

#[tokio::test]
async fn a_link_that_expires_for_all_connections_is_refreshed() {
    expire("cut", 403, false, true).await;
}

#[tokio::test]
async fn a_link_that_expires_while_old_connections_deliver_is_refreshed() {
    let (link, _dir) = expire("run-on", 403, true, true).await;
    // A 403 is no reason to give the link up while it still brings data.
    assert_eq!(link.receiving_at_refresh.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_expired_link_without_a_fresh_one_fails_as_expired() {
    expire("cut-for-good", 403, false, false).await;
    expire("run-on-for-good", 403, true, false).await;
}

#[tokio::test]
async fn a_401_or_410_is_an_expired_link_at_once() {
    for status in [401, 410] {
        let (link, _dir) = expire(&format!("gone-{status}"), status, true, true).await;
        // The slow connection was still at work on the old link.
        assert!(link.receiving_at_refresh.load(Ordering::SeqCst) > 0);
    }
}

#[tokio::test]
async fn a_link_can_expire_on_a_server_that_caps_connections() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = server.hold("/file.bin", HELD_AT);
    server.state.max_conns.store(2, Ordering::SeqCst);
    server.state.cap_status.store(403, Ordering::SeqCst);
    let dir = TempDir::new("cap-and-expiry");
    let link = Link::new(&server, Some("/fresh.bin"));

    let handle = start(&link, &dir);
    cap_met(&server, &gate, 2).await;
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    gate.open();
    let result = soon("the download", handle.wait()).await;

    assert_complete(result, &dir, &server.body);
    assert_eq!(link.refreshes(), 1);
}

/// The number of connections a host gets is changed while they are open.
#[tokio::test]
async fn a_running_download_follows_the_connections_a_host_may_have() {
    let server = serve(ServerConfig::new(16 * MIB)).await;
    let gate = server.hold("/file.bin", HELD_AT);
    let dir = TempDir::new("adjusted");
    let link = Link::new(&server, None);
    let net = Net::new(&NetConfig {
        max_connections_per_host: 2,
        read_timeout: Duration::from_secs(60 * 60),
        ..NetConfig::default()
    })
    .unwrap();
    let mut request = DownloadRequest::new(link, dir.path("out.bin"));
    // Sixteen ranges that are not split again: a connection that is closed
    // because its range became shorter is still counted by the server.
    request.options.connections = 16;
    request.options.min_split = MIB as u64;
    let handle = Engine::new(net.clone()).start(request);
    soon("two connections", gate.holds(2)).await;
    until("no more than two", || {
        server.state.requests_to("/file.bin").len() == 3
    })
    .await;

    // Four more, at once: the two that are there are still held.
    net.limiter().set_max_per_host(6);
    soon("six connections", gate.holds(6)).await;
    let state = &server.state;
    assert_eq!(state.max_active.load(Ordering::SeqCst), 6);

    // Those that are open go on, and three are left when they have ended.
    net.limiter().set_max_per_host(3);
    assert_eq!(state.active.load(Ordering::SeqCst), 6);
    // Slow enough for the next gate to come in time.
    state.chunk_delay_ms.store(5, Ordering::SeqCst);
    gate.open();
    until("no more than three are left", || {
        state.active.load(Ordering::SeqCst) <= 3
    })
    .await;
    let gate = server.hold("/file.bin", 0);
    soon("three connections", gate.holds(3)).await;
    // Time for one too many. The three that are there can't make room.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(gate.held(), 3);
    assert!(!handle.is_finished());
    state.chunk_delay_ms.store(0, Ordering::SeqCst);
    gate.open();
    let result = soon("the download", handle.wait()).await;
    assert_complete(result, &dir, &server.body);
}
