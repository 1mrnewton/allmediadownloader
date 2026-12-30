//! Files that don't fit on the disk, and disks that fill up.

#![allow(clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_engine::{
    DownloadOptions, DownloadRequest, Engine, EngineError, UrlSource, free_space, reserve,
};
use allmedia_net::{Net, NetConfig, Url};
use allmedia_testkit::{ServerConfig, serve};

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
const TIB: u64 = 1 << 40;

fn engine() -> Engine {
    Engine::new(Net::new(&NetConfig::default()).unwrap())
}

fn request(url: Url, dest: &Path) -> DownloadRequest {
    let mut request = DownloadRequest::new(Arc::new(UrlSource::new(url)), dest);
    request.options = DownloadOptions {
        connections: 4,
        min_split: 256 * KIB as u64,
        write_buffer: 64 * KIB,
        retry_delay: Duration::from_millis(10),
        ..DownloadOptions::default()
    };
    request
}

/// A folder of its own per test, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("room-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The two numbers of a [`EngineError::DiskFull`].
#[track_caller]
fn numbers(error: &EngineError) -> (u64, u64) {
    match error {
        EngineError::DiskFull { needed, free } => (*needed, *free),
        other => panic!("expected a full disk, got {other:?}"),
    }
}

/// A server whose file claims to have 1000 TiB.
async fn huge(ranges: bool) -> allmedia_testkit::Server {
    let server = serve(ServerConfig {
        ranges,
        ..ServerConfig::new(MIB)
    })
    .await;
    let claimed = 1000 * TIB;
    server.state.announced_len.store(claimed, Ordering::SeqCst);
    server
}

#[tokio::test]
async fn a_file_larger_than_the_disk_fails_before_anything_is_made() {
    for ranges in [true, false] {
        let server = huge(ranges).await;
        let dir = TempDir::new(&format!("huge-{ranges}"));
        let dest = dir.0.join("sub/out.bin");
        let there = free_space(&dest).unwrap();

        let handle = engine().start(request(server.url(), &dest));
        let control = handle.control();
        let error = handle.wait().await.unwrap_err();

        let (needed, free) = numbers(&error);
        assert!(needed >= 1000 * TIB, "{needed}");
        // Other programs use the disk too.
        assert!(free.abs_diff(there) < 1 << 30, "{free} and {there}");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
        // Nothing of an earlier run is contradicted.
        assert_eq!(control.resume_state(), None);
    }
}

#[tokio::test]
async fn a_reserved_partial_file_stays_empty_when_the_file_does_not_fit() {
    let server = huge(true).await;
    let dir = TempDir::new("reserved");
    let part = reserve(dir.0.join("out.part")).unwrap().keep();
    let mut request = request(server.url(), &dir.0.join("out.bin"));
    request.options.part_path = Some(part.clone());

    let error = engine().start(request).wait().await.unwrap_err();

    numbers(&error);
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 0);
}

/// Real small disks. They are images made with `hdiutil`, which needs no
/// special rights, and are gone when the test is over.
#[cfg(target_os = "macos")]
mod small_disk {
    use std::{
        io::Write,
        process::{Command, Stdio},
        time::Instant,
    };

    use allmedia_engine::{DownloadHandle, Outcome, ResumeState, Segment};

    use super::*;

    struct Disk {
        dir: TempDir,
    }

    impl Disk {
        /// 40 MiB with a file system `hdiutil` knows by this name, for one
        /// test.
        fn new(test: &str, fs: &str) -> Self {
            let name = format!("{test}-{}", fs.trim_end_matches('+'));
            let disk = Self {
                dir: TempDir::new(&name),
            };
            let image = disk.dir.0.join("disk.dmg");
            std::fs::create_dir(disk.root()).unwrap();
            // ExFAT takes at most 11 characters.
            let create = ["create", "-size", "40m", "-fs", fs, "-volname", "AMD-TEST"];
            hdiutil(Command::new("hdiutil").args(create).arg(&image));
            disk.attach(&image);
            disk
        }

        fn attach(&self, image: &Path) {
            hdiutil(
                Command::new("hdiutil")
                    .args(["attach", "-nobrowse", "-mountpoint"])
                    .arg(self.root())
                    .arg(image),
            );
        }

