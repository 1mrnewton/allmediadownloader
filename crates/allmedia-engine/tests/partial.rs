//! Whose the partial file is: what a download takes for its own, and what it
//! does when the file goes away under it.

#![allow(clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

#[cfg(not(windows))]
use allmedia_engine::EngineError;
use allmedia_engine::{
    DownloadHandle, DownloadRequest, Engine, Outcome, ResumeState, UrlSource, reserve,
};
use allmedia_net::{Net, NetConfig, Url};
use allmedia_testkit::{Server, ServerConfig, serve};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

fn engine() -> Engine {
    Engine::new(Net::new(&NetConfig::default()).unwrap())
}

/// A fresh folder per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("allmedia-engine-partial-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The names in the folder, sorted.
    fn names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.0).unwrap();
        let name = |e: std::io::Result<std::fs::DirEntry>| e.unwrap().file_name();
        let mut names: Vec<_> = entries.map(|e| name(e).into_string().unwrap()).collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn request(url: Url, dest: &Path) -> DownloadRequest {
    let mut r = DownloadRequest::new(Arc::new(UrlSource::new(url)), dest);
    r.options.connections = 2;
    r.options.min_split = 64 * KIB as u64;
    r.options.write_buffer = 32 * KIB;
    r.options.retry_delay = Duration::from_millis(10);
    r
}

/// Waits for `done`, however long it takes on a busy machine.
async fn until(done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let limit = Duration::from_secs(120);
    tokio::time::timeout(limit, wait).await.expect("too long");
}

async fn paused(handle: DownloadHandle) -> ResumeState {
    handle.pause();
    match handle.wait().await.unwrap() {
        Outcome::Paused(Some(state)) => state,
        other => panic!("nothing to resume: {other:?}"),
    }
}

async fn saved_as(handle: DownloadHandle) -> PathBuf {
    match handle.wait().await.unwrap() {
        Outcome::Completed { path, .. } => path,
        other => panic!("not completed: {other:?}"),
    }
}

/// A state without a byte says nothing about what is in the file. So it is
/// only taken for the download's own if there is nothing in it.
#[tokio::test]
async fn before_the_first_byte_a_file_with_data_in_it_is_another_ones() {
    let len = 8 * MIB;
    let server = serve(ServerConfig::new(len)).await;
    let engine = engine();
    let foreign = allmedia_testkit::body_salted(len, 100);
    let mostly_empty = {
        let mut file = vec![0; len];
        file[len / 2] = 1;
        file
    };
    // What is at the partial path when the download goes on, if it is not
    // what the download left there.
    let cases = [
        (Some(&foreign), true),
        (Some(&mostly_empty), true),
        (None, false),
        (Some(&Vec::new()), false),
    ];
    for (n, (there, is_foreign)) in cases.into_iter().enumerate() {
        let gate = server.hold("/file.bin", 0);
        let dir = TempDir::new();
        let part = reserve(dir.path("out.bin.part")).unwrap().keep();
        let handle = engine.start(request(server.url(), &dir.path("out.bin")));
        gate.holds(2).await;
        let state = paused(handle).await;
        assert_eq!(state.downloaded(), 0);
        assert_eq!(std::fs::metadata(&part).unwrap().len(), len as u64);
        if let Some(there) = there {
            std::fs::write(&part, there).unwrap();
        }

        let mut again = request(server.url(), &dir.path("out.bin"));
        again.resume = Some(state);
        let handle = engine.start(again);
        until(|| handle.resume_state().is_some()).await;
        let partial = handle.resume_state().unwrap().partial;
        assert_eq!(partial.is_some(), is_foreign, "{n}: {partial:?}");
        gate.open();
        let path = saved_as(handle).await;
        assert_eq!(path, dir.path("out.bin"));
        assert!(std::fs::read(&path).unwrap() == *server.body, "{n}");
        if is_foreign {
            assert!(std::fs::read(&part).unwrap() == *there.unwrap(), "{n}");
            assert_eq!(dir.names(), ["out.bin", "out.bin.part"], "{n}");
        } else {
            assert_eq!(dir.names(), ["out.bin"], "{n}");
        }
    }
}

