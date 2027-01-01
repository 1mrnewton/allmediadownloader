//! What a download does with the files on disk: the place it is saved to,
//! and its partial file.

#![allow(clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_engine::{
    DownloadHandle, DownloadRequest, Engine, EngineError, FileCheck, MAX_FILENAME_BYTES, Outcome,
    ReserveError, ResumeState, Segment, UrlSource, reserve,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Gate, Server, ServerConfig, serve};

const KIB: usize = 1024;
const LEN: usize = 1024 * KIB + 17;

fn engine() -> Engine {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    Engine::new(Net::new(&config).unwrap())
}

/// A fresh folder per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("allmedia-engine-files-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The names in the folder, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A server that holds a download part-way until the test opens the gate, so
/// that the test can do something while it runs.
async fn held_server(ranges: bool) -> (Server, Gate) {
    let server = serve(ServerConfig {
        ranges,
        ..ServerConfig::new(LEN)
    })
    .await;
    let gate = hold(&server);
    (server, gate)
}

/// Each of the four connections gets a quarter of its part.
fn hold(server: &Server) -> Gate {
    server.hold("/file.bin", LEN as u64 / 16)
}

fn request(url: Url, dest: &Path) -> DownloadRequest {
    let mut r = DownloadRequest::new(Arc::new(UrlSource::new(url)), dest);
    r.options.connections = 4;
    r.options.min_split = 64 * KIB as u64;
    r.options.write_buffer = 16 * KIB;
    r.options.max_retries = 1;
    r.options.retry_delay = Duration::from_millis(10);
    r
}

/// Waits until the download has written something.
async fn running(handle: &DownloadHandle) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while handle.progress().downloaded == 0 {
        assert!(!handle.is_finished(), "over before the test did its part");
        assert!(Instant::now() < deadline, "download stalled");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn completed(outcome: Outcome) -> PathBuf {
    match outcome {
        Outcome::Completed { path, bytes } => {
            assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes);
            path
        }
        other => panic!("not completed: {other:?}"),
    }
}

/// Downloads to `out.bin`, calls `meanwhile` with that path while the
/// download runs, and returns where the file was saved. Its content is
/// checked.
async fn download_while(dir: &TempDir, ranges: bool, meanwhile: impl FnOnce(&Path)) -> PathBuf {
    download_as(dir, "out.bin", ranges, meanwhile).await
}

/// The same for a file with this name.
async fn download_as(
    dir: &TempDir,
    name: &str,
    ranges: bool,
    meanwhile: impl FnOnce(&Path),
) -> PathBuf {
    let (server, gate) = held_server(ranges).await;
    let dest = dir.path(name);
    let handle = engine().start(request(server.url(), &dest));
    running(&handle).await;
    meanwhile(&dest);
    gate.open();
    let path = completed(handle.wait().await.unwrap());
    assert!(std::fs::read(&path).unwrap() == *server.body, "whole");
    path
}

#[tokio::test]
async fn a_file_that_appeared_meanwhile_is_not_replaced() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        let path = download_while(&dir, ranges, |dest| {
            std::fs::write(dest, b"somebody's work").unwrap();
        })
        .await;
        assert_eq!(path, dir.path("out (1).bin"), "ranges: {ranges}");
        assert_eq!(
            std::fs::read(dir.path("out.bin")).unwrap(),
            b"somebody's work"
        );
        assert_eq!(dir.names(), ["out (1).bin", "out.bin"], "nothing else");
    }
}

#[tokio::test]
async fn a_second_packed_archive_keeps_both_of_its_endings() {
    let longest = format!("{}.tar.gz", "n".repeat(233));
    for (name, second) in [
        ("same.tar.gz", "same (1).tar.gz"),
        ("a.b.zip", "a.b (1).zip"),
        (&longest, &format!("{} (1).tar.gz", "n".repeat(229))),
    ] {
        let dir = TempDir::new();
        let there = |dest: &Path| std::fs::write(dest, b"somebody's work").unwrap();
        let path = download_as(&dir, name, true, there).await;
        assert_eq!(path, dir.path(second));
    }
}

#[tokio::test]
async fn an_empty_file_is_not_replaced_either() {
    let dir = TempDir::new();
    let path = download_while(&dir, true, |dest| std::fs::write(dest, b"").unwrap()).await;
    assert_eq!(path, dir.path("out (1).bin"));
    assert_eq!(std::fs::metadata(dir.path("out.bin")).unwrap().len(), 0);
}

