//! End-to-end engine tests against the local test server from
//! `allmedia-testkit`.

#![allow(clippy::unwrap_used)]

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_engine::{
    BoxFuture, DownloadOptions, DownloadRequest, Engine, EngineError, Outcome, ProbeInfo,
    RateLimiter, ResumeState, Segment, Source, SourceRequest, UrlSource,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Gate, Page, Server, ServerConfig, serve, serve_pages};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// How often the HTTP layer sends a request that is turned away with a 429,
/// before the engine hears of it.
const ATTEMPTS: usize = 2;

fn engine() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: ATTEMPTS as u32,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

fn options() -> DownloadOptions {
    DownloadOptions {
        connections: 4,
        min_split: 256 * KIB as u64,
        write_buffer: 64 * KIB,
        retry_delay: Duration::from_millis(10),
        ..DownloadOptions::default()
    }
}

/// A fresh temp dir per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "allmedia-engine-{name}-{}-{}",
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

fn part_path(dest: &Path) -> PathBuf {
    let mut p = dest.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

/// Compares a downloaded file with what the server holds. On a mismatch it
/// names the first wrong offset instead of printing megabytes.
#[track_caller]
fn assert_file(path: &Path, expected: &[u8]) {
    let got = std::fs::read(path).unwrap();
    assert_eq!(got.len(), expected.len(), "file length");
    if let Some(i) = got.iter().zip(expected).position(|(a, b)| a != b) {
        panic!(
            "byte {i} is {} but the server has {} ({} bytes differ)",
            got[i],
            expected[i],
            got.iter().zip(expected).filter(|(a, b)| a != b).count()
        );
    }
}

/// How long anything may take. Only there to end a test that hangs.
const HANG: Duration = Duration::from_secs(120);

/// Waits for something that has to happen, however busy the machine is.
async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(HANG, future).await {
        Ok(value) => value,
        Err(_) => panic!("never happened: {what}"),
    }
}

