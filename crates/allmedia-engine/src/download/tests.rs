//! Whole downloads, where a test needs to hold something inside of them. The
//! others are in the crate's `tests` folder.

use std::{
    io,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};

use allmedia_net::Net;
use allmedia_testkit::ServerConfig;

use super::{DownloadControl, DownloadRequest, Engine, Outcome, ResumeState};
use crate::{
    UrlSource,
    file::{PartFile, meanwhile},
};

/// Pauses a download whose first sync is still not done, and does
/// `meanwhile` with its partial file. Returns what the state said when
/// the download could have been left alone (`None` if it never could),
/// what it says at the end, and how much was written.
///
/// `goes`: how that sync and those after it go at last. `None`: they
/// are not done before the download has ended.
async fn paused_on_a_slow_disk(
    name: &str,
    meanwhile: impl FnOnce(&Path),
    goes: Option<io::Result<()>>,
) -> (Option<u64>, u64, u64) {
    // The server sends whole pieces of 16 KiB.
    const HELD: u64 = 20 * 16 * 1024;
    let name = format!("allmedia-engine-slow-{name}-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let server = allmedia_testkit::serve(ServerConfig::new(4 << 20)).await;
    let _held = server.hold("/file.bin", HELD);
    let source = Arc::new(UrlSource::new(server.url()));
    let mut request = DownloadRequest::new(source, dir.join("out.bin"));
    request.options.connections = 2;
    request.options.sync_every = Duration::from_millis(10);
    let (tell, gate) = std::sync::mpsc::channel();
    let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
    let handle = Engine::new(net).start(request);
    *handle.shared.synced.gate.lock().unwrap() = Some(gate);
    let control = handle.control();
    let until = async |done: &dyn Fn() -> bool| {
        let wait = async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let limit = Duration::from_secs(120);
        tokio::time::timeout(limit, wait).await.expect("too long");
    };
    let claimed = || control.resume_state().unwrap().downloaded();
    until(&|| control.progress().downloaded >= 2 * HELD).await;
    assert_eq!((claimed(), control.awaits_disk()), (0, false));

    control.pause();
    meanwhile(&dir.join("out.bin.part"));
    until(&|| control.awaits_disk() || handle.is_finished()).await;
    let could_leave = control.awaits_disk().then(&claimed);
    if could_leave.is_some() {
        // It writes no more, so the next run can begin.
        let next = PartFile::open_existing(&dir.join("out.bin.part"));
        assert!(next.expect("not in use").is_some());
    }
    if let Some(goes) = goes {
        assert!(!handle.is_finished());
        tell.send(goes).unwrap();
        drop(tell);
    } else {
        until(&|| handle.is_finished()).await;
        drop(tell);
    }
    let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
        panic!("not paused");
    };
    let _ = std::fs::remove_dir_all(&dir);
    (
        could_leave,
        state.downloaded(),
        control.progress().downloaded,
    )
}