        fn detach(&self) {
            hdiutil(
                Command::new("hdiutil")
                    .args(["detach", "-force", "-quiet"])
                    .arg(self.root()),
            );
        }

        /// Pulls the disk out. What is on it is what was at this moment:
        /// nothing that the system still had in memory. [`Disk::connect`]
        /// brings that back.
        fn pull_out(&self) {
            std::fs::copy(self.dir.0.join("disk.dmg"), self.dir.0.join("then.dmg")).unwrap();
            self.detach();
        }

        fn connect(&self) {
            self.attach(&self.dir.0.join("then.dmg"));
        }

        fn root(&self) -> PathBuf {
            self.dir.0.join("mnt")
        }

        /// Writes a file until `leave` bytes are free.
        fn fill(&self, leave: u64) {
            let mut file = std::fs::File::create(self.filler()).unwrap();
            let piece = vec![1; MIB];
            loop {
                let free = free_space(self.root()).unwrap();
                let much = free.saturating_sub(leave).min(MIB as u64) as usize;
                if much == 0 || file.write_all(&piece[..much]).is_err() {
                    break;
                }
                // Without this the disk still counts it as free.
                if file.sync_data().is_err() {
                    break;
                }
            }
        }

        fn filler(&self) -> PathBuf {
            self.root().join("filler")
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = Command::new("hdiutil")
                .args(["detach", "-force", "-quiet"])
                .arg(self.root())
                .status();
        }
    }

    fn hdiutil(command: &mut Command) {
        let status = command.stdout(Stdio::null()).status().unwrap();
        assert!(status.success(), "{command:?}");
    }

    async fn wait_for_bytes(handle: &DownloadHandle, bytes: usize) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while handle.progress().downloaded < bytes as u64 {
            assert!(Instant::now() < deadline, "download stalled");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// The file systems, and whether a file with holes takes up less space.
    const DISKS: [(&str, bool); 3] = [("APFS", true), ("HFS+", false), ("ExFAT", false)];

    /// Whether the last sync was before the disk went or never, the download
    /// goes on from what is on it. If that is nothing the state knows of, it
    /// starts over in the same file, for the disk has no room for two.
    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn a_disk_that_is_pulled_out_leaves_no_holes() {
        const HELD: usize = 6 * MIB;
        for fs in ["APFS", "HFS+", "ExFAT", "MS-DOS FAT32"] {
            for is_synced in [true, false] {
                for is_paused in [true, false] {
                    let case = format!("{fs}, synced: {is_synced}, paused: {is_paused}");
                    let disk = Disk::new("pulled", fs);
                    let server = serve(ServerConfig::new(24 * MIB)).await;
                    let gate = server.hold("/file.bin", HELD as u64);
                    let dest = disk.root().join("out.bin");
                    let mut first = request(server.url(), &dest);
                    first.options.connections = 2;
                    first.options.sync_every = match is_synced {
                        true => Duration::from_millis(10),
                        false => Duration::from_secs(3600),
                    };
                    let handle = engine().start(first);
                    let control = handle.control();
                    wait_for_bytes(&handle, 2 * HELD).await;
                    let on_disk = || control.resume_state().unwrap().downloaded();
                    while is_synced && on_disk() < 2 * HELD as u64 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }

                    disk.pull_out();
                    if is_paused {
                        handle.pause();
                        let ended = handle.wait().await;
                        assert!(matches!(ended, Ok(Outcome::Paused(_))), "{case}: {ended:?}");
                    } else {
                        gate.open();
                        let error = handle.wait().await.unwrap_err();
                        assert!(matches!(error, EngineError::Io(_)), "{case}: {error:?}");
                    }
                    let known = if is_synced { 2 * HELD as u64 } else { 0 };
                    assert_eq!(on_disk(), known, "{case}");

                    gate.open();
                    disk.connect();
                    let mut again = request(server.url(), &dest);
                    let part = disk.root().join("out.bin.part");
                    again.resume = control
                        .resume_state()
                        .filter(|state| state.is_in(&part).unwrap());
                    assert!(again.resume.is_some() || !is_synced, "{case}");
                    let log = || server.state.range_log.lock().unwrap().clone();
                    let before = log().len();
                    let ended = engine().start(again).wait().await.unwrap();
                    assert!(matches!(ended, Outcome::Completed { .. }), "{case}");
                    assert!(std::fs::read(&dest).unwrap() == *server.body, "{case}");
                    let from_zero =
                        |range: &String| range.starts_with("bytes=0-") && range != "bytes=0-0";
                    let is_anew = log()[before..].iter().any(from_zero);
                    assert_eq!(is_anew, !is_synced, "{case}");
                }
            }
        }
    }

