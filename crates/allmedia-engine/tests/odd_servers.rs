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
    DownloadHandle, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome, ResumeState,
    Segment, UrlSource,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use odd::{Asked, Etag, IfRange, Manners, Odd, TempDir};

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

/// With an HTTP layer that asks once, so each request is the engine's.
fn engine_without_retries() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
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

/// Pauses a download of `dest` in the middle and starts it anew, as after a
/// restart of the app. Returns whether it went on where it was: nothing that
/// was there already is asked for again.
async fn goes_on_after_a_pause(server: &Odd, dest: &Path) -> (bool, ResumeState) {
    let handle = engine().start(request(server.url("/file.bin"), dest));
    until("some progress", || {
        handle.progress().downloaded > 512 * 1024
    })
    .await;
    let Outcome::Paused(Some(state)) = pause(handle).await.unwrap() else {
        panic!("expected a pause that can be resumed");
    };
    let before = server.log().len();
    // As the apps keep it.
    let saved = serde_json::to_string(&state).unwrap();

    let mut again = request(server.url("/file.bin"), dest);
    again.resume = Some(serde_json::from_str(&saved).unwrap());
    let ended = engine().start(again).wait().await;
    assert_complete(ended, dest, &server.content());

    let log = server.log();
    let asked_again = parts(&log[before..]).iter().any(|asked| {
        let range = asked.range.as_deref().unwrap();
        let (start, _) = range[6..].split_once('-').unwrap();
        let start: u64 = start.parse().unwrap();
        let had = |s: &Segment| (s.start..s.cursor()).contains(&start);
        state.segments.iter().any(had)
    });
    (!asked_again, state)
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

    let dest = dir.path("paused.bin");
    assert!(goes_on_after_a_pause(&server, &dest).await.0);
}

const DATE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

#[tokio::test]
async fn another_etag_with_every_reply_is_done_without() {
    let dir = TempDir::new("etag-per-reply");
    for last_modified in [None, Some(DATE)] {
        for if_range in [IfRange::Honoured, IfRange::WholeFile, IfRange::Ignored] {
            for connections in [1, 8] {
                let what = format!("{last_modified:?}, {if_range:?}, {connections}");
                let manners = Manners {
                    etag: Etag::PerReply,
                    last_modified,
                    if_range,
                    ..Manners::default()
                };
                let server = Odd::serve(2 * MIB + 77, manners).await;
                let dest = dir.path("out.bin");
                let mut request = request(server.url("/file.bin"), &dest);
                request.options.connections = connections;
                request.options.replace = true;

                let handle = engine().start(request);
                assert_complete(handle.wait().await, &dest, &server.content());

                let parts = parts(&server.log()).len();
                assert!(parts >= connections, "{what}: {parts} parts");
            }
        }
    }
}

#[tokio::test]
async fn a_resume_without_a_usable_etag_goes_by_the_date_or_starts_over() {
    let dir = TempDir::new("etag-per-reply-resume");
    for last_modified in [None, Some(DATE)] {
        let manners = Manners {
            etag: Etag::PerReply,
            last_modified,
            chunk_delay: Duration::from_millis(5),
            ..Manners::default()
        };
        let len = 4 * MIB + 77;
        let server = Odd::serve(len, manners).await;
        let dest = dir.path(&format!("dated-{}.bin", last_modified.is_some()));

        let (went_on, state) = goes_on_after_a_pause(&server, &dest).await;

        assert!(state.etag_varies && state.etag.is_none(), "it is noted");
        assert_eq!(went_on, last_modified.is_some());
    }
}