async fn wait_for_bytes(handle: &allmedia_engine::DownloadHandle, bytes: u64) {
    soon("so many bytes on the disk", async {
        while handle.progress().downloaded < bytes {
            assert!(!handle.is_finished(), "over at {:?}", handle.progress());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// What each of the four connections gets before the server holds it: less
/// than its part of the smallest file used with it, so that the download
/// can't be over before the test has done what it does in the middle of it.
const HELD_AT: u64 = 256 * KIB as u64;

/// Holds the server's transfers at [`HELD_AT`].
fn hold(server: &Server) -> Gate {
    server.hold("/file.bin", HELD_AT)
}

/// The download was paused: its connections, which are still held, send
/// nothing more, and those of the next run are not held.
fn end_first_run(server: &Server, gate: &Gate) {
    server.cut_connections();
    gate.open();
}

/// Waits until all four connections are held.
async fn all_held(gate: &Gate) {
    soon("four connections held", gate.holds(4)).await;
}

#[tokio::test]
async fn multi_connection_download_is_byte_exact() {
    let server = serve(ServerConfig::new(5 * MIB + 321)).await;
    let gate = hold(&server);
    let dir = TempDir::new("multi");
    let dest = dir.path("out.bin");

    let handle = engine().start(request(server.url(), &dest));
    // All four are there at the same time.
    all_held(&gate).await;
    gate.open();
    let outcome = handle.wait().await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Completed {
            path: dest.clone(),
            bytes: server.body.len() as u64
        }
    );
    assert_file(&dest, &server.body);
    assert!(!part_path(&dest).exists(), "part file renamed away");
    // Probe + at least one request per connection.
    assert!(server.state.range_requests.load(Ordering::SeqCst) >= 5);
}

#[tokio::test]
async fn idle_connections_steal_work_from_slow_ones() {
    // 4 segments of 1 MiB; the connection on the first one gets nothing more
    // after 64 KiB. The others must finish and then split up what it has
    // left.
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = server.hold_first("/file.bin", 64 * KIB as u64);
    let dir = TempDir::new("steal");
    let dest = dir.path("out.bin");
    let mut req = request(server.url(), &dest);
    req.options.connections = 4;
    req.options.min_split = 128 * KIB as u64;

    let handle = engine().start(req);
    let segment = MIB as u64;
    soon("somebody helps the slow connection", async {
        let helps = |r: &String| (1..segment).contains(&range_start(r));
        while !server.state.range_log.lock().unwrap().iter().any(helps) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    gate.open();
    handle.wait().await.unwrap();

    assert_file(&dest, &server.body);
    // The plan was one range per connection, a quarter of the file each.
    let log = server.state.range_log.lock().unwrap().clone();
    let starts: Vec<u64> = log.iter().skip(1).map(|r| range_start(r)).collect();
    for planned in [0, segment, 2 * segment, 3 * segment] {
        assert!(
            starts.contains(&planned),
            "no range from {planned}: {log:?}"
        );
    }
}

/// `bytes=100-199` gives 100.
fn range_start(range: &str) -> u64 {
    let rest = range.strip_prefix("bytes=").unwrap();
    rest.split('-').next().unwrap().parse().unwrap()
}

#[tokio::test]
async fn server_without_ranges_uses_one_connection() {
    let server = serve(ServerConfig {
        ranges: false,
        ..ServerConfig::new(MIB + 7)
    })
    .await;
    let dir = TempDir::new("noranges");
    let dest = dir.path("out.bin");

    let engine = engine();
    let info = engine.probe(&UrlSource::new(server.url())).await.unwrap();
    assert!(!info.ranges);
    assert_eq!(info.total, Some(MIB as u64 + 7));

    engine
        .start(request(server.url(), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &server.body);
    assert_eq!(server.state.max_active.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pause_then_resume_continues_where_it_stopped() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("resume");
    let dest = dir.path("out.bin");
    let engine = engine();

    let handle = engine.start(request(server.url(), &dest));
    wait_for_bytes(&handle, MIB as u64).await;
    handle.pause();
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("expected a resumable pause");
    };
    assert!(part_path(&dest).exists());
    assert!(!dest.exists());
    let done = state.downloaded();
    assert!(done >= MIB as u64 && done < 4 * MIB as u64, "{done}");

    // The state survives a trip through JSON (how an app would store it).
    let state: ResumeState = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

    end_first_run(&server, &gate);
    let first_run = server.state.range_log.lock().unwrap().len();
    let saved = state.segments.clone();
    let mut req = request(server.url(), &dest);
    req.resume = Some(state);
    engine.start(req).wait().await.unwrap();

    assert_file(&dest, &server.body);
    assert_continued(&server.state.range_log.lock().unwrap()[first_run..], &saved);
}

/// A resume continued from `saved` instead of starting over: no range it
/// asked for (`ranges`, the server's log for that run) starts inside bytes
/// that were already on disk. (Bytes the server pushed into socket buffers
/// for a connection later cut short by a steal are normal in-flight waste,
/// so this checks requests, not byte counts.)
#[track_caller]
fn assert_continued(ranges: &[String], saved: &[Segment]) {
    let starts: Vec<u64> = ranges
        .iter()
        .filter(|r| *r != "bytes=0-0")
        .map(|r| range_start(r))
        .collect();
    assert!(!starts.is_empty());
    for start in starts {
        for seg in saved {
            assert!(
                !(start >= seg.start && start < seg.cursor()),
                "resume re-requested downloaded bytes at {start} (segment {seg:?})"
            );
        }
    }
}

/// Runs a download until `bytes` are on disk, pauses it and returns the
/// state to resume from. The server must hold it ([`hold`]) with that many
/// bytes sent and the file not complete.
async fn pause_after(engine: &Engine, server: &Server, dest: &Path, bytes: u64) -> ResumeState {
    let handle = engine.start(request(server.url(), dest));
    wait_for_bytes(&handle, bytes).await;
    handle.pause();
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("expected a resumable pause");
    };
    assert!(state.downloaded() >= bytes);
    state
}

#[tokio::test]
async fn resume_without_its_part_file_starts_over() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("resume-deleted");
    let dest = dir.path("out.bin");
    let engine = engine();
    let state = pause_after(&engine, &server, &dest, 512 * KIB as u64).await;

    // Someone cleaned up the folder while the download was paused.
    std::fs::remove_file(part_path(&dest)).unwrap();
    end_first_run(&server, &gate);
    let served_before = server.state.bytes_served.load(Ordering::SeqCst);
    let mut req = request(server.url(), &dest);
    req.resume = Some(state);
    let outcome = engine.start(req).wait().await.unwrap();

    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    let served = server.state.bytes_served.load(Ordering::SeqCst) - served_before;
    assert!(
        served >= 4 * MIB as u64,
        "should download everything again, got {served}"
    );
}

#[tokio::test]
async fn resume_with_a_truncated_part_file_starts_over() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("resume-truncated");
    let dest = dir.path("out.bin");
    let engine = engine();
    let state = pause_after(&engine, &server, &dest, 512 * KIB as u64).await;

    // The part file lost its second half (a copy that was cut short, a
    // sync tool, a full disk): the saved state no longer describes it.
    let part = std::fs::OpenOptions::new()
        .write(true)
        .open(part_path(&dest))
        .unwrap();
    part.set_len(2 * MIB as u64).unwrap();
    drop(part);
    end_first_run(&server, &gate);
    let mut req = request(server.url(), &dest);
    req.resume = Some(state);
    let outcome = engine.start(req).wait().await.unwrap();

    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
}

/// Two downloads of the same length whose partial files have each other's
/// names: two disks that were swapped, or somebody who tidied up.
#[tokio::test]
async fn partial_files_that_changed_places_never_make_a_mixed_file() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let other = server.add_file("/other.bin", 4 * MIB, "\"other\"");
    let gates = [hold(&server), server.hold("/other.bin", HELD_AT)];
    let dir = TempDir::new("swapped");
    let (a, b) = (dir.path("a.bin"), dir.path("b.bin"));
    let engine = engine();
    let files = [
        (server.url(), &a, &*server.body),
        (server.url_for("/other.bin"), &b, &*other),
    ];
    let mut states = Vec::new();
    for (url, dest, _) in &files {
        let handle = engine.start(request(url.clone(), dest));
        wait_for_bytes(&handle, 512 * KIB as u64).await;
        handle.pause();
        let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
            panic!("expected a resumable pause");
        };
        assert!(state.is_in(&part_path(dest)).unwrap());
        states.push(state);
    }
    let between = dir.path("between");
    std::fs::rename(part_path(&a), &between).unwrap();
    std::fs::rename(part_path(&b), part_path(&a)).unwrap();
    std::fs::rename(&between, part_path(&b)).unwrap();
    let foreign = [&a, &b].map(|dest| std::fs::read(part_path(dest)).unwrap());

    // The first resume is paused as well: the next one finds the new partial
    // file, and not the foreign one, and goes on with it.
    for ((url, dest, _), state) in files.iter().zip(&mut states) {
        assert!(!state.is_in(&part_path(dest)).unwrap());
        let mut again = request(url.clone(), dest);
        again.resume = Some(state.clone());
        let handle = engine.start(again);
        wait_for_bytes(&handle, 512 * KIB as u64).await;
        handle.pause();
        let Outcome::Paused(Some(paused)) = handle.wait().await.unwrap() else {
            panic!("expected a resumable pause");
        };
        let name = dest.file_stem().unwrap().to_str().unwrap();
        assert_eq!(paused.partial, Some(format!("{name}.bin (1).part")));
        *state = serde_json::from_str(&serde_json::to_string(&paused).unwrap()).unwrap();
    }
    server.cut_connections();
    gates.iter().for_each(Gate::open);
    for (((url, dest, content), state), foreign) in files.iter().zip(states).zip(&foreign) {
        let first_run = server.state.range_log.lock().unwrap().len();
        let mut again = request(url.clone(), dest);
        again.resume = Some(state.clone());
        engine.start(again).wait().await.unwrap();

        assert_file(dest, content);
        let ranges = server.state.range_log.lock().unwrap()[first_run..].to_vec();
        assert_continued(&ranges, &state.segments);
        assert_file(&part_path(dest), foreign);
    }
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 4);
}

