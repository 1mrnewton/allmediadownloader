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
use odd::{Manners, Odd, TempDir};

const KIB: usize = 1024;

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
