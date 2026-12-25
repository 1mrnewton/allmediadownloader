//! Servers that allow only a few connections, and links that expire: a `403`
//! can mean either.

#![allow(clippy::unwrap_used)]

use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU16, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_engine::{
    BoxFuture, DownloadControl, DownloadHandle, DownloadOptions, DownloadRequest, Engine,
    EngineError, Outcome, Source, SourceRequest,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Server, ServerConfig, serve};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

fn engine() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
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
    let mut request = DownloadRequest::new(link.clone(), dir.path("out.bin"));
    request.options = DownloadOptions {
        connections: 8,
        min_split: 128 * KIB as u64,
        write_buffer: 64 * KIB,
        retry_delay: Duration::from_millis(10),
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
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(1),
        ..ServerConfig::new(3 * MIB + 77)
    })
    .await;
    server.state.max_conns.store(cap, Ordering::SeqCst);
    server.state.cap_status.store(status, Ordering::SeqCst);
    let dir = TempDir::new(&format!("cap-{status}-{cap}"));
    let link = Link::new(&server, None);

    let result = start(&link, &dir).wait().await;

    assert_complete(result, &dir, &server.body);
    let rejected = server.state.rejected.load(Ordering::SeqCst);
    assert!(rejected > 0, "the cap was met");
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
        server.state.max_conns.store(2, Ordering::SeqCst);
        server.state.cap_status.store(status, Ordering::SeqCst);
        server.state.header_delay_ms.store(1000, Ordering::SeqCst);
        let dir = TempDir::new(&format!("early-{status}"));
        let link = Link::new(&server, None);

        let handle = start(&link, &dir);
        let state = server.state.clone();
        tokio::spawn(async move {
            // Only the first answers are slow.
            tokio::time::sleep(Duration::from_millis(500)).await;
            state.header_delay_ms.store(0, Ordering::SeqCst);
        });
        assert_complete(handle.wait().await, &dir, &server.body);
        assert_eq!(link.refreshes(), 0);
    }
}

#[tokio::test]
async fn a_pause_does_not_wait_for_the_verdict_on_a_refusal() {
    let server = serve(ServerConfig::new(MIB)).await;
    server.state.max_conns.store(2, Ordering::SeqCst);
    server.state.cap_status.store(403, Ordering::SeqCst);
    server.state.header_delay_ms.store(5000, Ordering::SeqCst);
    let dir = TempDir::new("pause");
    let link = Link::new(&server, None);
    let handle = start(&link, &dir);
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.state.rejected.load(Ordering::SeqCst) < 6 {
        assert!(Instant::now() < deadline, "nobody was refused");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let paused_at = Instant::now();
    handle.pause();
    let outcome = handle.wait().await.unwrap();

    assert!(matches!(outcome, Outcome::Paused(Some(_))), "{outcome:?}");
    assert!(paused_at.elapsed() < Duration::from_secs(3));
}

/// Waits until the server has sent so many bytes. Unlike the progress of the
/// download, this doesn't lag behind when the disk is busy: the link has to
/// expire while there is something left to ask for.
async fn wait_for_sent(server: &Server, bytes: u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while server.state.bytes_served.load(Ordering::SeqCst) < bytes {
        assert!(Instant::now() < deadline, "the server sends nothing");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A download whose link dies on the way. The connection for the start of
/// the file is slow, so the others run out of work, and ask for more on the
/// dead link, while that one still gets data (with `run_on`).
async fn expire(name: &str, status: u16, run_on: bool, fresh: bool) -> (Arc<Link>, TempDir) {
    // Slow enough that the link is dead long before anyone needs it again,
    // also when the machine is busy. The first connection is much slower
    // still: timers that all fire late make the others slow, too, and there
    // has to be something left when they are done.
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(10),
        ..ServerConfig::new(8 * MIB + 77)
    })
    .await;
    server.state.slow_first_ms.store(60, Ordering::SeqCst);
    server.state.expired_status.store(status, Ordering::SeqCst);
    server.state.expired_run_on.store(run_on, Ordering::SeqCst);
    let dir = TempDir::new(name);
    let link = Link::new(&server, fresh.then_some("/fresh.bin"));

    let handle = start(&link, &dir);
    wait_for_sent(&server, 512 * KIB as u64).await;
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    let result = tokio::time::timeout(Duration::from_secs(20), handle.wait())
        .await
        .expect("the download goes on or ends");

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
    let server = serve(ServerConfig {
        chunk_delay: Duration::from_millis(30),
        ..ServerConfig::new(3 * MIB)
    })
    .await;
    server.state.max_conns.store(2, Ordering::SeqCst);
    server.state.cap_status.store(403, Ordering::SeqCst);
    let dir = TempDir::new("cap-and-expiry");
    let link = Link::new(&server, Some("/fresh.bin"));

    let handle = start(&link, &dir);
    wait_for_sent(&server, 512 * KIB as u64).await;
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    let result = handle.wait().await;

    assert_complete(result, &dir, &server.body);
    assert_eq!(link.refreshes(), 1);
}