#[tokio::test]
async fn a_folder_that_appeared_meanwhile_is_not_replaced() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        // An empty one: a rename could replace it on some systems.
        let path = download_while(&dir, ranges, |dest| std::fs::create_dir(dest).unwrap()).await;
        assert_eq!(path, dir.path("out (1).bin"));
        assert!(dir.path("out.bin").is_dir());
        assert_eq!(dir.names(), ["out (1).bin", "out.bin"]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_broken_link_that_appeared_meanwhile_is_not_replaced() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        let target = dir.path("not there");
        let path = download_while(&dir, ranges, |dest| {
            std::os::unix::fs::symlink(&target, dest).unwrap();
        })
        .await;
        assert_eq!(path, dir.path("out (1).bin"));
        assert_eq!(std::fs::read_link(dir.path("out.bin")).unwrap(), target);
        assert!(!target.exists(), "nothing was written through the link");
    }
}

#[tokio::test]
async fn numbers_that_are_taken_are_skipped() {
    let dir = TempDir::new();
    let path = download_while(&dir, true, |dest| {
        std::fs::write(dest, b"0").unwrap();
        std::fs::write(dir.path("out (1).bin"), b"1").unwrap();
        std::fs::create_dir(dir.path("out (2).bin")).unwrap();
    })
    .await;
    assert_eq!(path, dir.path("out (3).bin"));
    assert_eq!(std::fs::read(dir.path("out.bin")).unwrap(), b"0");
    assert_eq!(std::fs::read(dir.path("out (1).bin")).unwrap(), b"1");
}

#[tokio::test]
async fn a_long_name_makes_room_for_the_number() {
    let server = serve(ServerConfig::new(LEN)).await;
    let dir = TempDir::new();
    let dest = dir.path(&format!("{}.bin", "x".repeat(MAX_FILENAME_BYTES - 4)));
    std::fs::write(&dest, b"old").unwrap();

    let handle = engine().start(request(server.url(), &dest));
    let path = completed(handle.wait().await.unwrap());
    let name = path.file_name().unwrap().to_str().unwrap();
    assert_eq!(name.len(), MAX_FILENAME_BYTES);
    assert!(name.ends_with("x (1).bin"), "{name}");
    assert_eq!(std::fs::read(&dest).unwrap(), b"old");
}

#[tokio::test]
async fn downloads_that_end_at_one_place_all_survive() {
    let server = serve(ServerConfig::new(100 * KIB)).await;
    let dir = TempDir::new();
    let dest = dir.path("out.bin");
    let engine = engine();
    let handles: Vec<_> = (0..12)
        .map(|i| {
            let mut r = request(server.url(), &dest);
            r.options.part_path = Some(dir.path(&format!("{i}.part")));
            engine.start(r)
        })
        .collect();
    let mut paths = Vec::new();
    for handle in handles {
        let path = completed(handle.wait().await.unwrap());
        assert!(std::fs::read(&path).unwrap() == *server.body);
        paths.push(path);
    }
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), 12, "each has a name of its own");
    assert_eq!(dir.names().len(), 12, "and nothing else is left");
}

#[tokio::test]
async fn replacing_waits_for_the_complete_file() {
    for ranges in [true, false] {
        let (server, gate) = held_server(ranges).await;
        let dir = TempDir::new();
        let dest = dir.path("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let start = || {
            let mut r = request(server.url(), &dest);
            r.options.replace = true;
            engine().start(r)
        };

        // One that fails half-way leaves the old file.
        let handle = start();
        running(&handle).await;
        *server.state.valid_path.lock().unwrap() = "/gone".into();
        gate.open();
        handle.wait().await.unwrap_err();
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");

        *server.state.valid_path.lock().unwrap() = "/file.bin".into();
        let gate = hold(&server);
        let handle = start();
        running(&handle).await;
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        gate.open();
        assert_eq!(completed(handle.wait().await.unwrap()), dest);
        assert!(std::fs::read(&dest).unwrap() == *server.body);
        assert_eq!(dir.names(), ["out.bin"]);
    }
}

#[tokio::test]
async fn a_file_that_is_turned_down_replaces_nothing() {
    for ranges in [true, false] {
        let server = serve(ServerConfig {
            ranges,
            ..ServerConfig::new(LEN)
        })
        .await;
        let dir = TempDir::new();
        let dest = dir.path("out.bin");
        std::fs::write(&dest, b"old").unwrap();
        let start = |answer: Result<(), &'static str>| {
            let mut r = request(server.url(), &dest);
            r.options.replace = true;
            let body = server.body.clone();
            r.options.check = Some(FileCheck::new(move |file| {
                assert!(std::fs::read(file).unwrap() == *body, "it is complete");
                answer.map_err(str::to_owned)
            }));
            engine().start(r).wait()
        };

        let error = start(Err("not this one")).await.unwrap_err();
        assert!(
            matches!(&error, EngineError::Rejected(why) if why == "not this one"),
            "{error:?}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert_eq!(dir.names(), ["out.bin", "out.bin.part"]);

        assert_eq!(completed(start(Ok(())).await.unwrap()), dest);
        assert!(std::fs::read(&dest).unwrap() == *server.body);
        assert_eq!(dir.names(), ["out.bin"]);
    }
}