/// The server holds the download after a third of the bytes and never sends
/// more: it is the download that has to notice.
#[tokio::test]
async fn a_partial_file_that_goes_away_ends_the_download_early() {
    let len = 6 * MIB;
    let foreign = vec![9; len];
    for ranges in [true, false] {
        for is_replaced in [true, false] {
            if is_replaced && cfg!(not(unix)) {
                continue; // told by its length only
            }
            let server = serve(ServerConfig {
                ranges,
                ..ServerConfig::new(len)
            })
            .await;
            let connections = if ranges { 2 } else { 1 };
            let third = len / 3;
            let gate = server.hold("/file.bin", (third / connections) as u64);
            let dir = TempDir::new();
            let part = dir.path("out.bin.part");
            let mut r = request(server.url(), &dir.path("out.bin"));
            r.options.sync_every = Duration::from_millis(20);
            let handle = engine().start(r);
            gate.holds(connections).await;
            until(|| handle.progress().downloaded > 0).await;
            // Without ranges the first look at the link was sent some of the
            // file too, as much as fits between the two.
            until(|| server.state.active_on("/file.bin") == connections).await;
            let served = || server.state.bytes_served_on("/file.bin");
            let before = served();
            assert!(before < 2 * third as u64, "{before} of {len}");

            // The first one is still open, so the second is another one.
            std::fs::remove_file(&part).unwrap();
            if is_replaced {
                std::fs::write(&part, &foreign).unwrap();
            }
            let limit = Duration::from_secs(120);
            let ended = tokio::time::timeout(limit, handle.wait()).await;
            let error = ended.expect("it goes on").unwrap_err();

            assert!(error.is_partial_file_gone(), "{error:?}");
            assert_eq!(served(), before, "it asked for no more");
            if is_replaced {
                assert!(std::fs::read(&part).unwrap() == foreign, "left alone");
                assert_eq!(dir.names(), ["out.bin.part"]);
            } else {
                assert_eq!(dir.names(), [""; 0]);
            }
        }
    }
}

#[tokio::test]
async fn a_download_that_is_cancelled_leaves_the_file_it_was_given_and_no_other() {
    for ranges in [true, false] {
        let server = serve(ServerConfig {
            ranges,
            ..ServerConfig::new(MIB)
        })
        .await;
        let _gate = server.hold("/file.bin", 100 * KIB as u64);
        let dir = TempDir::new();
        let part = dir.path("out.bin.part");
        let handle = engine().start(request(server.url(), &dir.path("out.bin")));
        until(|| handle.progress().downloaded > 0).await;
        handle.cancel();
        assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
        assert_eq!(dir.names(), ["out.bin.part"], "ranges: {ranges}");
        if !ranges {
            continue;
        }

        // One that had to begin beside a file that isn't its own.
        std::fs::remove_file(&part).unwrap();
        let handle = engine().start(request(server.url(), &dir.path("out.bin")));
        until(|| handle.progress().downloaded > 0).await;
        let state = paused(handle).await;
        std::fs::write(&part, vec![9; MIB]).unwrap();
        let mut r = request(server.url(), &dir.path("out.bin"));
        r.resume = Some(state.clone());
        let handle = engine().start(r.clone());
        until(|| handle.progress().downloaded > 0).await;
        assert_eq!(dir.names(), ["out.bin (1).part", "out.bin.part"]);
        handle.cancel();
        assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
        assert_eq!(dir.names(), ["out.bin.part"]);
        assert!(std::fs::read(&part).unwrap() == vec![9; MIB], "left alone");

        // Before anything is known, a pause gives the state back.
        let handle = engine().start(r.clone());
        assert_eq!(paused(handle).await, state);
        let handle = engine().start(r);
        handle.cancel();
        assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
    }
}

/// The disk doesn't answer: the one thread for such questions is taken. What
/// was asked is answered after the caller has deleted the folder.
#[test]
fn a_download_that_is_cancelled_as_it_begins_waits_for_no_disk() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let test = async {
        for (ranges, is_resumed) in [(true, true), (true, false), (false, false)] {
            let server = serve(ServerConfig {
                ranges,
                ..ServerConfig::new(MIB)
            })
            .await;
            server.hold("/file.bin", 100 * KIB as u64);
            let dir = TempDir::new();
            let mut r = request(server.url(), &dir.path("out.bin"));
            r.probe = Some(engine().probe(&*r.source).await.unwrap());
            if is_resumed {
                let handle = engine().start(r.clone());
                until(|| handle.progress().downloaded > 0).await;
                r.resume = Some(paused(handle).await);
            }

            let (answer, asked) = std::sync::mpsc::channel::<()>();
            let disk = tokio::task::spawn_blocking(move || asked.recv());
            let handle = engine().start(r);
            // From here on it has only the disk to ask.
            until(|| handle.progress().total.is_some()).await;
            handle.cancel();
            let limit = Duration::from_secs(120);
            let ended = tokio::time::timeout(limit, handle.wait()).await;
            assert_eq!(ended.expect("it waits").unwrap(), Outcome::Paused(None));
            assert!(!disk.is_finished());

            std::fs::remove_dir_all(&dir.0).unwrap();
            answer.send(()).unwrap();
            disk.await.unwrap().unwrap();
            // Its turn comes after everything that was asked before.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(!dir.0.exists(), "ranges: {ranges}, resumed: {is_resumed}");
        }
    };
    runtime.block_on(test);
}

