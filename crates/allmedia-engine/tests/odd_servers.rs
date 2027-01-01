//! Servers that answer oddly: the whole file to `If-Range`, another ETag with
//! every reply, a `403` for a connection too many, links that are dead.

#![allow(clippy::unwrap_used)]

mod odd;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_engine::{
    BoxFuture, DownloadHandle, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome,
    ResumeState, Segment, Source, SourceRequest, UrlSource,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use odd::{Asked, Etag, HANGS_UP, IfRange, Manners, Odd, TempDir};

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

/// Waits until `there` is true. The time limit only ends a test that hangs.
async fn until(what: &str, there: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !there() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Pauses a download that is waiting, and returns how long that took, too.
async fn pause(handle: DownloadHandle) -> (Result<Outcome, EngineError>, Duration) {
    let asked_at = Instant::now();
    handle.pause();
    let ended = handle.wait().await;
    (ended, asked_at.elapsed())
}

/// A pause must take no longer than a person notices. `paused` pauses a
/// download that waits, and tells how long it took. A machine whose disk is
/// busy can hold a pause up for seconds, so it is tried again until one is
/// quick. None would be if a pause sat out the wait, which is longer.
async fn assert_quick(paused: impl AsyncFn() -> Duration) {
    let mut slow = Vec::new();
    while slow.len() < 10 {
        let took = paused().await;
        if took < Duration::from_millis(200) {
            return;
        }
        slow.push(took);
    }
    panic!("no pause was quick: {slow:?}");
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
    let paused = async |reserved: bool| {
        if reserved && !part.exists() {
            allmedia_engine::reserve(&part).unwrap().keep();
        }
        let asked = server.log().len();
        let mut request = request(server.url("/file.bin"), &dir.path("out.bin"));
        request.options.retry_delay = Duration::from_secs(30);
        let handle = engine().start(request);
        // The probe, and one attempt that breaks off.
        until("an attempt", || server.log().len() == asked + 2).await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        let (ended, took) = pause(handle).await;
        assert_eq!(ended.unwrap(), Outcome::Paused(None));

        // Nothing is left of what can't be resumed, but a reservation is.
        let left = std::fs::metadata(&part).map(|m| m.len()).ok();
        assert_eq!(left, reserved.then_some(0));
        took
    };
    assert_quick(async || paused(false).await).await;
    assert_quick(async || paused(true).await).await;
}

#[tokio::test]
async fn a_pause_before_the_second_attempt_is_answered_leaves_nothing_behind() {
    let manners = Manners {
        ranges: false,
        cut_after: 100 * KIB,
        // The probe and the first attempt.
        answers: 2,
        ..Manners::default()
    };
    let dir = TempDir::new("single-unanswered");
    let part = dir.path("out.bin.part");
    let paused = async |reserved: bool| {
        let server = Odd::serve(300 * KIB, manners.clone()).await;
        if reserved && !part.exists() {
            allmedia_engine::reserve(&part).unwrap().keep();
        }
        let request = request(server.url("/file.bin"), &dir.path("out.bin"));
        let handle = engine().start(request);
        until("the second attempt", || server.log().len() == 3).await;
        assert!(part.exists(), "the first attempt wrote something");

        let (ended, took) = pause(handle).await;
        assert_eq!(ended.unwrap(), Outcome::Paused(None));

        let left = std::fs::metadata(&part).map(|m| m.len()).ok();
        assert_eq!(left, reserved.then_some(0));
        took
    };
    assert_quick(async || paused(false).await).await;
    assert_quick(async || paused(true).await).await;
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
    // Two write buffers for each of the eight connections, a quarter of the
    // file: enough to see progress, and the pause can't come too late.
    server.change(|m| m.held_at = 128 * KIB);
    let handle = engine().start(request(server.url("/file.bin"), dest));
    until("some progress", || {
        handle.progress().downloaded > 512 * KIB as u64
    })
    .await;
    handle.pause();
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("expected a pause that can be resumed");
    };
    server.change(|m| {
        m.held_at = usize::MAX;
        m.chunk_delay = Duration::ZERO;
    });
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
                    // Every range is longer, also those of eight connections
                    // (256 KiB). So after the change each connection has to
                    // ask again. Before it none does: the server holds them
                    // where it cuts them, which is a full write buffer.
                    cut_after: 64 * KIB,
                    held_at: 64 * KIB,
                    ..Manners::default()
                };
                let server = Odd::serve(2 * MIB, manners).await;
                let url = server.url("/file.bin");
                let publish = || {
                    server.change(|m| {
                        m.version = 100;
                        m.etag = Etag::Fixed("\"v2\"");
                        m.held_at = usize::MAX;
                    });
                };
                let dest = dir.path("out.bin");
                let engine = engine();
                let mut request = request(url.clone(), &dest);
                request.options.connections = connections;
                request.probe = Some(engine.probe(&UrlSource::new(url)).await.unwrap());
                if !under_way {
                    publish();
                }