/// What the system still has in memory is lost when the disk is pulled out,
/// so the state for a resume does not claim it. The tests in `room.rs` pull
/// real disks out.
#[tokio::test]
async fn the_resume_state_claims_only_what_was_synced() {
    let (server, _gate) = held_server(true).await;
    let dir = TempDir::new();
    let start = |sync_every| {
        let mut r = request(server.url(), &dir.path("out.bin"));
        r.options.sync_every = sync_every;
        engine().start(r)
    };
    let claimed = |handle: &DownloadHandle| handle.control().resume_state().unwrap().downloaded();

    let handle = start(Duration::from_secs(3600));
    running(&handle).await;
    assert_eq!(claimed(&handle), 0);
    // The last sync is when it stops.
    let control = handle.control();
    handle.pause();
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("not paused");
    };
    assert!(state.downloaded() > 0);
    assert_eq!(state.downloaded(), control.progress().downloaded);

    let handle = start(Duration::from_millis(10));
    let deadline = Instant::now() + Duration::from_secs(120);
    while handle.control().resume_state().is_none() || claimed(&handle) == 0 {
        assert!(Instant::now() < deadline, "never synced");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    handle.pause();
    handle.wait().await.unwrap();
}

/// What a process that died between taking the name and moving the file
/// there leaves: an empty file, and the partial file with everything in it.
#[tokio::test]
async fn a_crash_at_the_very_end_loses_nothing() {
    let server = serve(ServerConfig::new(LEN)).await;
    let dir = TempDir::new();
    let dest = dir.path("out.bin");
    std::fs::write(&dest, b"").unwrap();
    std::fs::write(dir.path("out.bin.part"), &*server.body).unwrap();

    let mut r = request(server.url(), &dest);
    r.resume = Some(ResumeState {
        total: LEN as u64,
        etag: Some("\"v1\"".into()),
        last_modified: None,
        etag_varies: false,
        segments: vec![Segment {
            start: 0,
            end: LEN as u64 - 1,
            downloaded: LEN as u64,
        }],
        ..ResumeState::default()
    });
    let path = completed(engine().start(r).wait().await.unwrap());
    assert_eq!(path, dir.path("out (1).bin"));
    assert!(std::fs::read(&path).unwrap() == *server.body);
    assert_eq!(
        *server.state.range_log.lock().unwrap(),
        ["bytes=0-0"],
        "only the probe: nothing is downloaded again"
    );
}

/// Runs a download, calls `meanwhile` with the path of its partial file and
/// returns the error it must end with.
async fn fail_while(dir: &TempDir, ranges: bool, meanwhile: impl FnOnce(&Path)) -> EngineError {
    let (server, gate) = held_server(ranges).await;
    let dest = dir.path("sub/out.bin");
    let handle = engine().start(request(server.url(), &dest));
    running(&handle).await;
    meanwhile(&dir.path("sub/out.bin.part"));
    gate.open();
    let error = handle.wait().await.unwrap_err();
    assert!(!dest.exists(), "nothing took the name");
    error
}

#[tokio::test]
async fn a_partial_file_that_goes_away_is_named_as_the_reason() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        let error = fail_while(&dir, ranges, |part| std::fs::remove_file(part).unwrap()).await;
        assert!(error.is_partial_file_gone(), "{error:?}");
        assert!(error.to_string().contains("out.bin.part"), "{error}");

        let dir = TempDir::new();
        let sub = dir.path("sub");
        let error = fail_while(&dir, ranges, |_| std::fs::remove_dir_all(&sub).unwrap()).await;
        assert!(error.is_partial_file_gone(), "{error:?}");
        assert!(!sub.exists(), "the folder is not made again for nothing");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn another_file_at_the_partial_path_is_not_taken_for_ours() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        let part = dir.path("sub/out.bin.part");
        let error = fail_while(&dir, ranges, |part| {
            // The first file is still open, so the second is another one.
            std::fs::remove_file(part).unwrap();
            std::fs::write(part, vec![9; LEN]).unwrap();
        })
        .await;
        assert!(error.is_partial_file_gone(), "{error:?}");
        assert!(std::fs::read(&part).unwrap() == vec![9; LEN], "left alone");
    }
}