    /// Looks at the disk itself, again and again while a download runs. What
    /// the state for a resume has said a moment before is on it, byte for
    /// byte. How much of what was only written is not, is printed.
    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn what_the_resume_state_says_is_on_the_disk_already() {
        const LOOKS: u64 = 6;
        for fs in ["APFS", "HFS+", "ExFAT", "MS-DOS FAT32"] {
            let disk = Disk::new("claimed", fs);
            let server = serve(ServerConfig::new(24 * MIB)).await;
            let mut slow = request(server.url(), &disk.root().join("out.bin"));
            slow.options.sync_every = Duration::from_millis(400);
            slow.options.limit.set_rate(12 * MIB as u64);
            let handle = engine().start(slow);
            let control = handle.control();
            let mut looks = Vec::new();
            for n in 1..=LOOKS {
                let next = 24 * MIB as u64 * n / (LOOKS + 1);
                wait_for_bytes(&handle, next as usize).await;
                let written = control.ranges().unwrap();
                let state = control.resume_state().unwrap();
                let then = disk.dir.0.join(format!("{n}.dmg"));
                std::fs::copy(disk.dir.0.join("disk.dmg"), &then).unwrap();
                looks.push((then, state, written));
            }
            handle.pause();
            handle.wait().await.unwrap();
            disk.detach();

            // Some of the file, and not only all or nothing of it.
            let is_midway = |state: &ResumeState| {
                let claimed = state.downloaded();
                0 < claimed && claimed < state.total
            };
            assert!(looks.iter().any(|(_, state, _)| is_midway(state)), "{fs}");
            for (then, state, written) in looks {
                disk.attach(&then);
                let part = std::fs::read(disk.root().join("out.bin.part")).unwrap_or_default();
                disk.detach();
                let wrong = |segments: &[Segment]| {
                    let place = |s: &Segment| s.start as usize..(s.start + s.downloaded) as usize;
                    let bytes = segments.iter().flat_map(place);
                    bytes
                        .filter(|n| part.get(*n) != Some(&server.body[*n]))
                        .count()
                };
                let written: Vec<Segment> = written.iter().map(|r| r.segment).collect();
                println!(
                    "{fs}: {} bytes said to be there; of those written, {} are not",
                    state.downloaded(),
                    wrong(&written),
                );
                assert_eq!(wrong(&state.segments), 0, "{fs}");
            }
        }
    }

    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn a_file_larger_than_a_small_disk_fails_at_once() {
        for (fs, _) in DISKS {
            let disk = Disk::new("small", fs);
            let server = serve(ServerConfig::new(60 * MIB)).await;
            let dest = disk.root().join("out.bin");

            let error = engine()
                .start(request(server.url(), &dest))
                .wait()
                .await
                .unwrap_err();

            let (needed, free) = numbers(&error);
            assert!(needed >= 60 * MIB as u64, "{fs}: {needed}");
            assert!(free <= 40 * MIB as u64, "{fs}: {free}");
            assert!(!disk.root().join("out.bin.part").exists(), "{fs}");
        }
    }

    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn a_resume_needs_room_only_for_the_rest() {
        for (fs, _) in DISKS {
            let disk = Disk::new("resume", fs);
            let server = serve(ServerConfig {
                chunk_delay: Duration::from_millis(2),
                ..ServerConfig::new(24 * MIB)
            })
            .await;
            let dest = disk.root().join("out.bin");
            let handle = engine().start(request(server.url(), &dest));
            wait_for_bytes(&handle, 16 * MIB).await;
            handle.pause();
            let Outcome::Paused(Some(state)) = handle.wait().await.unwrap() else {
                panic!("{fs}: expected a resumable pause");
            };
            let missing = state.total - state.downloaded();
            let resume = |state: &ResumeState| {
                let mut request = request(server.url(), &dest);
                request.resume = Some(state.clone());
                engine().start(request).wait()
            };

            // Room for the rest, but not for the whole file.
            disk.fill(missing + 9 * MIB as u64);
            assert!(free_space(&dest).unwrap() < state.total, "{fs}");
            let outcome = resume(&state).await.unwrap();

            assert!(matches!(outcome, Outcome::Completed { .. }), "{fs}");
            assert!(std::fs::read(&dest).unwrap() == *server.body, "{fs}");
        }
    }