                let handle = engine.start(request);
                if under_way {
                    // Written, too: that is what must not get mixed.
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
        ..Manners::default()
    };
    let downloads = (0..10).map(|n| {
        // With no delay a range is over before the others ask for theirs.
        let manners = Manners {
            chunk_delay: Duration::from_millis(n % 2),
            ..manners.clone()
        };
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
            server.log()[1].status
        })
    });
    let mut refused = 0;
    for download in downloads.collect::<Vec<_>>() {
        refused += usize::from(download.await.unwrap() == 403);
    }
    // Not each time: a busy machine can take longer than the 300 ms from one
    // probe to the next.
    assert!(refused > 0, "no second probe was refused");
}

#[tokio::test]
async fn a_refused_probe_is_repeated_three_times_and_no_more() {
    for (status, requests) in [(403, 4), (429, 4), (503, 4), (404, 1), (401, 1)] {
        let manners = Manners {
            dead_status: status,
            ..Manners::default()
        };
        let server = Odd::serve(KIB, manners).await;
        // As the apps have it, with the repeats of the HTTP layer. The waits
        // between four requests add up to 3.5 seconds.
        let engine = Engine::new(Net::new(&NetConfig::default()).unwrap());
        let started = Instant::now();
        let source = UrlSource::new(server.url("/gone.bin"));

        let error = engine.probe(&source).await.unwrap_err();

        let is_limit = matches!(error, EngineError::RateLimited { wait: None, .. });
        assert_eq!(is_limit, status == 429, "{error:?}");
        assert!(
            is_limit || matches!(error, EngineError::Net(_)),
            "{error:?}"
        );
        assert_eq!(server.log().len(), requests, "{status}");
        let took = started.elapsed().as_secs_f64();
        println!("{status}: {requests} requests, {took:.2} s");
        // Ten times that, and more. How long the waits are is counted in
        // requests, not here; this only says that there is no other wait.
        assert!(took < 60.0, "{status}: {took} s");
    }
}

