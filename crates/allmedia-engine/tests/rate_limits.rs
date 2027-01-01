//! Servers that want fewer requests: with a long wait, with a short one, and
//! without saying how long.
//!
//! The waits are the ones the apps have. The clock that they go by is stopped
//! and moved on, so that nobody sits them out.

#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_engine::{
    DownloadHandle, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome, ResumeState,
    UrlSource,
};
use allmedia_net::{Net, NetConfig, StatusCode};
use allmedia_testkit::{Server, ServerConfig, serve};
use ring::digest::{SHA256, digest};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

const CONNECTIONS: usize = 8;

/// How often the HTTP layer sends a request that is turned away.
const ATTEMPTS: usize = 4;

/// What a connection gets before the server holds it: less than an eighth of
/// the file.
const HELD_AT: u64 = 64 * KIB as u64;

fn engine() -> Engine {
    let config = NetConfig {
        // No test ends because a server that is held says nothing.
        read_timeout: Duration::from_secs(60 * 60),
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

/// Waits for something that has to happen. The clock is stopped: it goes on
/// by a few milliseconds whenever nobody has anything to do.
async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    // Twenty minutes of that clock, and only for a test that hangs.
    for _ in 0..240_000 {
        let tick = Duration::from_millis(5);
        if let Ok(value) = tokio::time::timeout(tick, &mut future).await {
            return value;
        }
    }
    panic!("never happened: {what}");
}

async fn until(what: &str, there: impl Fn() -> bool) {
    soon(what, async {
        while !there() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// A folder of its own per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("rate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("out.bin")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A server that turns away with `status`, and asks for this in `Retry-After`.
async fn server(status: u16, retry_after: &str) -> Server {
    let server = serve(ServerConfig::new(3 * MIB + 77)).await;
    server.state.cap_status.store(status, Ordering::SeqCst);
    *server.state.retry_after.lock().unwrap() = retry_after.to_owned();
    server
}

fn start(server: &Server, dir: &TempDir, resume: Option<ResumeState>) -> DownloadHandle {
    let source = Arc::new(UrlSource::new(server.url()));
    let mut request = DownloadRequest::new(source, dir.file());
    request.options = DownloadOptions {
        connections: CONNECTIONS,
        min_split: 128 * KIB as u64,
        write_buffer: 64 * KIB,
        ..DownloadOptions::default()
    };
    request.resume = resume;
    engine().start(request)
}

fn requests(server: &Server) -> usize {
    server.state.requests.load(Ordering::SeqCst)
}

fn rejected(server: &Server) -> usize {
    server.state.rejected.load(Ordering::SeqCst)
}

#[track_caller]
fn assert_complete(result: Result<Outcome, EngineError>, dir: &TempDir, server: &Server) {
    let outcome = result.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    let sum = |bytes: &[u8]| digest(&SHA256, bytes).as_ref().to_owned();
    let got = std::fs::read(dir.file()).unwrap();
    assert_eq!(sum(&got), sum(&server.body));
}

/// The wait of a download that ended because of it.
#[track_caller]
fn limited(result: Result<Outcome, EngineError>, status: u16) -> Option<Duration> {
    match result {
        Err(EngineError::RateLimited { wait, answer }) => {
            assert_eq!(answer.status().map(|s| s.as_u16()), Some(status));
            wait
        }
        other => panic!("{other:?}"),
    }
}

const HOUR: Duration = Duration::from_secs(3600);

#[track_caller]
fn assert_an_hour(wait: Option<Duration>) {
    let wait = wait.expect("the server named a time");
    assert!(
        wait <= HOUR && wait > HOUR - Duration::from_secs(60),
        "{wait:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_that_asks_for_an_hour_is_asked_once_per_connection() {
    for status in [429, 503] {
        let server = server(status, "3600").await;
        // The probe.
        server.answer_only(1);
        let dir = TempDir::new(&format!("hour-{status}"));

        let handle = start(&server, &dir, None);
        let wait = limited(soon("the end", handle.wait()).await, status);
        assert_an_hour(wait);
        assert!(rejected(&server) <= CONNECTIONS, "{}", rejected(&server));
    }
}

#[tokio::test(start_paused = true)]
async fn a_probe_that_is_turned_away_for_an_hour_is_not_repeated() {
    let server = server(429, "3600").await;
    server.answer_only(0);
    let source = UrlSource::new(server.url());
    let refused = soon("the answer", engine().probe(&source)).await;
    assert_an_hour(limited(refused.map(|_| Outcome::Paused(None)), 429));
    assert_eq!(requests(&server), 1);

    // The same when the download asks itself.
    let dir = TempDir::new("probe");
    let handle = start(&server, &dir, None);
    assert_an_hour(limited(soon("the end", handle.wait()).await, 429));
    assert_eq!(requests(&server), 2);
}

/// Whoever adds the wait to the time of day gets a time.
#[tokio::test(start_paused = true)]
async fn a_wait_that_no_clock_can_hold_is_a_year() {
    let year = Duration::from_secs(365 * 24 * 60 * 60);
    let server = server(429, "99999999999999999999999").await;
    server.answer_only(0);
    let source = UrlSource::new(server.url());
    let refused = soon("the answer", engine().probe(&source)).await;
    let refused = refused.map(|_| Outcome::Paused(None));
    assert_eq!(limited(refused, 429), Some(year));

    // Without ranges there is one connection, which ends by itself.
    server.state.ranges.store(false, Ordering::SeqCst);
    server.answer_only(1);
    let dir = TempDir::new("year");
    let handle = start(&server, &dir, None);
    let wait = limited(soon("the end", handle.wait()).await, 429);
    assert_eq!(wait, Some(year));
}

/// Three connections get something. When the server turns them away as well,
/// what they have got is kept, and the next run goes on from there.
#[tokio::test(start_paused = true)]
async fn what_came_before_the_refusal_is_kept() {
    let server = server(429, "3600").await;
    server.answer_only(1 + 3);
    let gate = server.hold("/file.bin", HELD_AT);
    let dir = TempDir::new("kept");

    let handle = start(&server, &dir, None);
    let control = handle.control();
    until("the others are turned away", || rejected(&server) == 5).await;
    gate.open();
    assert_an_hour(limited(soon("the end", handle.wait()).await, 429));
    // Those three have asked for their next range.
    assert!(rejected(&server) <= CONNECTIONS, "{}", rejected(&server));
    let state = control.resume_state().unwrap();
    let kept = state.downloaded();
    assert!(kept >= 3 * 300 * KIB as u64, "{kept}");

    server.answer_only(None);
    let before = server.state.range_log.lock().unwrap().len();
    let again = start(&server, &dir, Some(state.clone()));
    let result = soon("the download", again.wait()).await;
    assert_complete(result, &dir, &server);
    // The first one is the probe.
    for range in &server.state.range_log.lock().unwrap()[before + 1..] {
        let first = range
            .trim_start_matches("bytes=")
            .split('-')
            .next()
            .unwrap();
        let first: u64 = first.parse().unwrap();
        let mut here = state.segments.iter();
        let here = here.find(|s| (s.start..=s.end).contains(&first)).unwrap();
        assert!(first >= here.start + here.downloaded, "{range} {here:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn one_connection_gets_the_file_while_the_others_are_turned_away() {
    let server = server(429, "3600").await;
    server.state.max_conns.store(1, Ordering::SeqCst);
    let gate = server.hold("/file.bin", HELD_AT);
    let dir = TempDir::new("one");

    let handle = start(&server, &dir, None);
    until("the others are turned away", || rejected(&server) == 7).await;
    soon("one is let in", gate.holds(1)).await;
    // Long enough for everything that is waited for below that hour.
    soon("minutes", tokio::time::sleep(Duration::from_secs(300))).await;
    gate.open();
    let result = soon("the download", handle.wait()).await;
    assert_complete(result, &dir, &server);
    assert_eq!(rejected(&server), 7, "nobody has come back");
}

/// The one connection that the server gave something breaks off.
#[tokio::test(start_paused = true)]
async fn no_connection_is_opened_before_the_time_and_one_is_after_it() {
    for (seconds, is_over) in [(100, false), (500, true)] {
        let server = server(429, "300").await;
        server.state.max_conns.store(1, Ordering::SeqCst);
        let gate = server.hold("/file.bin", HELD_AT);
        let dir = TempDir::new(&format!("before-{seconds}"));

        let handle = start(&server, &dir, None);
        let control = handle.control();
        until("the others are turned away", || rejected(&server) == 7).await;
        soon("one is let in", gate.holds(1)).await;
        soon("a while", tokio::time::sleep(Duration::from_secs(seconds))).await;
        let asked = requests(&server);
        server.cut_connections();
        gate.open();
        let result = soon("the end", handle.wait()).await;
        if is_over {
            assert_complete(result, &dir, &server);
            continue;
        }
        let wait = limited(result, 429).unwrap();
        // The client hears of it a little later than the server says it.
        let left = Duration::from_secs(300 - seconds);
        assert!(wait.abs_diff(left) < Duration::from_secs(60), "{wait:?}");
        assert_eq!(requests(&server), asked);
        assert_eq!(control.resume_state().unwrap().downloaded(), HELD_AT);
    }
}

#[tokio::test(start_paused = true)]
async fn a_short_wait_is_sat_out() {
    let server = server(429, "2").await;
    server.answer_only(1);
    let dir = TempDir::new("short");

    let handle = start(&server, &dir, None);
    until("all are turned away", || rejected(&server) == CONNECTIONS).await;
    server.answer_only(None);

    let result = soon("the download", handle.wait()).await;
    assert_complete(result, &dir, &server);
    assert_eq!(rejected(&server), CONNECTIONS);
}

/// All ask once, as often as the HTTP layer does. After that one asks for all
/// of them, twice.
#[tokio::test(start_paused = true)]
async fn without_a_time_the_requests_are_counted() {
    for (status, retry_after) in [(429, ""), (503, ""), (429, "1"), (429, "0")] {
        let server = server(status, retry_after).await;
        server.answer_only(1);
        let dir = TempDir::new(&format!("count-{status}-{retry_after}"));

        let handle = start(&server, &dir, None);
        let ended = soon("the end", handle.wait()).await;
        match status {
            429 => assert_eq!(limited(ended, 429), None),
            _ => assert!(
                matches!(&ended, Err(EngineError::Net(e)) if e.status() == Some(StatusCode::SERVICE_UNAVAILABLE)),
                "{ended:?}"
            ),
        }
        let most = ATTEMPTS * (CONNECTIONS + 2);
        assert!(rejected(&server) <= most, "{}", rejected(&server));
    }
}

/// Without ranges there is one connection, and it can't go on where it was.
#[tokio::test(start_paused = true)]
async fn a_server_without_ranges_is_left_alone_as_well() {
    for (retry_after, most) in [("3600", 1), ("", 3 * ATTEMPTS)] {
        let server = server(429, retry_after).await;
        server.state.ranges.store(false, Ordering::SeqCst);
        server.answer_only(1);
        let dir = TempDir::new(&format!("plain-{retry_after}"));

        let handle = start(&server, &dir, None);
        let wait = limited(soon("the end", handle.wait()).await, 429);
        assert_eq!(wait.is_some(), !retry_after.is_empty());
        assert_eq!(rejected(&server), most);
    }
}