    /// What was synced before it was full is kept. What came after that is
    /// not: the disk may have refused some of it in the sync that failed.
    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn a_disk_that_fills_up_meanwhile_ends_the_download_until_there_is_room() {
        for (fs, sparse) in DISKS {
            let disk = Disk::new("fills-up", fs);
            let server = serve(ServerConfig {
                chunk_delay: Duration::from_millis(20),
                ..ServerConfig::new(24 * MIB)
            })
            .await;
            let dest = disk.root().join("out.bin");
            let mut first = request(server.url(), &dest);
            first.options.sync_every = Duration::from_millis(100);
            let handle = engine().start(first);
            let control = handle.control();
            let on_disk = || control.resume_state().map_or(0, |state| state.downloaded());
            let deadline = Instant::now() + Duration::from_secs(120);
            while on_disk() < 2 * MIB as u64 {
                assert!(Instant::now() < deadline, "{fs}: never synced");
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            let synced = on_disk();
            let filling = tokio::task::spawn_blocking(move || {
                disk.fill(0);
                disk
            });
            let result = handle.wait().await;
            let disk = filling.await.unwrap();

            if !sparse && matches!(result, Ok(Outcome::Completed { .. })) {
                // The whole space was the download's from the start. What
                // can still fail on a full disk is giving the file its name.
                continue;
            }
            let (needed, _) = numbers(&result.unwrap_err());
            let state = control.resume_state().unwrap();
            assert!(state.downloaded() >= synced, "{fs}");
            assert!(needed > state.total - state.downloaded(), "{fs}");

            // Still full: it says so again and keeps what is there.
            let resume = || {
                let mut request = request(server.url(), &dest);
                request.resume = Some(state.clone());
                engine().start(request).wait()
            };
            let (needed, free) = numbers(&resume().await.unwrap_err());
            assert!(needed > free, "{fs}");
            std::fs::remove_file(disk.filler()).unwrap();
            resume().await.unwrap();
            assert!(std::fs::read(&dest).unwrap() == *server.body, "{fs}");
        }
    }

    /// Without ranges there is no resume, so what was written goes: it would
    /// only take up room on a disk that has none.
    #[tokio::test]
    #[ignore = "makes and mounts disk images"]
    async fn a_disk_that_fills_up_is_not_left_with_a_file_that_cannot_be_resumed() {
        for reserved in [false, true] {
            let disk = Disk::new("fills-up-single", "APFS");
            let server = serve(ServerConfig {
                ranges: false,
                chunk_delay: Duration::from_millis(5),
                ..ServerConfig::new(24 * MIB)
            })
            .await;
            let dest = disk.root().join("out.bin");
            let part = disk.root().join("out.bin.part");
            if reserved {
                allmedia_engine::reserve(&part).unwrap().keep();
            }
            let handle = engine().start(request(server.url(), &dest));
            wait_for_bytes(&handle, 2 * MIB).await;
            let filling = tokio::task::spawn_blocking(move || {
                disk.fill(0);
                disk
            });
            let error = handle.wait().await.unwrap_err();
            let _disk = filling.await.unwrap();

            numbers(&error);
            // A reservation holds. It may still have its bytes: a full APFS
            // disk refuses to shorten a file.
            assert_eq!(part.exists(), reserved);
        }
    }
}