#[tokio::test]
async fn a_pause_ends_the_wait_for_a_refused_probe_and_loses_nothing() {
    let dir = TempDir::new("probe-pause");
    let state = ResumeState {
        total: KIB as u64,
        etag: None,
        last_modified: None,
        etag_varies: false,
        segments: vec![Segment {
            downloaded: 100,
            ..Segment::new(0, KIB as u64 - 1)
        }],
        ..ResumeState::default()
    };
    assert_quick(async || {
        let server = Odd::serve(KIB, Manners::default()).await;
        let mut request = request(server.url("/gone.bin"), &dir.path("out.bin"));
        request.resume = Some(state.clone());
        let handle = engine().start(request);
        // In the second wait, which takes a whole second.
        until("a repeat", || server.log().len() == 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        let (ended, took) = pause(handle).await;
        assert_eq!(ended.unwrap(), Outcome::Paused(Some(state.clone())));
        took
    })
    .await;
}

#[tokio::test]
async fn a_cap_of_one_is_kept_to_without_ranges_too() {
    let manners = Manners {
        ranges: false,
        cap: 1,
        linger: Duration::from_millis(300),
        ..Manners::default()
    };
    let server = Odd::serve(MIB, manners).await;
    let dir = TempDir::new("cap-of-one-single");
    let dest = dir.path("out.bin");
    let mut request = request(server.url("/file.bin"), &dest);
    request.options.retry_delay = Duration::from_millis(500);

    let ended = engine().start(request).wait().await;

    assert_complete(ended, &dest, &server.content());
    let statuses: Vec<u16> = server.log().iter().map(|asked| asked.status).collect();
    assert_eq!(statuses, [200, 403, 200]);
}

/// A link that is always replaced by the same `fresh` one.
#[derive(Debug)]
struct Signed {
    first: Url,
    fresh: Url,
    /// How long it takes to find the fresh one.
    takes: Duration,
    refreshes: AtomicUsize,
}

impl Signed {
    fn new(server: &Odd) -> Arc<Self> {
        Self::found_in(server, Duration::ZERO)
    }

    fn found_in(server: &Odd, takes: Duration) -> Arc<Self> {
        Arc::new(Self {
            first: server.url("/file.bin"),
            fresh: server.url("/fresh.bin"),
            takes,
            refreshes: AtomicUsize::new(0),
        })
    }
}

impl Source for Signed {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async { Ok(SourceRequest::new(self.first.clone())) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            tokio::time::sleep(self.takes).await;
            Ok(SourceRequest::new(self.fresh.clone()))
        })
    }
}

/// The link answers the probe and then nobody. So do the fresh ones. With
/// eight connections and the default waits: 3.5 seconds on the first link,
/// and 0.5, 1 and 2 on the fresh ones.
#[tokio::test]
async fn a_dead_link_is_given_up_after_a_few_requests() {
    let dir = TempDir::new("dead");
    // A 403 may be a cap, so the first link is tried again. The other two are
    // not: the probe and one request per connection is all it gets.
    for (status, most, on_first) in [(403, 20, 20), (410, 20, 9), (401, 20, 9)] {
        let server = Odd::serve(16 * MIB, Manners::default()).await;
        let engine = engine();
        let source = Signed::new(&server);
        let mut request = DownloadRequest::new(source.clone(), dir.path("out.bin"));
        request.probe = Some(engine.probe(&*source).await.unwrap());
        assert_eq!(request.options.connections, 8);
        server.change(|m| {
            m.alive = "/nowhere";
            m.dead_status = status;
        });

        let started = Instant::now();
        let error = engine.start(request).wait().await.unwrap_err();
        let took = started.elapsed().as_secs_f64();

        assert!(matches!(error, EngineError::LinkExpired), "{error:?}");
        let requests = server.log().len();
        println!("{status}: {requests} requests with the probe, {took:.2} s");
        assert!(requests <= most, "{status}: {requests} requests");
        let first = |asked: &&Asked| asked.path == "/file.bin";
        let first = server.log().iter().filter(first).count();
        assert!(first <= on_first, "{status}: {first} on the first link");
        // The waits add up to 7 seconds at most.
        assert!(took < 60.0, "{status}: {took} s");
        assert_eq!(source.refreshes.load(Ordering::SeqCst), 3);
    }
}