/// A download that has begun in `out.bin (1).part`, because a file of someone
/// else is at `out.bin.part`. It has some bytes and never gets the last ones.
async fn beside_another_file(
    ranges: bool,
    dir: &TempDir,
    sync_every: Duration,
) -> (DownloadHandle, Server) {
    let first = serve(ServerConfig::new(MIB)).await;
    first.hold("/file.bin", 100 * KIB as u64);
    let handle = engine().start(request(first.url(), &dir.path("out.bin")));
    until(|| handle.progress().downloaded > 0).await;
    let state = paused(handle).await;
    std::fs::write(dir.path("out.bin.part"), vec![9; MIB]).unwrap();

    let server = serve(ServerConfig {
        ranges,
        ..ServerConfig::new(MIB)
    })
    .await;
    server.hold("/file.bin", 100 * KIB as u64);
    let mut r = request(server.url(), &dir.path("out.bin"));
    r.resume = Some(state);
    r.options.sync_every = sync_every;
    let handle = engine().start(r);
    until(|| handle.progress().downloaded > 0).await;
    assert_eq!(dir.names(), ["out.bin (1).part", "out.bin.part"]);
    (handle, server)
}

/// So long that no test sees a download look for its file by itself.
const NEVER: Duration = Duration::from_secs(3600);

/// The empty file is what another download has just reserved.
#[cfg(unix)]
#[tokio::test]
async fn an_empty_file_in_the_place_of_the_one_beside_stays() {
    for ranges in [true, false] {
        for is_paused in [true, false] {
            let dir = TempDir::new();
            let often = Duration::from_millis(20);
            let sync_every = if is_paused { NEVER } else { often };
            let (handle, _server) = beside_another_file(ranges, &dir, sync_every).await;
            let beside = dir.path("out.bin (1).part");
            // At once, so that the path is never free in between.
            let reserved = reserve(dir.path("new")).unwrap().keep();
            std::fs::rename(reserved, &beside).unwrap();
            if is_paused {
                handle.pause();
            }
            let limit = Duration::from_secs(120);
            let ended = tokio::time::timeout(limit, handle.wait()).await;
            match ended.expect("it goes on") {
                Ok(Outcome::Paused(_)) => assert!(is_paused),
                Err(e) => assert!(!is_paused && e.is_partial_file_gone(), "{e:?}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(std::fs::read(&beside).unwrap(), [0; 0], "{ranges}");
        }
    }
}

/// One without ranges has nothing to go on with after a pause.
#[tokio::test]
async fn a_file_beside_that_holds_nothing_does_not_outlive_a_pause() {
    let dir = TempDir::new();
    let (handle, _server) = beside_another_file(false, &dir, NEVER).await;
    handle.pause();
    assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
    assert_eq!(dir.names(), ["out.bin.part"]);
}

#[tokio::test]
async fn a_download_that_is_cancelled_deletes_only_its_own_file_beside() {
    for ranges in [true, false] {
        let dir = TempDir::new();
        let (handle, _server) = beside_another_file(ranges, &dir, NEVER).await;
        handle.cancel();
        assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
        assert_eq!(dir.names(), ["out.bin.part"], "ranges: {ranges}");

        // Another one has the place of its own.
        let dir = TempDir::new();
        let (handle, _server) = beside_another_file(ranges, &dir, NEVER).await;
        let beside = dir.path("out.bin (1).part");
        std::fs::remove_file(&beside).unwrap();
        std::fs::write(&beside, [7; 500]).unwrap();
        handle.cancel();
        assert_eq!(handle.wait().await.unwrap(), Outcome::Paused(None));
        assert_eq!(std::fs::read(&beside).unwrap(), [7; 500], "{ranges}");
    }
}

#[cfg(not(windows))]
#[tokio::test]
async fn a_partial_file_that_is_written_to_is_left_to_its_download() {
    for ranges in [true, false] {
        let server = serve(ServerConfig {
            ranges,
            ..ServerConfig::new(MIB)
        })
        .await;
        let gate = server.hold("/file.bin", 100 * KIB as u64);
        let dir = TempDir::new();
        let part = dir.path("out.bin.part");
        let first = engine().start(request(server.url(), &dir.path("out.bin")));
        until(|| first.progress().downloaded > 0).await;

        // With a state or without, this one has no business there.
        let state = ResumeState {
            total: MIB as u64,
            ..ResumeState::default()
        };
        for resume in [None, Some(state)] {
            let mut r = request(server.url(), &dir.path("out.bin"));
            r.resume = resume;
            let error = engine().start(r).wait().await.unwrap_err();
            assert!(
                matches!(&error, EngineError::PartialInUse(path) if *path == part),
                "{error:?}"
            );
            assert_eq!(dir.names(), ["out.bin.part"]);
        }

        gate.open();
        let path = saved_as(first).await;
        assert!(std::fs::read(&path).unwrap() == *server.body);
        // Free again.
        let next = engine().start(request(server.url(), &dir.path("out.bin")));
        assert_eq!(saved_as(next).await, dir.path("out (1).bin"));
        assert_eq!(dir.names(), ["out (1).bin", "out.bin"]);
    }
}

/// Whatever the order: each is right, or was told that the file is in use.
#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_that_begin_at_one_partial_path_at_once_never_mix() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    for round in 0..20 {
        let dir = TempDir::new();
        let handles: Vec<_> = (0..4)
            .map(|_| engine().start(request(server.url(), &dir.path("out.bin"))))
            .collect();
        let mut saved = 0;
        for handle in handles {
            match handle.wait().await {
                Ok(Outcome::Completed { path, .. }) => {
                    assert!(std::fs::read(path).unwrap() == *server.body, "{round}");
                    saved += 1;
                }
                Err(EngineError::PartialInUse(_)) => {}
                other => panic!("{round}: {other:?}"),
            }
        }
        assert!(saved > 0, "{round}: nobody got the file");
        assert_eq!(dir.names().len(), saved, "{round}: {:?}", dir.names());
    }
}