#[tokio::test]
async fn a_partial_file_put_back_from_a_copy_is_gone_on_with() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("copied-back");
    let dest = dir.path("out.bin");
    let engine = engine();
    let state = pause_after(&engine, &server, &dest, 512 * KIB as u64).await;

    let copy = dir.path("backup");
    std::fs::copy(part_path(&dest), &copy).unwrap();
    std::fs::remove_file(part_path(&dest)).unwrap();
    std::fs::copy(&copy, part_path(&dest)).unwrap();
    std::fs::remove_file(&copy).unwrap();
    end_first_run(&server, &gate);
    let first_run = server.state.range_log.lock().unwrap().len();
    let mut req = request(server.url(), &dest);
    req.resume = Some(state.clone());
    engine.start(req).wait().await.unwrap();

    assert_file(&dest, &server.body);
    let ranges = server.state.range_log.lock().unwrap()[first_run..].to_vec();
    assert_continued(&ranges, &state.segments);
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn a_partial_file_that_was_edited_is_left_alone() {
    // Also where the server has no ranges any more, so that there would be
    // nothing to go on with anyway.
    for ranges in [true, false] {
        let server = serve(ServerConfig::new(4 * MIB)).await;
        let gate = hold(&server);
        let dir = TempDir::new("edited");
        let dest = dir.path("out.bin");
        let engine = engine();
        let state = pause_after(&engine, &server, &dest, 512 * KIB as u64).await;

        // The end of what the first connection has written.
        let segment = state.segments[0];
        let mut edited = std::fs::read(part_path(&dest)).unwrap();
        edited[segment.cursor() as usize - 100..][..50].fill(b'x');
        std::fs::write(part_path(&dest), &edited).unwrap();
        end_first_run(&server, &gate);
        server.state.ranges.store(ranges, Ordering::SeqCst);
        let mut req = request(server.url(), &dest);
        req.resume = Some(state);
        engine.start(req).wait().await.unwrap();

        assert_file(&dest, &server.body);
        assert_file(&part_path(&dest), &edited);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}

/// As the version before the marks wrote it.
#[tokio::test]
async fn a_state_from_an_older_version_is_gone_on_with() {
    let server = serve(ServerConfig::new(MIB)).await;
    let dir = TempDir::new("older");
    let dest = dir.path("out.bin");
    let mut part = server.body.to_vec();
    part[300_000..].fill(0);
    std::fs::write(part_path(&dest), &part).unwrap();
    let state = format!(
        r#"{{"total":{MIB},"etag":"\"v1\"","last_modified":null,
            "segments":[{{"start":0,"end":{},"downloaded":300000}}]}}"#,
        MIB - 1
    );
    let mut req = request(server.url(), &dest);
    req.resume = Some(serde_json::from_str(&state).unwrap());
    let saved = req.resume.clone().unwrap().segments;
    engine().start(req).wait().await.unwrap();

    assert_file(&dest, &server.body);
    assert_continued(&server.state.range_log.lock().unwrap(), &saved);
}

