//! Servers that answer oddly: the whole file to `If-Range`, another ETag with
//! every reply, a `403` for a connection too many, links that are dead.

#![allow(clippy::unwrap_used)]

mod odd;

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_engine::{
    DownloadHandle, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome, UrlSource,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use odd::{Asked, IfRange, Manners, Odd, TempDir};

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

fn request(url: Url, dest: &Path) -> DownloadRequest {
    let mut request = DownloadRequest::new(Arc::new(UrlSource::new(url)), dest);
    request.options = DownloadOptions {
        connections: 8,
        min_split: 64 * KIB as u64,
        write_buffer: 64 * KIB,
        retry_delay: Duration::from_millis(10),
        ..DownloadOptions::default()
    };
    request
}

/// Waits until `there` is true.
async fn until(what: &str, there: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !there() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Pauses the download, which must take no longer than a person notices.
async fn pause(handle: DownloadHandle) -> Result<Outcome, EngineError> {
    let asked_at = Instant::now();
    handle.pause();
    let ended = handle.wait().await;
    let took = asked_at.elapsed();
    assert!(took < Duration::from_millis(200), "the pause took {took:?}");
    ended
}

#[tokio::test]
async fn a_pause_ends_the_wait_before_a_download_without_ranges_starts_again() {
    let manners = Manners {
        ranges: false,
        cut_after: 100 * KIB,
        ..Manners::default()
    };
    let server = Odd::serve(300 * KIB, manners).await;
    let dir = TempDir::new("single-wait");
    let part = dir.path("out.bin.part");
    for reserved in [false, true] {
        if reserved {
            allmedia_engine::reserve(&part).unwrap().keep();
        }
        let asked = server.log().len();
        let mut request = request(server.url("/file.bin"), &dir.path("out.bin"));
        request.options.retry_delay = Duration::from_secs(30);
        let handle = engine().start(request);
        // The probe, and one attempt that breaks off.
        until("an attempt", || server.log().len() == asked + 2).await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert_eq!(pause(handle).await.unwrap(), Outcome::Paused(None));

        // Nothing is left of what can't be resumed, but a reservation is.
        let left = std::fs::metadata(&part).map(|m| m.len()).ok();
        assert_eq!(left, reserved.then_some(0));
    }
}

#[track_caller]
fn assert_complete(ended: Result<Outcome, EngineError>, dest: &Path, expected: &[u8]) {
    let outcome = ended.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    // Not `assert_eq!`, which would print megabytes.
    assert!(std::fs::read(dest).unwrap() == expected, "other bytes");
}

/// The requests answered with a part of the file, without the probes.
fn parts(log: &[Asked]) -> Vec<&Asked> {
    log.iter()
        .filter(|asked| asked.status == 206 && asked.range.as_deref() != Some("bytes=0-0"))
        .collect()
}

/// Downloads the file with a pause in the middle and a new start, and checks
/// that the bytes from before the pause were not fetched again. Returns the
/// requests, and how many there were before the new start.
async fn paused_and_resumed(server: &Odd, dir: &TempDir) -> (Vec<Asked>, usize) {
    let dest = dir.path("out.bin");
    let handle = engine().start(request(server.url("/file.bin"), &dest));
    until("some progress", || {
        handle.progress().downloaded > 512 * 1024
    })
    .await;
    let Outcome::Paused(Some(state)) = pause(handle).await.unwrap() else {
        panic!("expected a pause that can be resumed");
    };
    let before = server.log().len();
    // As it is kept by the apps.
    let state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

    let mut again = request(server.url("/file.bin"), &dest);
    again.resume = Some(state);
    let handle = engine().start(again);
    until("the new start", || handle.progress().downloaded > 0).await;
    assert!(handle.progress().downloaded > 512 * 1024, "it went on");
    assert_complete(handle.wait().await, &dest, &server.content());
    (server.log(), before)
}

#[tokio::test]
async fn a_server_that_answers_if_range_with_the_whole_file_is_asked_without_it() {
    let manners = Manners {
        if_range: IfRange::WholeFile,
        chunk_delay: Duration::from_millis(5),
        ..Manners::default()
    };
    let server = Odd::serve(4 * MIB + 77, manners).await;
    let dir = TempDir::new("whole-file");

    let dest = dir.path("at-once.bin");
    let handle = engine().start(request(server.url("/file.bin"), &dest));
    assert_complete(handle.wait().await, &dest, &server.content());

    let log = server.log();
    assert!(log.iter().any(|asked| asked.if_range.is_some()));
    assert!(parts(&log).len() >= 8, "every connection got a part");
    assert!(parts(&log).iter().all(|asked| asked.if_range.is_none()));
    // Each connection learns it at most once.
    let whole = log.iter().filter(|asked| asked.status == 200).count();
    assert!((1..=8).contains(&whole), "{whole} answers for nothing");

    paused_and_resumed(&server, &dir).await;
}