/// The server has another file of the same length since the probe, or since
/// the download began. Nothing of it may get into the old one.
#[tokio::test]
async fn a_file_that_changed_is_refused_however_the_server_treats_if_range() {
    let dir = TempDir::new("changed");
    for if_range in [IfRange::Honoured, IfRange::WholeFile, IfRange::Ignored] {
        for under_way in [false, true] {
            for connections in [1, 8] {
                let what = format!("{if_range:?}, {under_way}, {connections}");
                let manners = Manners {
                    if_range,
                    chunk_delay: Duration::from_millis(5),
                    first_delay: Duration::from_millis(20),
                    ..Manners::default()
                };
                let server = Odd::serve(2 * MIB, manners).await;
                let url = server.url("/file.bin");
                let publish = || {
                    server.change(|m| {
                        m.version = 100;
                        m.etag = Etag::Fixed("\"v2\"");
                        // The connections have to ask again.
                        m.cut_after = 64 * KIB;
                    });
                };
                let dest = dir.path("out.bin");
                let engine = engine();
                let mut request = request(url.clone(), &dest);
                request.options.connections = connections;
                request.probe = Some(engine.probe(&UrlSource::new(url)).await.unwrap());
                if under_way {
                    server.change(|m| m.cut_after = 256 * KIB);
                } else {
                    publish();
                }

                let handle = engine.start(request);
                if under_way {
                    until("the first bytes", || handle.progress().downloaded > 0).await;
                    publish();
                }
                let control = handle.control();
                let error = handle.wait().await.unwrap_err();

                assert!(matches!(error, EngineError::FileChanged(_)), "{error:?}");
                assert!(!dest.exists(), "{what}");
                // What is there is of the old file only.
                let state = control.resume_state().unwrap();
                let part = std::fs::read(dir.path("out.bin.part")).unwrap();
                let old = odd::content(0, 2 * MIB);
                for segment in &state.segments {
                    let there = segment.start as usize..segment.cursor() as usize;
                    assert!(part[there.clone()] == old[there], "{what}: mixed");
                }
                assert_eq!(state.downloaded() > 0, under_way, "{what}");
                std::fs::remove_file(dir.path("out.bin.part")).unwrap();
            }
        }
    }
}

/// The server allows one connection, says `403` to more, and still counts
/// one for 300 ms after it was closed. So it refuses the first request after
/// each connection: the probe, if somebody has just looked at the link, the
/// first range after the probe, and the next range after that.
#[tokio::test]
async fn a_cap_of_one_that_also_counts_the_last_connection_is_kept_to() {
    let manners = Manners {
        cap: 1,
        linger: Duration::from_millis(300),
        chunk_delay: Duration::from_millis(1),
        ..Manners::default()
    };
    let downloads = (0..10).map(|n| {
        let manners = manners.clone();
        tokio::spawn(async move {
            let server = Odd::serve(MIB + 77, manners).await;
            let dir = TempDir::new(&format!("cap-of-one-{n}"));
            let dest = dir.path("out.bin");
            let engine = engine();
            let url = server.url("/file.bin");
            engine.probe(&UrlSource::new(url.clone())).await.unwrap();

            let mut request = request(url, &dest);
            request.options.retry_delay = DownloadOptions::default().retry_delay;
            let ended = engine.start(request).wait().await;

            assert_complete(ended, &dest, &server.content());
            assert_eq!(server.log()[1].status, 403, "the second probe was refused");
        })
    });
    for download in downloads.collect::<Vec<_>>() {
        download.await.unwrap();
    }
}

#[tokio::test]
async fn a_refused_probe_is_repeated_three_times_and_no_more() {
    for (status, requests) in [(403, 4), (429, 4), (503, 4), (404, 1), (401, 1)] {
        let manners = Manners {
            dead_status: status,
            ..Manners::default()
        };
        let server = Odd::serve(KIB, manners).await;
        let engine = engine_without_retries();
        let started = Instant::now();
        let source = UrlSource::new(server.url("/gone.bin"));

        let error = engine.probe(&source).await.unwrap_err();

        assert!(matches!(error, EngineError::Net(_)), "{error:?}");
        assert_eq!(server.log().len(), requests, "{status}");
        assert!(started.elapsed() < Duration::from_millis(4500), "{status}");
    }
}

#[tokio::test]
async fn a_pause_ends_the_wait_for_a_refused_probe_and_loses_nothing() {
    let server = Odd::serve(KIB, Manners::default()).await;
    let dir = TempDir::new("probe-pause");
    let mut request = request(server.url("/gone.bin"), &dir.path("out.bin"));
    let state = ResumeState {
        total: KIB as u64,
        etag: None,
        last_modified: None,
        etag_varies: false,
        segments: vec![Segment {
            downloaded: 100,
            ..Segment::new(0, KIB as u64 - 1)
        }],
    };
    request.resume = Some(state.clone());
    let handle = engine().start(request);
    // In the second wait, which takes a whole second.
    until("a repeat", || server.log().len() == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pause(handle).await.unwrap(), Outcome::Paused(Some(state)));
}