#[tokio::test]
async fn resume_continues_when_the_server_no_longer_sends_an_etag() {
    let server = serve(ServerConfig::new(4 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("resume-no-etag");
    let dest = dir.path("out.bin");
    let engine = engine();
    let state = pause_after(&engine, &server, &dest, 512 * KIB as u64).await;
    assert_eq!(state.etag.as_deref(), Some("\"v1\""));

    // The same file, now from a server that has no ETag for it (a fresh
    // link often leads to another host of the same CDN). The tag from
    // before the pause means nothing to it: sent as `If-Range`, it would
    // get the whole file back instead of the ranges.
    server.state.etag.lock().unwrap().clear();
    end_first_run(&server, &gate);
    let first_run = server.state.request_log.lock().unwrap().len();
    let ranges_before = server.state.range_log.lock().unwrap().len();
    let mut req = request(server.url(), &dest);
    req.resume = Some(state.clone());
    let handle = engine.start(req);
    let control = handle.control();
    let outcome = handle.wait().await.unwrap();

    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    for r in &server.state.request_log.lock().unwrap()[first_run..] {
        assert_eq!(r.header("if-range"), None, "{r:?}");
    }
    assert_continued(
        &server.state.range_log.lock().unwrap()[ranges_before..],
        &state.segments,
    );
    // The tag is not forgotten: it is saved again with the next pause, for
    // a server that sends one to be compared with.
    let saved_again = control.resume_state().unwrap();
    assert_eq!(saved_again.etag.as_deref(), Some("\"v1\""));
}

#[tokio::test]
async fn pause_interrupts_connections_waiting_for_headers() {
    // The server answers in an hour, and the client has the patience for
    // that. So if the pause gets through, it didn't wait for either.
    let hour = Duration::from_secs(60 * 60);
    let server = serve(ServerConfig::new(2 * MIB)).await;
    let state = &server.state;
    state
        .header_delay_ms
        .store(hour.as_millis() as u64, Ordering::SeqCst);
    let engine = Engine::new(
        Net::new(&NetConfig {
            read_timeout: 2 * hour,
            ..NetConfig::default()
        })
        .unwrap(),
    );
    let dir = TempDir::new("pause-headers");
    let dest = dir.path("out.bin");

    let handle = engine.start(request(server.url(), &dest));
    // The probe is done and a range request is waiting for its headers.
    soon("a range request", async {
        while state.range_requests.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    handle.pause();
    let outcome = soon("the pause", handle.wait()).await.unwrap();

    let Outcome::Paused(Some(state)) = outcome else {
        panic!("expected a resumable pause, got {outcome:?}");
    };
    assert_eq!(state.downloaded(), 0);
}

#[tokio::test]
async fn connection_cap_reduces_connections_instead_of_failing() {
    // The server allows only 2 parallel transfers and answers the rest with
    // 429. We ask for 8; the download must finish with the 2 that got in.
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = server.hold("/file.bin", 64 * KIB as u64);
    server.state.max_conns.store(2, Ordering::SeqCst);
    let dir = TempDir::new("cap");
    let dest = dir.path("out.bin");
    let mut req = request(server.url(), &dest);
    req.options.connections = 8;
    // Refused connections step aside at once. If they came back after a
    // wait instead, this would never end.
    req.options.retry_delay = Duration::from_secs(60 * 60);

    let rejected = || server.state.rejected.load(Ordering::SeqCst);
    let handle = engine().start(req);
    // The HTTP layer repeats a refused request by itself. Were the gate open
    // by then, there could be a place for it, and the engine would never see
    // a refusal.
    soon("two let in, the others refused for good", async {
        gate.holds(2).await;
        while rejected() < 6 * ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    gate.open();
    soon("the download", handle.wait()).await.unwrap();

    assert_file(&dest, &server.body);
    assert!(server.state.max_active.load(Ordering::SeqCst) <= 2);
    println!("{} requests refused", rejected());
}

#[tokio::test]
async fn resume_restarts_when_the_file_changed() {
    let server = serve(ServerConfig::new(2 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("changed");
    let dest = dir.path("out.bin");
    let engine = engine();

    let handle = engine.start(request(server.url(), &dest));
    wait_for_bytes(&handle, 256 * KIB as u64).await;
    handle.pause();
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("expected a resumable pause");
    };

    *server.state.etag.lock().unwrap() = "\"v2\"".into();
    end_first_run(&server, &gate);
    let served_before = server.state.bytes_served.load(Ordering::SeqCst);
    let mut req = request(server.url(), &dest);
    req.resume = Some(state);
    engine.start(req).wait().await.unwrap();

    assert_file(&dest, &server.body);
    let served = server.state.bytes_served.load(Ordering::SeqCst) - served_before;
    assert!(
        served >= 2 * MIB as u64,
        "should re-download everything, got {served}"
    );
}

#[tokio::test]
async fn dropped_connections_are_retried() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    // Cut the next 4 range responses after 100 KiB (the probe's 1 byte included).
    server.state.drops_left.store(4, Ordering::SeqCst);
    server.state.drop_after.store(100 * KIB, Ordering::SeqCst);
    let dir = TempDir::new("drops");
    let dest = dir.path("out.bin");

    engine()
        .start(request(server.url(), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &server.body);
}

/// One connection to a server that cuts every range response after
/// `cut_after` bytes.
fn flaky(server: &Server, cut_after: usize, dest: &Path) -> DownloadRequest {
    server.state.drops_left.store(usize::MAX, Ordering::SeqCst);
    server.state.drop_after.store(cut_after, Ordering::SeqCst);
    let mut req = request(server.url(), dest);
    req.options.connections = 1;
    req
}

#[tokio::test]
async fn a_link_that_keeps_breaking_but_delivers_completes() {
    // 3 MiB in replies of 256 KiB: twelve cuts, far more than max_retries,
    // but every one of them after progress.
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let dir = TempDir::new("flaky");
    let dest = dir.path("out.bin");
    let mut req = flaky(&server, 256 * KIB, &dest);
    req.options.max_retries = 3;

    let outcome = engine().start(req).wait().await.unwrap();

    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    let replies = server.state.range_log.lock().unwrap().len() - 1;
    assert!(replies >= 12, "expected a dozen cut replies, got {replies}");
}

#[tokio::test]
async fn a_server_that_never_sends_data_fails_after_max_retries() {
    // Headers, then the connection closes: no attempt makes progress.
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let dir = TempDir::new("no-data");
    let dest = dir.path("out.bin");
    let mut req = flaky(&server, 0, &dest);
    req.options.max_retries = 3;

    let err = engine().start(req).wait().await.unwrap_err();

    assert!(matches!(err, EngineError::Net(_)), "got {err:?}");
    assert!(!dest.exists());
    let log = server.state.range_log.lock().unwrap().clone();
    // The probe, the first try and max_retries retries, all for byte 0.
    assert_eq!(log.len(), 1 + 1 + 3, "{log:?}");
    assert!(
        log[1..].iter().all(|r| r.starts_with("bytes=0-")),
        "{log:?}"
    );
}

#[tokio::test]
async fn a_link_that_stops_delivering_fails_after_max_retries_more() {
    // Progress resets the count, but it doesn't switch it off: once the
    // server stops sending data, max_retries failures in a row end it.
    let server = serve(ServerConfig::new(8 * MIB)).await;
    let dir = TempDir::new("stalls");
    let dest = dir.path("out.bin");
    let mut req = flaky(&server, 256 * KIB, &dest);
    req.options.max_retries = 3;

    // The probe and four replies are cut. The one after that gets a little
    // further than they do and is held there.
    server.state.drops_left.store(1 + 4, Ordering::SeqCst);
    let gate = server.hold("/file.bin", 320 * KIB as u64);

    let handle = engine().start(req);
    let control = handle.control();
    soon("the fifth reply", gate.holds(1)).await;
    // From here on: headers, and then nothing.
    server.state.drops_left.store(usize::MAX, Ordering::SeqCst);
    server.state.drop_after.store(0, Ordering::SeqCst);
    server.cut_connections();
    gate.open();
    let err = handle.wait().await.unwrap_err();

    assert!(matches!(err, EngineError::Net(_)), "got {err:?}");
    assert!(!dest.exists());
    // What arrived is still there to resume from.
    let state = control.resume_state().unwrap();
    assert!(state.downloaded() >= 1024 * KIB as u64, "{state:?}");
    // The cut that ended the last reply with data was failure one of the
    // row; max_retries tries without data followed, all for the same byte.
    let log = server.state.range_log.lock().unwrap().clone();
    let stuck_at = format!("bytes={}-", state.downloaded());
    let stuck = log.iter().filter(|r| r.starts_with(&stuck_at)).count();
    assert_eq!(stuck, 3, "tries at {stuck_at}: {log:?}");
}

#[tokio::test]
async fn bytes_received_before_a_cut_are_kept() {
    // Replies shorter than the write buffer: nothing is written unless the
    // buffer is flushed when the connection breaks.
    let server = serve(ServerConfig::new(MIB)).await;
    let dir = TempDir::new("short-replies");
    let dest = dir.path("out.bin");
    let mut req = flaky(&server, 100 * KIB, &dest);
    req.options.write_buffer = 4 * MIB;
    req.options.max_retries = 2;

    engine().start(req).wait().await.unwrap();
    assert_file(&dest, &server.body);
}

/// A source whose link can expire: refresh hands out the server's new path.
#[derive(Debug)]
struct RotatingSource {
    base: String,
    next_path: Mutex<String>,
    refreshes: AtomicUsize,
}

impl Source for RotatingSource {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let url = Url::parse(&format!("{}/file.bin", self.base)).unwrap();
        Box::pin(async move { Ok(SourceRequest::new(url)) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        let path = self.next_path.lock().unwrap().clone();
        let url = Url::parse(&format!("{}{path}", self.base)).unwrap();
        Box::pin(async move { Ok(SourceRequest::new(url)) })
    }
}

#[tokio::test]
async fn expired_link_is_refreshed_mid_download() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("refresh");
    let dest = dir.path("out.bin");
    let source = Arc::new(RotatingSource {
        base: server.base.clone(),
        next_path: Mutex::new("/file.bin?sig=fresh".into()),
        refreshes: AtomicUsize::new(0),
    });
    let mut req = DownloadRequest::new(source.clone(), &dest);
    req.options = options();

    let handle = engine().start(req);
    all_held(&gate).await;
    // The old link dies: open connections are cut, new ones get 403.
    *server.state.valid_path.lock().unwrap() = "/file.bin?sig=fresh".into();
    gate.open();

    handle.wait().await.unwrap();
    assert_file(&dest, &server.body);
    assert_eq!(
        source.refreshes.load(Ordering::SeqCst),
        1,
        "refreshed exactly once"
    );
}

#[tokio::test]
async fn refresh_to_a_server_without_an_etag_continues() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("refresh-no-etag");
    let dest = dir.path("out.bin");
    let source = Arc::new(RotatingSource {
        base: server.base.clone(),
        next_path: Mutex::new("/file.bin?sig=fresh".into()),
        refreshes: AtomicUsize::new(0),
    });
    let mut req = DownloadRequest::new(source.clone(), &dest);
    req.options = options();

    let handle = engine().start(req);
    all_held(&gate).await;
    // The old link dies, and the fresh one is answered by a server that has
    // no ETag for the file. It can't confirm the tag from the probe, so it
    // answers `If-Range` with the whole file: that is not a changed file.
    server.state.etag.lock().unwrap().clear();
    *server.state.valid_path.lock().unwrap() = "/file.bin?sig=fresh".into();
    gate.open();

    let outcome = handle.wait().await.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert_file(&dest, &server.body);
    assert_eq!(source.refreshes.load(Ordering::SeqCst), 1);
}

/// Starts a download whose link will expire, with a refresh that hands out
/// `/other.bin`: a bigger file with another ETag and other bytes. Whether
/// the server honours `If-Range` or not, the engine must notice.
async fn refresh_to_another_file(name: &str, ignore_if_range: bool) {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = hold(&server);
    server.add_file("/other.bin", 4 * MIB, "\"other\"");
    server
        .state
        .ignore_if_range
        .store(ignore_if_range, Ordering::SeqCst);
    let dir = TempDir::new(name);
    let dest = dir.path("out.bin");
    let source = Arc::new(RotatingSource {
        base: server.base.clone(),
        next_path: Mutex::new("/other.bin".into()),
        refreshes: AtomicUsize::new(0),
    });
    let mut req = DownloadRequest::new(source.clone(), &dest);
    req.options = options();

    let handle = engine().start(req);
    all_held(&gate).await;
    *server.state.valid_path.lock().unwrap() = "/gone".into();
    gate.open();

    let result = handle.wait().await;
    let err = result.expect_err("a different file must not complete");
    assert!(matches!(err, EngineError::FileChanged(_)), "got {err:?}");
    assert!(
        err.to_string().contains("file changed on the server"),
        "{err}"
    );
    assert_eq!(source.refreshes.load(Ordering::SeqCst), 1);
    assert!(!dest.exists(), "nothing may appear at the destination");
}

#[tokio::test]
async fn refresh_to_a_different_file_fails() {
    // The server answers the stale If-Range with 200 and the whole new file.
    refresh_to_another_file("refresh-other", false).await;
}

#[tokio::test]
async fn refresh_to_a_different_file_fails_without_if_range_support() {
    // The server answers 206 from the new file: only its size and ETag tell.
    refresh_to_another_file("refresh-other-206", true).await;
}

/// The file is replaced on the server while it downloads: same link, same
/// length, another ETag and other bytes.
async fn replaced_mid_download(name: &str, ignore_if_range: bool) {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = hold(&server);
    server
        .state
        .ignore_if_range
        .store(ignore_if_range, Ordering::SeqCst);
    let dir = TempDir::new(name);
    let dest = dir.path("out.bin");

    let handle = engine().start(request(server.url(), &dest));
    all_held(&gate).await;
    server.replace_file(3 * MIB, "\"v2\"");
    gate.open();

    let err = handle
        .wait()
        .await
        .expect_err("a file mixed from two versions must not complete");
    assert!(matches!(err, EngineError::FileChanged(_)), "got {err:?}");
    assert!(!dest.exists(), "nothing may appear at the destination");
}

#[tokio::test]
async fn file_replaced_mid_download_fails() {
    replaced_mid_download("replaced", false).await;
}

#[tokio::test]
async fn file_replaced_mid_download_fails_without_if_range_support() {
    replaced_mid_download("replaced-206", true).await;
}

#[tokio::test]
async fn file_with_a_new_date_mid_download_fails() {
    // No ETag at all: Last-Modified is the only validator.
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let gate = hold(&server);
    server.state.etag.lock().unwrap().clear();
    *server.state.last_modified.lock().unwrap() = "Wed, 21 Oct 2015 07:28:00 GMT".into();
    let dir = TempDir::new("redated");
    let dest = dir.path("out.bin");

    let handle = engine().start(request(server.url(), &dest));
    all_held(&gate).await;
    *server.state.last_modified.lock().unwrap() = "Thu, 22 Oct 2015 09:00:00 GMT".into();
    server.cut_connections();
    gate.open();

    let err = handle.wait().await.expect_err("the file changed");
    assert!(matches!(err, EngineError::FileChanged(_)), "got {err:?}");
    assert!(!dest.exists());
}

#[tokio::test]
async fn range_requests_name_the_version_they_continue() {
    let server = serve(ServerConfig::new(2 * MIB)).await;
    let dir = TempDir::new("if-range");
    let dest = dir.path("out.bin");
    engine()
        .start(request(server.url(), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &server.body);

    let log = server.state.request_log.lock().unwrap().clone();
    let (probes, ranges): (Vec<_>, Vec<_>) = log
        .iter()
        .partition(|r| r.header("range") == Some("bytes=0-0"));
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].header("if-range"), None, "nothing is known yet");
    assert!(ranges.len() >= 4);
    for r in ranges {
        assert_eq!(r.header("if-range"), Some("\"v1\""), "{r:?}");
    }
}

#[tokio::test]
async fn weak_etag_is_not_sent_as_if_range() {
    // If-Range needs a strong validator; a weak ETag must not be sent, but
    // it still identifies the file when the server repeats it.
    let server = serve(ServerConfig::new(2 * MIB)).await;
    *server.state.etag.lock().unwrap() = "W/\"v1\"".into();
    let dir = TempDir::new("weak-etag");
    let dest = dir.path("out.bin");
    engine()
        .start(request(server.url(), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &server.body);
    let log = server.state.request_log.lock().unwrap();
    assert!(log.iter().all(|r| r.header("if-range").is_none()));
}

#[tokio::test]
async fn expired_link_without_refresh_fails_cleanly() {
    let server = serve(ServerConfig::new(2 * MIB)).await;
    let gate = hold(&server);
    let dir = TempDir::new("expired");
    let dest = dir.path("out.bin");

    let handle = engine().start(request(server.url(), &dest));
    all_held(&gate).await;
    *server.state.valid_path.lock().unwrap() = "/elsewhere".into();
    gate.open();

    let err = handle.wait().await.unwrap_err();
    assert!(matches!(err, EngineError::LinkExpired), "got {err:?}");
    assert!(!dest.exists());
}

/// A link that needs credentials, as a logged-in site would hand out.
fn request_with_credentials(url: Url, dest: &Path) -> DownloadRequest {
    let source = SourceRequest::new(url)
        .header("Cookie", "session=secret")
        .header("Authorization", "Bearer secret")
        .header("Proxy-Authorization", "Basic c2VjcmV0")
        .header("X-Client", "amd-test");
    let mut r = DownloadRequest::new(Arc::new(UrlSource(source)), dest);
    r.options = options();
    r
}

const CREDENTIALS: [&str; 3] = ["cookie", "authorization", "proxy-authorization"];

#[tokio::test]
async fn credentials_are_not_sent_on_to_another_host() {
    // The link is on `site`; it redirects to `cdn`, a different host (same
    // address, another port). The site's cookie is not the CDN's business.
    let site = serve(ServerConfig::new(16)).await;
    let cdn = serve(ServerConfig::new(3 * MIB)).await;
    let link = site.redirect("/download?id=7", cdn.url().as_str());
    let dir = TempDir::new("cross-host");
    let dest = dir.path("out.bin");

    engine()
        .start(request_with_credentials(link, &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &cdn.body);

    // The site got what it was given.
    let asked = site.state.requests_to("/download?id=7");
    assert_eq!(asked.len(), 1, "only the probe goes through the redirect");
    for name in CREDENTIALS {
        assert!(asked[0].header(name).is_some(), "{name} missing: {asked:?}");
    }

    // The CDN never saw a credential: not on the probe, not on any range.
    let seen = cdn.state.request_log.lock().unwrap().clone();
    assert!(seen.len() >= 5, "probe and ranges: {}", seen.len());
    for r in &seen {
        for name in CREDENTIALS {
            assert_eq!(r.header(name), None, "{name} reached the other host: {r:?}");
        }
        // Nor what may be one and has a name of its own.
        assert_eq!(r.header("x-client"), None, "{r:?}");
    }
}

#[tokio::test]
async fn credentials_stay_after_a_redirect_on_the_same_host() {
    let server = serve(ServerConfig::new(3 * MIB)).await;
    let link = server.redirect("/download?id=7", "/file.bin");
    let dir = TempDir::new("same-host");
    let dest = dir.path("out.bin");

    engine()
        .start(request_with_credentials(link, &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, &server.body);

    let seen = server.state.requests_to("/file.bin");
    assert!(seen.len() >= 5, "probe and ranges: {}", seen.len());
    for r in &seen {
        for name in CREDENTIALS {
            assert!(r.header(name).is_some(), "{name} missing: {r:?}");
        }
    }
}

#[tokio::test]
async fn speed_limit_is_respected() {
    const RATE: u64 = 400 * KIB as u64;
    const SIZE: usize = 600 * KIB;
    let server = serve(ServerConfig::new(SIZE)).await;
    let dir = TempDir::new("limit");
    let dest = dir.path("out.bin");
    let mut req = request(server.url(), &dest);
    // The clock starts before the limiter exists, so it can only overstate
    // the time the limiter had: the checks below err on the safe side.
    let start = Instant::now();
    req.options.limit = RateLimiter::new(RATE);
    req.options.write_buffer = 16 * KIB;

    // A limit means: at no moment has more arrived than the rate allows
    // for the time that has passed. Check that all the way through. A busy
    // machine only makes the download slower, never faster, so this holds
    // however loaded it is. A quarter second of slack (the limiter's burst)
    // is far more than the check needs.
    let handle = engine().start(req);
    let allowance = RATE / 4;
    let hung = start + HANG;
    while !handle.is_finished() {
        let downloaded = handle.progress().downloaded;
        let allowed = (start.elapsed().as_secs_f64() * RATE as f64) as u64 + allowance;
        assert!(
            downloaded <= allowed,
            "{downloaded} bytes after {:?}, the limit allows {allowed}",
            start.elapsed()
        );
        // The limiter must not strangle the download either: unlimited it
        // takes milliseconds and limited about 1.5 s.
        assert!(Instant::now() < hung, "stuck at {downloaded} bytes");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    handle.wait().await.unwrap();
    let elapsed = start.elapsed();

    assert_file(&dest, &server.body);
    // The same rule at the end: 600 KiB at 400 KiB/s can't take less than
    // 1.25 s even with the full burst allowance. It is the limit itself that
    // is measured, and a busy machine only adds to the time.
    let fastest = Duration::from_secs_f64((SIZE as u64 - allowance) as f64 / RATE as f64);
    assert!(elapsed >= fastest, "too fast: {elapsed:?}");
}

#[tokio::test]
async fn empty_file_downloads() {
    let server = serve(ServerConfig::new(0)).await;
    let dir = TempDir::new("empty");
    let dest = dir.path("empty.bin");

    let outcome = engine()
        .start(request(server.url(), &dest))
        .wait()
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Completed { bytes: 0, .. }));
    assert_eq!(std::fs::read(&dest).unwrap().len(), 0);
}

#[tokio::test]
async fn missing_file_is_an_error() {
    let server = serve(ServerConfig::new(10)).await;
    let dir = TempDir::new("missing");
    let dest = dir.path("x.bin");

    let err = engine()
        .start(request(server.url_for("/nope"), &dest))
        .wait()
        .await
        .unwrap_err();
    // The test server answers unknown paths with 403.
    assert!(matches!(err, EngineError::Net(_)), "got {err:?}");
}

#[tokio::test]
async fn an_answer_without_a_file_is_a_failure_and_an_empty_file_is_none() {
    let page = |path: &str, status| Page::new(path, "text/plain", "").with_status(status);
    let pages = vec![page("/204", 204), page("/205", 205), page("/200", 200)];
    let base = serve_pages(pages).await;
    let link = |path: &str| Url::parse(&format!("{base}{path}")).unwrap();
    let dir = TempDir::new("no-content");
    // What the link gave when it was looked at is no promise.
    let empty = engine().probe(&UrlSource::new(link("/200"))).await.unwrap();
    assert_eq!(empty.total, Some(0));
    for (path, words) in [("/204", "204 No Content"), ("/205", "205 Reset Content")] {
        for probe in [None, Some(&empty)] {
            let mut request = request(link(path), &dir.path("out.bin"));
            request.probe = probe.cloned().map(|mut info: ProbeInfo| {
                info.url = link(path);
                info
            });
            let error = engine().start(request).wait().await.unwrap_err();
            assert!(matches!(error, EngineError::NoContent(_)), "{error:?}");
            assert_eq!(
                error.to_string(),
                format!("the server has no file at this link (it answered {words})")
            );
            assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
        }
    }

    let dest = dir.path("empty.bin");
    engine()
        .start(request(link("/200"), &dest))
        .wait()
        .await
        .unwrap();
    assert_file(&dest, b"");
}

#[tokio::test]
async fn probe_reads_filename_from_content_disposition() {
    let server = serve(ServerConfig {
        content_disposition: Some("attachment; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf".into()),
        ..ServerConfig::new(100)
    })
    .await;
    let info = engine().probe(&UrlSource::new(server.url())).await.unwrap();
    assert_eq!(info.filename, "résumé.pdf");
    assert!(info.ranges);
    assert_eq!(info.total, Some(100));
    assert_eq!(info.etag.as_deref(), Some("\"v1\""));
}

#[tokio::test]
async fn probe_tells_the_content_type_as_it_is() {
    let kind = "application/x-bittorrent; charset=x";
    let base = serve_pages(vec![Page::new("/get.php", kind, "d1:a1:be")]).await;
    let source = UrlSource::new(Url::parse(&format!("{base}/get.php")).unwrap());
    let info = engine().probe(&source).await.unwrap();
    assert_eq!(info.filename, "get.php");
    assert_eq!(info.content_type.as_deref(), Some(kind));
}

#[tokio::test]
async fn very_long_filename_still_downloads() {
    // A media title far beyond what a filesystem takes as a name. The name
    // from the probe must leave room for the suffixes used while
    // downloading, and keep its extension.
    let server = serve(ServerConfig {
        content_disposition: Some(format!("attachment; filename=\"{}.mp4\"", "t".repeat(300))),
        ..ServerConfig::new(300 * KIB)
    })
    .await;
    let engine = engine();
    let info = engine.probe(&UrlSource::new(server.url())).await.unwrap();
    assert_eq!(info.filename.len(), allmedia_engine::MAX_FILENAME_BYTES);
    assert!(info.filename.ends_with(".mp4"));

    // The worst case the apps produce: a ` (99)` counter and `.amdpart`.
    let dir = TempDir::new("long-name");
    let (stem, ext) = info.filename.rsplit_once('.').unwrap();
    let dest = dir.path(&format!("{stem} (99).{ext}"));
    let mut part = dest.clone().into_os_string();
    part.push(".amdpart");
    let mut req = request(server.url(), &dest);
    req.options.part_path = Some(part.into());
    req.probe = Some(info);

    engine.start(req).wait().await.unwrap();
    assert_file(&dest, &server.body);
}