/// Two states as they were saved on 30 December 2026: of a file of 1 MiB and
/// 17 bytes, before its first byte and with 96 KiB in each half.
#[tokio::test]
async fn states_saved_before_partial_files_were_locked_are_gone_on_with() {
    const LEN: usize = MIB + 17;
    const NO_BYTES: &str = r#"{"total":1048593,"etag":"\"v1\"","last_modified":null,"segments":[
        {"start":0,"end":524296,"downloaded":0},
        {"start":524297,"end":1048592,"downloaded":0}],"as_sent":true}"#;
    const SOME_BYTES: &str = r#"{"total":1048593,"etag":"\"v1\"","last_modified":null,"segments":[
        {"start":0,"end":524296,"downloaded":98304},
        {"start":524297,"end":1048592,"downloaded":98304}],"as_sent":true,"marks":[
        {"at":0,"len":40812,"hash":16767390096539891687},
        {"at":40812,"len":32768,"hash":14454396086556219725},
        {"at":73580,"len":24724,"hash":12689708278722066234},
        {"at":524297,"len":40806,"hash":566491240272857411},
        {"at":565103,"len":32768,"hash":580462289811041992},
        {"at":597871,"len":24730,"hash":1239958310633011773}]}"#;

    for (text, asked) in [
        (NO_BYTES, ["bytes=0-524296", "bytes=524297-1048592"]),
        (SOME_BYTES, ["bytes=622601-1048592", "bytes=98304-524296"]),
    ] {
        let server = serve(ServerConfig::new(LEN)).await;
        let state: ResumeState = serde_json::from_str(text).unwrap();
        let mut partial = vec![0; LEN];
        for segment in &state.segments {
            let start = segment.start as usize;
            let there = start..start + segment.downloaded as usize;
            partial[there.clone()].copy_from_slice(&server.body[there]);
        }
        let dir = TempDir::new();
        std::fs::write(dir.path("out.bin.part"), &partial).unwrap();
        // So that neither takes over a part of the other's range.
        let gate = server.hold("/file.bin", 0);

        let mut r = request(server.url(), &dir.path("out.bin"));
        r.resume = Some(state);
        let handle = engine().start(r);
        gate.holds(2).await;
        // Sorted as text.
        let mut ranges = server.state.range_log.lock().unwrap().clone();
        ranges.sort();
        assert_eq!(ranges, [&["bytes=0-0"], &asked[..]].concat());
        gate.open();
        let path = saved_as(handle).await;
        assert!(std::fs::read(&path).unwrap() == *server.body);
        assert_eq!(dir.names(), ["out.bin"], "in place");
    }
}