/// Where files can't be locked, a download goes on without that.
#[tokio::test]
async fn a_file_system_without_locks_is_good_enough() {
    for ranges in [true, false] {
        let name = format!(
            "allmedia-engine-without-locks-{ranges}-{}",
            std::process::id()
        );
        let dir = std::env::temp_dir().join(name);
        let config = ServerConfig {
            ranges,
            ..ServerConfig::new(1 << 20)
        };
        let server = allmedia_testkit::serve(config).await;
        let gate = server.hold("/file.bin", 100 << 10);
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let start = |resume| {
            let source = Arc::new(UrlSource::new(server.url()));
            let mut request = DownloadRequest::new(source, dir.join("out.bin"));
            request.resume = resume;
            Engine::new(net.clone()).start(request)
        };
        let handle = start(None);
        gate.holds(1).await;
        handle.pause();
        let Outcome::Paused(state) = handle.wait().await.unwrap() else {
            panic!("not paused");
        };
        assert_eq!(state.is_some(), ranges);
        gate.open();
        let ended = start(state).wait().await.unwrap();
        assert!(matches!(ended, Outcome::Completed { .. }), "{ended:?}");
        assert!(std::fs::read(dir.join("out.bin")).unwrap() == *server.body);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// How many files of this process are the one at `path`.
#[cfg(unix)]
fn times_open(path: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;
    // Not by the device: macOS names another one there.
    let id = |path: &Path| std::fs::metadata(path).map(|m| (m.len(), m.ino()));
    let ours = id(path).unwrap();
    let open = std::fs::read_dir("/dev/fd").unwrap();
    let open = open.filter_map(|fd| id(&fd.ok()?.path()).ok());
    open.filter(|there| *there == ours).count()
}

/// The disk is in the middle of a sync, or of the last one, and stays so
/// until the test is over.
#[cfg(unix)]
#[tokio::test]
async fn a_download_that_is_cancelled_waits_for_no_disk_and_closes_its_file() {
    for (n, is_paused) in [false, true].into_iter().enumerate() {
        let name = format!("allmedia-engine-cancel-{n}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let part = dir.join("out.bin.part");
        let server = allmedia_testkit::serve(ServerConfig::new(4 << 20)).await;
        let held = server.hold("/file.bin", 320 << 10);
        let source = Arc::new(UrlSource::new(server.url()));
        let mut request = DownloadRequest::new(source, dir.join("out.bin"));
        request.options.connections = 2;
        request.options.sync_every = Duration::from_millis(10);
        let (tell, gate) = std::sync::mpsc::channel();
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let handle = Engine::new(net).start(request);
        let shared = handle.shared.clone();
        *shared.synced.gate.lock().unwrap() = Some(gate);
        let limit = Duration::from_secs(120);
        let at_gate = async {
            held.holds(2).await;
            while shared.synced.gate.try_lock().is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(limit, at_gate).await.expect("a sync");
        assert_eq!(times_open(&part), 1);

        if is_paused {
            handle.pause();
        }
        handle.cancel();
        // Nothing brings it back.
        handle.pause();
        let ended = tokio::time::timeout(limit, handle.wait()).await;
        assert_eq!(ended.expect("it waits").unwrap(), Outcome::Paused(None));
        assert!(shared.synced.gate.try_lock().is_err(), "still held");
        assert_eq!(times_open(&part), 0, "paused: {is_paused}");
        assert_eq!(shared.synced.known().0[0].downloaded, 0);
        std::fs::remove_dir_all(&dir).unwrap();
        drop(tell);
    }
}

#[tokio::test]
async fn a_slow_disk_costs_nothing_and_one_that_fails_what_it_had_not_taken() {
    let nothing = |_: &Path| {};
    let gone = |part: &Path| std::fs::remove_file(part).unwrap();
    let broken = Err(io::Error::other("pulled out"));
    let (slow, failed, away) = tokio::join!(
        paused_on_a_slow_disk("slow", nothing, Some(Ok(()))),
        paused_on_a_slow_disk("failed", nothing, Some(broken)),
        paused_on_a_slow_disk("away", gone, None),
    );
    let (could_leave, end, written) = slow;
    assert!(written > 0);
    assert_eq!((could_leave, end), (Some(written), written));

    let (could_leave, end, written) = failed;
    assert_eq!((could_leave, end), (Some(written), 0));

    // It is not even waited for.
    let (could_leave, end, _) = away;
    assert_eq!((could_leave, end), (None, 0));
}

/// Somebody else's file is at the partial path, so the download makes one
/// beside it. That is complete and its name is taken, a numbered one because
/// there is a file at the other, when the download is cancelled and the name
/// is lost again: a folder has it now.
#[tokio::test]
async fn a_cancel_in_the_moment_of_the_naming_leaves_no_empty_partial_file() {
    // How long the file is, and whether another empty one has taken the place
    // of the partial file by then.
    let cases = [(0, false), (0, true), (100 << 10, false)];
    for (n, (len, is_replaced)) in cases.into_iter().enumerate() {
        if is_replaced && cfg!(not(unix)) {
            continue; // told by its length and times only
        }
        let name = format!("allmedia-engine-naming-{n}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let users = ["out.bin", "out.bin.part", "out.bin (1).part"];
        for name in users {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let beside = dir.join("out.bin (2).part");

        let control = Arc::new(OnceLock::<DownloadControl>::new());
        let (is_named, part) = (control.clone(), beside.clone());
        meanwhile::to(beside.clone(), move |name| {
            is_named.wait().cancel();
            std::fs::remove_file(name).unwrap();
            std::fs::create_dir(name).unwrap();
            if is_replaced {
                // Written under another name, as the first one is still open.
                let new = part.with_extension("new");
                std::fs::write(&new, "").unwrap();
                std::fs::rename(new, &part).unwrap();
            }
        });
        let server = allmedia_testkit::serve(ServerConfig::new(len)).await;
        let source = Arc::new(UrlSource::new(server.url()));
        let mut request = DownloadRequest::new(source, dir.join("out.bin"));
        request.resume = Some(ResumeState {
            total: 1000,
            as_sent: true,
            ..ResumeState::default()
        });
        let net = Net::new(&allmedia_net::NetConfig::default()).unwrap();
        let handle = Engine::new(net).start(request);
        control.set(handle.control()).unwrap();
        let ended = handle.wait().await.unwrap();

        assert_eq!(ended, Outcome::Paused(None), "{n}");
        assert!(
            dir.join("out (1).bin").is_dir(),
            "{n}: it came to the naming"
        );
        for name in users {
            let there = std::fs::read_to_string(dir.join(name)).unwrap();
            assert_eq!(there, name, "{n}");
        }
        // Only an empty one is deleted, and only if it is the download's.
        let left = std::fs::read(&beside).ok();
        let stays = (is_replaced || len > 0).then(|| server.body.to_vec());
        assert!(left == stays, "{n}: {:?}", left.map(|left| left.len()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