/// A signed link expires in the middle of the file, and connections that
/// are open by then go on. The ones that ask for more are refused while
/// others still receive, which is how a server with a cap looks.
#[tokio::test]
async fn all_connections_come_back_with_a_fresh_link() {
    // A 410 is no cap, so the link is replaced at once, and the three slow
    // connections are still at work on the old one.
    for (status, at_least) in [(403, 6), (410, 5)] {
        let manners = Manners {
            dead_status: status,
            chunk_delay: Duration::from_millis(5),
            slow_delay: Duration::from_millis(40),
            // Three of the eight. Enough is left for all when it expires.
            slow_before: 5 * MIB,
            ..Manners::default()
        };
        let server = Odd::serve(16 * MIB, manners).await;
        let dir = TempDir::new(&format!("expires-{status}"));
        let dest = dir.path("out.bin");
        let source = Signed::new(&server);
        let mut request = DownloadRequest::new(source.clone(), &dest);
        assert_eq!(request.options.connections, 8);
        request.options.min_split = 128 * KIB as u64;
        request.options.retry_delay = Duration::from_millis(50);

        let handle = engine().start(request);
        until("a third of the file", || server.sent() > 5 * MIB).await;
        server.change(|m| m.alive = "/fresh.bin");
        until("a fresh link", || server.running("/fresh.bin") > 0).await;
        // The rest takes long enough to count them, also on a busy machine.
        server.change(|m| m.chunk_delay = Duration::from_millis(20));
        // All connections that receive, and those on the fresh link: without
        // the ones that the server still serves on the old one.
        let (mut all, mut fresh) = (Vec::new(), Vec::new());
        while handle.progress().downloaded < 16 * MIB as u64 {
            let old = server.running("/file.bin");
            let connections = usize::from(handle.progress().connections);
            all.push(connections);
            fresh.push(connections.saturating_sub(old));
            assert!(all.len() < 10_000, "stalled");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert_complete(handle.wait().await, &dest, &server.content());

        assert_eq!(source.refreshes.load(Ordering::SeqCst), 1);
        let log = server.log();
        let on_fresh: Vec<_> = log.iter().filter(|a| a.path == "/fresh.bin").collect();
        // Not for a moment, but in twenty readings.
        let most = |mut readings: Vec<usize>| {
            readings.sort_unstable_by(|a, b| b.cmp(a));
            readings.get(19).copied().unwrap_or_default()
        };
        let (all, fresh) = (most(all), most(fresh));
        println!("{status}: {all} at work, {fresh} of them on the fresh link");
        assert!(all >= 7, "{status}: only {all} at work");
        assert!(fresh >= at_least, "{status}: only {fresh} came back");
        // One goes first, and the others follow when it receives.
        assert!(on_fresh[1].at > on_fresh[0].at);
    }
}

/// A signed link expires on a server that allows one connection and counts a
/// closed one for a while longer. The last request to the old link is such a
/// one, so the server also refuses the first request to the fresh link. That
/// doesn't make it a dead one, however often the old link was tried.
#[tokio::test]
async fn a_fresh_link_is_not_given_up_for_a_connection_the_server_still_counts() {
    // 800 ms are longer than the wait the first fresh link gets.
    let downloads = [(0, 300), (20, 300), (150, 300), (20, 800)].map(|(takes, linger)| {
        tokio::spawn(async move {
            let manners = Manners {
                cap: 1,
                linger: Duration::from_millis(linger),
                chunk_delay: Duration::from_millis(5),
                ..Manners::default()
            };
            let server = Odd::serve(8 * MIB, manners).await;
            let dir = TempDir::new(&format!("cap-and-expiry-{takes}-{linger}"));
            let dest = dir.path("out.bin");
            let source = Signed::found_in(&server, Duration::from_millis(takes));
            // With the default waits.
            let request = DownloadRequest::new(source.clone(), &dest);

            let handle = engine().start(request);
            until("300 KB", || server.sent() > 300_000).await;
            server.change(|m| {
                m.alive = "/fresh.bin";
                m.chunk_delay = Duration::ZERO;
            });
            assert_complete(handle.wait().await, &dest, &server.content());

            let log = server.log();
            let fresh = log.iter().find(|asked| asked.path == "/fresh.bin");
            if linger == 800 {
                assert_eq!(fresh.unwrap().status, 403, "still counted");
            }
        })
    });
    for download in downloads {
        download.await.unwrap();
    }
}

#[tokio::test]
async fn a_pause_ends_the_wait_of_the_one_that_asks_again_and_of_the_others() {
    let dir = TempDir::new("doubt-pause");
    let engine = engine();
    assert_quick(async || {
        let server = Odd::serve(4 * MIB, Manners::default()).await;
        let url = server.url("/file.bin");
        let mut request = request(url.clone(), &dir.path("out.bin"));
        request.options.retry_delay = Duration::from_secs(30);
        request.probe = Some(engine.probe(&UrlSource::new(url)).await.unwrap());
        server.change(|m| m.alive = "/nowhere");

        let handle = engine.start(request);
        until("eight refusals", || server.log().len() == 1 + 8).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        let (ended, took) = pause(handle).await;
        let ended = ended.unwrap();
        assert!(matches!(ended, Outcome::Paused(Some(_))), "{ended:?}");
        assert_eq!(server.log().len(), 1 + 8, "nobody asked again");
        took
    })
    .await;
}

/// The requests for a part of the file that were answered with a reset.
fn turned_away(server: &Odd) -> usize {
    let log = server.log();
    log.iter().filter(|asked| asked.status == HANGS_UP).count()
}

#[tokio::test]
async fn connections_that_are_hung_up_on_leave_the_one_that_works_alone() {
    let manners = Manners {
        cap: 1,
        cap_status: HANGS_UP,
        held_at: 64 * KIB,
        ..Manners::default()
    };
    let server = Odd::serve(2 * MIB, manners).await;
    let dir = TempDir::new("hangs-up");
    let dest = dir.path("out.bin");
    let mut request = request(server.url("/file.bin"), &dest);
    // Far longer than the look below.
    request.options.retry_delay = Duration::from_secs(4);
    let handle = engine().start(request);
    // The first may be turned away as well, while the probe is counted.
    until("seven are turned away beside one", || {
        turned_away(&server) >= 7 && server.running("/file.bin") == 1
    })
    .await;
    let once = turned_away(&server);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(turned_away(&server), once, "they leave it alone");
    assert!(once <= 9, "{once} requests for nothing");

    // Their ranges are not kept for them: one does it all.
    server.change(|m| m.held_at = usize::MAX);
    assert_complete(handle.wait().await, &dest, &server.content());
}

#[tokio::test]
async fn connections_that_break_by_chance_all_come_back() {
    let manners = Manners {
        resets_every: 5,
        held_at: 64 * KIB,
        ..Manners::default()
    };
    let server = Odd::serve(8 * MIB, manners).await;
    let dir = TempDir::new("by-chance");
    let dest = dir.path("out.bin");
    let handle = engine().start(request(server.url("/file.bin"), &dest));
    until("eight connections", || server.running("/file.bin") == 8).await;
    assert!(turned_away(&server) > 0);

    server.change(|m| m.held_at = usize::MAX);
    assert_complete(handle.wait().await, &dest, &server.content());
}

#[tokio::test]
async fn connections_come_back_when_the_server_lets_them() {
    let manners = Manners {
        cap: 2,
        cap_status: HANGS_UP,
        held_at: 64 * KIB,
        ..Manners::default()
    };
    let server = Odd::serve(8 * MIB, manners).await;
    let dir = TempDir::new("cap-lifted");
    let dest = dir.path("out.bin");
    let handle = engine().start(request(server.url("/file.bin"), &dest));
    until("two connections and a few looks for more", || {
        server.running("/file.bin") == 2 && turned_away(&server) >= 8
    })
    .await;
    server.change(|m| m.cap = 0);
    until("eight connections", || server.running("/file.bin") == 8).await;

    server.change(|m| m.held_at = usize::MAX);
    assert_complete(handle.wait().await, &dest, &server.content());
}

/// What a server that hangs up on every connection but one costs, with the
/// options the apps use. No test: it prints times. Run it with
/// `--ignored --nocapture`.
#[tokio::test]
#[ignore = "a measurement"]
async fn measure_a_server_that_hangs_up() {
    let dir = TempDir::new("measure");
    for connections in [1, 8] {
        for round in 0..3 {
            let manners = Manners {
                cap: 1,
                cap_status: HANGS_UP,
                chunk_delay: Duration::from_millis(2),
                ..Manners::default()
            };
            let server = Odd::serve(8 * MIB, manners).await;
            let dest = dir.path("out.bin");
            let source = Arc::new(UrlSource::new(server.url("/file.bin")));
            let mut request = DownloadRequest::new(source, &dest);
            request.options.connections = connections;
            request.options.replace = true;
            let engine = Engine::new(Net::new(&NetConfig::default()).unwrap());
            let started = Instant::now();
            let ended = engine.start(request).wait().await;
            let took = started.elapsed();
            let log = server.log();
            let hung_up = log.iter().filter(|a| a.status == HANGS_UP).count();
            println!(
                "{connections} connections, round {round}: {took:.1?}, {} let in, {hung_up} turned away, {}",
                log.len() - hung_up,
                if ended.is_ok() { "saved" } else { "failed" },
            );
        }
    }
}

/// With the waits the apps use: the test takes as long as the server counts.
#[tokio::test]
async fn a_server_that_still_counts_the_connection_before_a_pause_is_asked_again() {
    let dir = TempDir::new("lingers");
    for connections in [1, 8] {
        let manners = Manners {
            cap: 1,
            held_at: 512 * KIB,
            ..Manners::default()
        };
        let server = Odd::serve(4 * MIB, manners).await;
        let dest = dir.path(&format!("out-{connections}.bin"));
        let mut request = request(server.url("/file.bin"), &dest);
        request.options.connections = connections;
        request.options.retry_delay = DownloadOptions::default().retry_delay;
        let handle = engine().start(request.clone());
        until("some progress", || handle.progress().downloaded > 0).await;
        // From here on: also the one that the pause closes.
        server.change(|m| m.linger = Duration::from_secs(2));
        let (paused, _) = pause(handle).await;
        let Outcome::Paused(Some(state)) = paused.unwrap() else {
            panic!("expected a pause that can be resumed");
        };

        // At once, while the old connection still counts. Then the probe is
        // over, and counts as well.
        let before = server.log().len();
        server.change(|m| m.held_at = usize::MAX);
        request.resume = Some(state);
        let ended = engine().start(request).wait().await;
        assert_complete(ended, &dest, &server.content());
        let log = server.log();
        assert_eq!(log[before].status, 403, "it was too early to ask");
    }
}

/// How long it takes to say that a link is dead: four requests in three and a
/// half seconds.
#[tokio::test]
async fn a_link_that_is_dead_on_a_resume_is_given_up_after_four_requests() {
    let server = Odd::serve(4 * MIB, Manners::default()).await;
    let dir = TempDir::new("dead-on-resume");
    let dest = dir.path("out.bin");
    server.change(|m| m.held_at = 64 * KIB);
    let mut request = request(server.url("/file.bin"), &dest);
    let handle = engine().start(request.clone());
    until("some progress", || handle.progress().downloaded > 0).await;
    let (paused, _) = pause(handle).await;
    let Outcome::Paused(Some(state)) = paused.unwrap() else {
        panic!("expected a pause that can be resumed");
    };

    server.change(|m| m.alive = "/another.bin");
    let before = server.log().len();
    request.resume = Some(state);
    let error = engine().start(request).wait().await.unwrap_err();
    assert!(
        matches!(&error, EngineError::Net(e) if e.status().is_some_and(|s| s == 403)),
        "{error:?}"
    );
    let asked = &server.log()[before..];
    assert_eq!(asked.len(), 4);
    let took = asked[3].at - asked[0].at;
    assert!(took >= Duration::from_millis(3500), "{took:?}");
    assert!(dir.path("out.bin.part").exists(), "it is kept");
}