#[tokio::test]
async fn a_server_error_is_not_blamed_on_the_partial_file() {
    let (server, gate) = held_server(false).await;
    let dir = TempDir::new();
    let handle = engine().start(request(server.url(), &dir.path("out.bin")));
    running(&handle).await;
    *server.state.valid_path.lock().unwrap() = "/gone".into();
    gate.open();
    assert!(!handle.wait().await.unwrap_err().is_partial_file_gone());
}

#[test]
fn of_many_who_reserve_one_path_exactly_one_gets_it() {
    let dir = TempDir::new();
    for round in 0..50 {
        let part = dir.path(&format!("{round}/out.bin.part"));
        let start = std::sync::Barrier::new(16);
        let results: Vec<_> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..16)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        reserve(&part)
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let got = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(got, 1, "round {round}");
        for error in results.iter().filter_map(|r| r.as_ref().err()) {
            assert!(matches!(error, ReserveError::Taken), "{error:?}");
        }
    }
}

#[test]
fn a_reservation_ends_when_it_is_dropped_but_not_when_it_is_kept() {
    let dir = TempDir::new();
    let part = dir.path("out.bin.part");
    let first = reserve(&part).unwrap();
    assert_eq!(first.path(), part);
    assert!(matches!(reserve(&part), Err(ReserveError::Taken)));
    drop(first);
    assert_eq!(dir.names(), [""; 0]);

    assert_eq!(reserve(&part).unwrap().keep(), part);
    assert!(matches!(reserve(&part), Err(ReserveError::Taken)));

    // A file that has something in it is not a reservation any more.
    let used = dir.path("used.part");
    let reservation = reserve(&used).unwrap();
    std::fs::write(&used, b"data").unwrap();
    drop(reservation);
    assert_eq!(std::fs::read(&used).unwrap(), b"data");
}

#[test]
fn a_path_that_cannot_be_reserved_is_not_called_taken() {
    let dir = TempDir::new();
    std::fs::write(dir.path("file"), b"").unwrap();
    let error = reserve(dir.path("file/out.bin.part")).unwrap_err();
    assert!(matches!(error, ReserveError::Io(_)), "{error:?}");
    // Whatever it is that has the name.
    std::fs::create_dir(dir.path("folder.part")).unwrap();
    let error = reserve(dir.path("folder.part")).unwrap_err();
    assert!(matches!(error, ReserveError::Taken), "{error:?}");
}

/// The path stays the download's own through a pause and a restart, with
/// ranges and without, and is free when the file is complete.
#[tokio::test]
async fn a_reserved_path_belongs_to_its_download_until_the_end() {
    for ranges in [true, false] {
        let (server, gate) = held_server(ranges).await;
        let dir = TempDir::new();
        let dest = dir.path("out.bin");
        let part = reserve(dir.path("out.bin.part")).unwrap().keep();
        let engine = engine();

        let handle = engine.start(request(server.url(), &dest));
        running(&handle).await;
        assert!(matches!(reserve(&part), Err(ReserveError::Taken)));
        handle.pause();
        let Outcome::Paused(state) = handle.wait().await.unwrap() else {
            panic!("expected a pause");
        };
        assert_eq!(state.is_some(), ranges);
        assert!(matches!(reserve(&part), Err(ReserveError::Taken)));

        gate.open();
        let mut r = request(server.url(), &dest);
        r.resume = state;
        assert_eq!(completed(engine.start(r).wait().await.unwrap()), dest);
        assert!(std::fs::read(&dest).unwrap() == *server.body);
        assert_eq!(dir.names(), ["out.bin"]);
        drop(reserve(&part).unwrap());
    }
}

/// A download that reserved nothing leaves nothing when it is paused and
/// can't be resumed.
#[tokio::test]
async fn a_pause_without_ranges_leaves_no_partial_file_behind() {
    let (server, _gate) = held_server(false).await;
    let dir = TempDir::new();
    let handle = engine().start(request(server.url(), &dir.path("out.bin")));
    running(&handle).await;
    handle.pause();
    assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
    assert_eq!(dir.names(), [""; 0]);
}

/// The partial file was deleted, and another caller has the path by the time
/// the first download is paused.
#[tokio::test]
async fn a_pause_leaves_a_path_that_somebody_else_has_reserved_meanwhile() {
    let (server, _gate) = held_server(false).await;
    let dir = TempDir::new();
    let part = dir.path("out.bin.part");
    let mut r = request(server.url(), &dir.path("out.bin"));
    // It doesn't look for the file before the pause.
    r.options.sync_every = Duration::from_secs(3600);
    let handle = engine().start(r);
    running(&handle).await;
    std::fs::remove_file(&part).unwrap();
    let theirs = reserve(&part).unwrap().keep();

    handle.pause();
    assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));

    assert!(theirs.exists(), "their reservation still holds");
    assert!(matches!(reserve(&part), Err(ReserveError::Taken)));
}
