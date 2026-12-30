//! Failures that cost what was downloaded: the job must not say that there
//! is something to go on from. And the ones that only look like it.

#![allow(clippy::unwrap_used)]

mod support;

#[cfg(target_os = "macos")]
use std::{
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use std::{path::PathBuf, sync::atomic::Ordering};

#[cfg(target_os = "macos")]
use allmedia_core::CoreEvent;
use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreHandle, DiskProblem, FailureFacts, FailureKind, JobId,
    JobState, JobView,
};
use allmedia_extract::ExtractError;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

const SIZE: usize = 2048 * KIB;

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    server: Server,
    site: Site,
    core: CoreHandle,
}

impl Setup {
    async fn new(name: &str) -> Self {
        let server = serve(ServerConfig::new(SIZE)).await;
        let site = Site::new(|_| Err(ExtractError::NotFound));
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        // One for the picture and one for the sound, which share them.
        cfg.connections = Some(2);
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.extractors = site.registry();
        cfg.resume_on_start = false;
        let core = Core::spawn(cfg.clone()).await.unwrap();
        let setup = Self {
            dir,
            cfg,
            server,
            site,
            core,
        };
        setup.links_live();
        setup
    }

    fn downloads(&self) -> PathBuf {
        self.dir.join("downloads")
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.downloads())
    }

    /// As when its disk is pulled out: it is somewhere, with all that is in
    /// it.
    fn take_folder(&self) -> PathBuf {
        let away = self.dir.join("away");
        std::fs::rename(self.downloads(), &away).unwrap();
        away
    }

    /// The folder is taken away while the job runs, and then that is paused.
    /// Returns where the folder is, and how much the job had.
    async fn goes_away(&self, id: JobId) -> (PathBuf, u64) {
        let away = self.take_folder();
        // It can have noticed by itself, and failed before the pause.
        if self.core.pause(id).await.is_ok() {
            wait_for(&self.core, id, "pause", is(JobState::Paused)).await;
        }
        let had = job(&self.core, id).await.details.out_of_reach.unwrap();
        assert!(had > 0);
        (away, had)
    }

    /// In one step, because the download goes on writing.
    fn delete_folder(&self) {
        std::fs::remove_dir_all(self.take_folder()).unwrap();
    }

    /// From now on every link of [`Setup::half_way`] is refused, and the page
    /// has no others.
    fn links_die(&self) {
        self.site.set(|_| Err(ExtractError::NotFound));
        *self.server.state.valid_path.lock().unwrap() = "/gone".into();
        self.server.expire("/v.mp4");
        self.server.expire("/a.m4a");
        self.server.cut_connections();
    }

    fn links_live(&self) {
        *self.server.state.valid_path.lock().unwrap() = "/file.bin".into();
        let video = padded(fixture("h264.mp4"), 4 * SIZE);
        self.server.add_body("/v.mp4", video, "\"v\"");
        self.server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
        let pair = vec![
            h264("v", 1080, self.server.url_for("/v.mp4")),
            aac("a", self.server.url_for("/a.m4a")),
        ];
        self.site.set(move |url| page(url, "Sunset", pair.clone()));
    }

    /// A download of `path` that has some of it and gets no further.
    async fn half_way(&self, path: &str) -> JobId {
        hold_back(&self.server);
        let link = self.server.url_for(path);
        let id = self.core.add(AddRequest::new(link)).await.unwrap();
        // The sound is there in no time, and must be finished: a folder that
        // goes while it still gets its name ends the download.
        let sound = fixture("aac.m4a").len() as u64;
        if path != "/file.bin" {
            let part = self.downloads().join(format!(".amd-{id}/part-1.media"));
            let is_whole = || std::fs::metadata(&part).is_ok_and(|file| file.len() == sound);
            wait_for(&self.core, id, "the sound", |_| is_whole()).await;
        }
        wait_for(&self.core, id, "some of it", |j| j.downloaded > sound).await;
        id
    }

    async fn pauses(&self, id: JobId) -> JobView {
        self.core.pause(id).await.unwrap();
        let paused = wait_for(&self.core, id, "pause", is(JobState::Paused)).await;
        assert!(paused.downloaded > 0);
        paused
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    /// The job has failed and has nothing, also after a restart, and leaves
    /// nothing behind.
    async fn has_nothing(&mut self, id: JobId, kind: FailureKind) {
        expect_failure(&self.core, id, kind).await;
        for _ in 0..2 {
            let failed = job(&self.core, id).await;
            assert_eq!(failed.details.failure, Some(kind));
            assert_eq!(failed.downloaded, 0, "{failed:?}");
            assert_eq!(failed.details.out_of_reach, None);
            assert_eq!(self.files(), [""; 0]);
            self.restart().await;
        }
    }

    /// The job has stopped, and its folder was not there. Nobody can tell
    /// whether it was deleted: so the job has nothing, and says how much it
    /// had.
    async fn is_out_of_reach(&mut self, id: JobId) {
        for _ in 0..2 {
            let stopped = job(&self.core, id).await;
            assert_eq!(stopped.downloaded, 0, "{stopped:?}");
            assert!(stopped.details.out_of_reach > Some(0), "{stopped:?}");
            assert_eq!(self.files(), [""; 0]);
            self.restart().await;
        }
    }

    /// The job doesn't start over in place of what it has somewhere: it makes
    /// no folder, writes nothing in one that is there, and still says how much
    /// it `had`.
    async fn stays_away(&self, id: JobId, had: u64) {
        let was_there = self.downloads().exists();
        assert!(self.core.waits_for_folder(id).await.unwrap());
        self.core.resume(id).await.unwrap();
        let reason = expect_failure(&self.core, id, FailureKind::Disk).await;
        let failed = job(&self.core, id).await;
        assert_eq!(failed.details.facts.disk, Some(DiskProblem::Away));
        let words = format!("the folder {} is gone", self.downloads().display());
        assert!(reason.contains(&words), "{reason}");
        assert_eq!(failed.downloaded, 0);
        assert_eq!(failed.details.out_of_reach, Some(had));
        assert!(failed.details.keeps_folder);
        assert_eq!(self.files(), [""; 0]);
        assert_eq!(self.downloads().exists(), was_there);
    }

    /// Nor does it after a restart, or with another folder in the place. What
    /// is removed and added again has nothing to lose.
    async fn starts_over_when_added_again(&mut self, id: JobId, path: &str) -> Vec<u8> {
        let had = job(&self.core, id).await.details.out_of_reach.unwrap();
        self.stays_away(id, had).await;
        self.restart().await;
        std::fs::create_dir_all(self.downloads()).unwrap();
        self.stays_away(id, had).await;
        self.core.remove(id, true).await.unwrap();
        let link = AddRequest::new(self.server.url_for(path));
        let id = self.core.add(link).await.unwrap();
        self.is_done(id).await
    }

    async fn completes(&self, id: JobId) -> Vec<u8> {
        assert!(!self.core.waits_for_folder(id).await.unwrap());
        self.core.resume(id).await.unwrap();
        self.is_done(id).await
    }

    async fn is_done(&self, id: JobId) -> Vec<u8> {
        let done = wait_for(&self.core, id, "completion", is(JobState::Completed)).await;
        std::fs::read(done.dest.unwrap()).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_changed_on_the_server() {
    let mut s = Setup::new("lost-changed").await;
    let id = s.half_way("/file.bin").await;
    let new = s.server.replace_file(SIZE, "\"v2\"");
    let_through(&s.server);
    s.has_nothing(id, FailureKind::FileChanged).await;
    assert!(s.completes(id).await == *new);
    assert_eq!(s.files(), ["file.bin"]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_was_deleted() {
    let mut s = Setup::new("lost-folder").await;
    let id = s.half_way("/file.bin").await;
    s.delete_folder();
    let_through(&s.server);
    expect_failure(&s.core, id, FailureKind::Disk).await;
    s.is_out_of_reach(id).await;
    let made = s.starts_over_when_added_again(id, "/file.bin").await;
    assert!(made == *s.server.body);
    assert_eq!(s.files(), ["file.bin"]);
    s.core.shutdown().await.unwrap();
}

/// The system lets a download write to a file that is deleted, so one that
/// ends early does not hear of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_was_deleted_before_a_download_stopped_for_another_reason() {
    for path in ["/file.bin", "/watch/1"] {
        for by_pause in [false, true] {
            let mut s = Setup::new("lost-folder-early").await;
            let id = s.half_way(path).await;
            s.delete_folder();
            // It can have noticed by itself, and failed before the pause.
            if by_pause && s.core.pause(id).await.is_ok() {
                wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
            } else {
                s.links_die();
                wait_for_failure(&s.core, id).await;
            }
            s.is_out_of_reach(id).await;
            s.links_live();
            let_through(&s.server);
            let made = s.starts_over_when_added_again(id, path).await;
            if path == "/file.bin" {
                assert!(made == *s.server.body);
            } else {
                assert_eq!(movie(&made), joined());
            }
            assert_eq!(s.files().len(), 1, "{:?}", s.files());
            s.core.shutdown().await.unwrap();
        }
    }
}

/// A disk that is pulled out while a download runs, and connected again.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_goes_away_in_the_middle_of_a_download_and_comes_back() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum End {
        /// It gets everything, and has no place to put it.
        Whole,
        Pause,
        DeadLink,
        /// The app is quit.
        Shutdown,
        /// The folder is back before the download has noticed.
        None,
    }
    for path in ["/file.bin", "/watch/1"] {
        for end in [
            End::Whole,
            End::Pause,
            End::DeadLink,
            End::Shutdown,
            End::None,
        ] {
            let case = format!("{path}, {end:?}");
            let mut s = Setup::new("lost-comes-back").await;
            let id = s.half_way(path).await;
            let away = s.take_folder();
            match end {
                End::Whole => {
                    let_through(&s.server);
                    expect_failure(&s.core, id, FailureKind::Disk).await;
                }
                End::Pause => {
                    s.core.pause(id).await.unwrap();
                    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
                }
                End::DeadLink => {
                    s.links_die();
                    wait_for_failure(&s.core, id).await;
                    s.links_live();
                }
                End::Shutdown => s.restart().await,
                End::None => {}
            }
            if end != End::None {
                s.is_out_of_reach(id).await;
            }
            std::fs::rename(&away, s.downloads()).unwrap();
            let_through(&s.server);

            let from = s.server.state.range_log.lock().unwrap().len();
            let made = if end == End::None {
                s.is_done(id).await
            } else {
                s.completes(id).await
            };
            if path == "/file.bin" {
                assert!(made == *s.server.body, "{case}");
                assert_eq!(s.files(), ["file.bin"], "{case}");
                let asked = ranges_since(&s.server, from);
                assert!(
                    asked.iter().all(|r| range_start(r) > 0),
                    "{case}: {asked:?}"
                );
            } else {
                assert_eq!(movie(&made), joined(), "{case}");
                assert_eq!(s.files(), ["Sunset.mp4"], "{case}");
            }
            assert_eq!(job(&s.core, id).await.details.out_of_reach, None);
            s.core.shutdown().await.unwrap();
        }
    }
}

/// The server sends its file only as a whole, so none of it is of use to a
/// second try. The partial file is there all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_comes_back_with_a_file_of_no_use_has_no_second_one() {
    let mut s = Setup::new("lost-back-useless").await;
    s.server.state.ranges.store(false, Ordering::SeqCst);
    let gate = s.server.hold("/file.bin", 300 * KIB as u64);
    let id = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
    gate.holds(1).await;
    let part = s.downloads().join("file.bin.amdpart");
    let has_some = || std::fs::metadata(&part).is_ok_and(|file| file.len() > 0);
    wait_for(&s.core, id, "some of it", |_| has_some()).await;
    let away = s.take_folder();
    gate.open();
    expect_failure(&s.core, id, FailureKind::Disk).await;
    s.links_die();
    for _ in 0..2 {
        let failed = job(&s.core, id).await;
        assert_eq!(failed.downloaded, 0, "{failed:?}");
        assert_eq!(failed.details.out_of_reach, Some(0), "{failed:?}");
        s.restart().await;
        // A try that doesn't get to the folder, and another folder by then.
        std::fs::create_dir_all(s.downloads()).unwrap();
        s.core.resume(id).await.unwrap();
        wait_for_failure(&s.core, id).await;
    }
    std::fs::remove_dir(s.downloads()).unwrap();
    std::fs::rename(&away, s.downloads()).unwrap();
    s.links_live();
    assert!(s.completes(id).await == *s.server.body);
    assert_eq!(s.files(), ["file.bin"]);
    assert_eq!(job(&s.core, id).await.details.out_of_reach, None);
    s.core.shutdown().await.unwrap();
}

/// The same, and the page or the server has something else by then.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_comes_back_with_a_file_that_is_no_use_any_more() {
    let s = Setup::new("lost-back-changed").await;
    let id = s.half_way("/file.bin").await;
    let away = s.take_folder();
    let_through(&s.server);
    expect_failure(&s.core, id, FailureKind::Disk).await;
    std::fs::rename(&away, s.downloads()).unwrap();
    let new = s.server.replace_file(SIZE, "\"v2\"");
    assert!(s.completes(id).await == *new);
    assert_eq!(s.files(), ["file.bin"]);
    s.core.shutdown().await.unwrap();
}

/// Deleted while it is paused, or on a disk that is not connected: nobody can
/// tell which. So no progress is claimed, nothing is thrown away, and the job
/// says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_away_costs_nothing_when_it_comes_back() {
    for path in ["/file.bin", "/watch/1"] {
        let mut s = Setup::new("lost-away").await;
        let id = s.half_way(path).await;
        let had = s.pauses(id).await.downloaded;
        let_through(&s.server);
        let away = s.take_folder();

        // The link is dead, or something else is in the folder's place.
        for is_dead in [true, false] {
            if is_dead {
                s.links_die();
            } else {
                s.links_live();
                std::fs::write(s.downloads(), "in the way").unwrap();
            }
            s.core.resume(id).await.unwrap();
            let (failed, reason) = wait_for_failure(&s.core, id).await;
            assert_eq!(failed.downloaded, 0, "{path}: {reason}");
            assert_eq!(failed.details.out_of_reach, Some(had), "{path}");
            s.restart().await;
            assert_eq!(job(&s.core, id).await, failed);
        }

        std::fs::remove_file(s.downloads()).unwrap();
        std::fs::rename(&away, s.downloads()).unwrap();
        s.links_die();
        s.core.resume(id).await.unwrap();
        let (failed, _) = wait_for_failure(&s.core, id).await;
        assert_eq!(failed.downloaded, had, "{path}");
        assert_eq!(failed.details.out_of_reach, None);
        s.links_live();
        s.completes(id).await;
        assert_eq!(job(&s.core, id).await.details.out_of_reach, None);
        assert_eq!(s.files().len(), 1, "{:?}", s.files());
        s.core.shutdown().await.unwrap();
    }
}

/// Until its folder is back no try makes one in the place, or uses the one that
/// is there: the half of a file would stay where it is for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_never_starts_over_beside_the_folder_it_is_in() {
    for path in ["/file.bin", "/watch/1"] {
        let mut s = Setup::new("lost-beside").await;
        let id = s.half_way(path).await;
        let (away, had) = s.goes_away(id).await;
        let_through(&s.server);
        s.stays_away(id, had).await;
        s.restart().await;
        std::fs::create_dir_all(s.downloads()).unwrap();
        for _ in 0..2 {
            s.stays_away(id, had).await;
        }
        // Other downloads are free to use it.
        let link = AddRequest::new(s.server.url_for("/v.mp4"));
        let other = s.core.add(link).await.unwrap();
        s.is_done(other).await;
        assert!(!s.core.waits_for_folder(other).await.unwrap());

        std::fs::remove_dir_all(s.downloads()).unwrap();
        std::fs::rename(&away, s.downloads()).unwrap();
        let from = s.server.state.range_log.lock().unwrap().len();
        s.completes(id).await;
        let asked = ranges_since(&s.server, from);
        let goes_on = asked.iter().any(|r| range_start(r) > 0);
        assert!(goes_on, "{path}: {asked:?}");
        assert_eq!(s.files().len(), 1, "{path}: {:?}", s.files());
        s.core.shutdown().await.unwrap();
    }
}

/// Another download begins in the folder that is there while the disk is not.
/// When the disk is back, what that one has is out of sight for good: so it
/// starts over, and nobody is told to look for its folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_in_the_place_of_a_folder_that_is_away_starts_over() {
    for ends_by_itself in [true, false] {
        let mut s = Setup::new("lost-stand-in").await;
        let id = s.half_way("/file.bin").await;
        let (away, had) = s.goes_away(id).await;

        let sound = fixture("aac.m4a").len() as u64;
        let link = AddRequest::new(s.server.url_for("/v.mp4"));
        let other = s.core.add(link).await.unwrap();
        wait_for(&s.core, other, "some of it", |j| j.downloaded > sound).await;
        let its_own = s.dir.join("its-own");
        let connect = || {
            std::fs::rename(s.downloads(), &its_own).unwrap();
            std::fs::rename(&away, s.downloads()).unwrap();
        };
        if ends_by_itself {
            connect();
            s.links_die();
            wait_for_failure(&s.core, other).await;
        } else {
            s.pauses(other).await;
            let_through(&s.server);
            s.core.resume(id).await.unwrap();
            expect_failure(&s.core, id, FailureKind::Disk).await;
            assert_eq!(job(&s.core, id).await.details.out_of_reach, Some(had));
            connect();
        }
        s.links_live();
        let_through(&s.server);
        s.restart().await;
        s.completes(other).await;
        assert!(s.completes(id).await == *s.server.body);
        assert_eq!(s.files(), ["file.bin", "v.mp4"]);
        s.core.shutdown().await.unwrap();
    }
}

/// Its folder is there, and what it had is not: somebody has deleted that, or
/// the disk has lost it when it was pulled out. There is nothing to wait for.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_comes_back_without_the_file_is_a_new_start() {
    for path in ["/file.bin", "/watch/1"] {
        let s = Setup::new("lost-back-empty").await;
        let id = s.half_way(path).await;
        let (away, had) = s.goes_away(id).await;
        let_through(&s.server);
        s.stays_away(id, had).await;
        for name in files_in(&away) {
            let gone = away.join(name);
            let _ = std::fs::remove_file(&gone);
            let _ = std::fs::remove_dir_all(&gone);
        }
        std::fs::rename(&away, s.downloads()).unwrap();
        s.completes(id).await;
        assert_eq!(s.files().len(), 1, "{:?}", s.files());
        s.core.shutdown().await.unwrap();
    }
}

/// Another download has made the folder again, or its disk has one also when
/// it is not connected. A try that ends before it gets there has not found out
/// more than the last.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_away_does_not_come_back_as_an_empty_one() {
    for path in ["/file.bin", "/watch/1"] {
        let mut s = Setup::new("lost-empty-instead").await;
        let id = s.half_way(path).await;
        let had = s.pauses(id).await.downloaded;
        let_through(&s.server);
        let away = s.take_folder();
        s.links_die();
        for _ in 0..2 {
            s.core.resume(id).await.unwrap();
            wait_for_failure(&s.core, id).await;
            s.is_out_of_reach(id).await;
            std::fs::create_dir_all(s.downloads()).unwrap();
        }
        std::fs::remove_dir(s.downloads()).unwrap();
        std::fs::rename(&away, s.downloads()).unwrap();
        s.core.resume(id).await.unwrap();
        let (failed, _) = wait_for_failure(&s.core, id).await;
        assert_eq!(failed.downloaded, had, "{path}");
        assert_eq!(failed.details.out_of_reach, None);
        s.links_live();
        s.completes(id).await;
        assert_eq!(s.files().len(), 1, "{:?}", s.files());
        s.core.shutdown().await.unwrap();
    }
}

/// As with a disk that is not connected: its folder is not there, and nobody
/// but the system may make one in that place.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_folder_that_cannot_be_made_is_missing_and_not_forbidden() {
    use std::os::unix::fs::PermissionsExt;

    let s = Setup::new("lost-disk").await;
    let disks = s.dir.join("disks");
    let folder = disks.join("mine/downloads");
    std::fs::create_dir_all(&folder).unwrap();
    let allow = |path: &std::path::Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let add = async || {
        let request = AddRequest {
            dir: Some(folder.clone()),
            ..AddRequest::new(s.server.url())
        };
        s.core.add(request).await.unwrap()
    };
    let problem = async |id| {
        expect_failure(&s.core, id, FailureKind::Disk).await;
        job(&s.core, id).await.details.facts.disk
    };

    hold_back(&s.server);
    let id = add().await;
    wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
    let had = s.pauses(id).await.downloaded;
    let_through(&s.server);
    let away = s.dir.join("away");
    std::fs::rename(disks.join("mine"), &away).unwrap();
    allow(&disks, 0o555);
    s.core.resume(id).await.unwrap();
    assert_eq!(problem(id).await, Some(DiskProblem::MissingFolder));
    assert_eq!(job(&s.core, id).await.details.out_of_reach, Some(had));
    let new = add().await;
    assert_eq!(problem(new).await, Some(DiskProblem::MissingFolder));

    // It is back, and closed to the app: itself, or the way to it.
    allow(&disks, 0o755);
    std::fs::rename(&away, disks.join("mine")).unwrap();
    for closed in [&folder, &disks] {
        allow(closed, 0o000);
        s.core.resume(new).await.unwrap();
        let problem = problem(new).await;
        allow(closed, 0o755);
        assert_eq!(problem, Some(DiskProblem::NoPermission), "{closed:?}");
    }
    assert!(s.completes(id).await == *s.server.body);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_that_was_replaced_is_somebody_elses() {
    let s = Setup::new("lost-replaced").await;
    let id = s.half_way("/file.bin").await;
    let part = s.downloads().join("file.bin.amdpart");
    std::fs::remove_file(&part).unwrap();
    std::fs::write(&part, "theirs").unwrap();
    let_through(&s.server);
    expect_failure(&s.core, id, FailureKind::Disk).await;
    assert_eq!(job(&s.core, id).await.downloaded, 0);
    assert_eq!(std::fs::read(&part).unwrap(), b"theirs");
    // It has the name now, and the job gets another.
    assert!(s.completes(id).await == *s.server.body);
    assert_eq!(s.files(), ["file (1).bin", "file.bin.amdpart"]);
    s.core.remove(id, true).await.unwrap();
    assert_eq!(std::fs::read(&part).unwrap(), b"theirs");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_for_a_download_made_of_parts() {
    let mut s = Setup::new("lost-parts-changed").await;
    let id = s.half_way("/watch/1").await;
    let new = padded(fixture("h264.mp4"), 3 * SIZE);
    s.server.expire("/v.mp4");
    s.server.add_body("/v.mp4", new, "\"v2\"");
    let_through(&s.server);
    s.has_nothing(id, FailureKind::FileChanged).await;
    assert_eq!(movie(&s.completes(id).await), joined());
    s.core.shutdown().await.unwrap();

    let mut s = Setup::new("lost-parts-folder").await;
    let id = s.half_way("/watch/1").await;
    s.delete_folder();
    let_through(&s.server);
    expect_failure(&s.core, id, FailureKind::Disk).await;
    s.is_out_of_reach(id).await;
    let made = s.starts_over_when_added_again(id, "/watch/1").await;
    assert_eq!(movie(&made), joined());
    s.core.shutdown().await.unwrap();
}

/// The server says that its file is larger than any disk.
#[tokio::test(flavor = "multi_thread")]
async fn a_disk_without_room_says_how_much_is_missing() {
    let mut s = Setup::new("lost-no-room").await;
    let huge = 1 << 50;
    s.server.state.announced_len.store(huge, Ordering::SeqCst);
    let link = AddRequest::new(s.server.url());
    let id = s.core.add(link).await.unwrap();
    let reason = expect_failure(&s.core, id, FailureKind::Disk).await;
    let words = "not enough space on the disk: 1.1 PB needed";
    assert!(reason.starts_with(words), "{reason}");
    for _ in 0..2 {
        let Some(DiskProblem::Full { room: Some(full) }) =
            job(&s.core, id).await.details.facts.disk
        else {
            panic!("no numbers");
        };
        assert!(full.needed >= huge && full.free > 0 && full.free < huge);
        assert_eq!(full.missing(), full.needed - full.free);
        assert_eq!(s.files(), [""; 0]);
        s.restart().await;
    }
    // Nor does a server that sends the file only as a whole.
    s.server.state.ranges.store(false, Ordering::SeqCst);
    s.core.resume(id).await.unwrap();
    expect_failure(&s.core, id, FailureKind::Disk).await;
    assert_eq!(s.files(), [""; 0]);
    s.server.state.ranges.store(true, Ordering::SeqCst);
    // With room again it is history.
    s.server.state.announced_len.store(0, Ordering::SeqCst);
    assert!(s.completes(id).await == *s.server.body);
    let facts = job(&s.core, id).await.details.facts;
    assert_eq!(facts, FailureFacts::default());
    s.core.shutdown().await.unwrap();
}

/// A disk can get full in the middle, when nobody has counted.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_still_to_be_written_counts_what_the_parts_become() {
    for (path, times) in [("/file.bin", 1), ("/watch/1", 2)] {
        let mut s = Setup::new("lost-to-write").await;
        let id = s.half_way(path).await;
        s.pauses(id).await;
        for _ in 0..2 {
            let paused = job(&s.core, id).await;
            let all = times * paused.total.unwrap();
            let to_write = paused.details.to_write;
            assert_eq!(to_write, Some(all - paused.downloaded), "{path}");
            assert!(!paused.details.total_is_estimate, "{path}");
            s.restart().await;
        }
        let_through(&s.server);
        s.completes(id).await;
        assert_eq!(job(&s.core, id).await.details.to_write, None);
        s.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_for_another_reason_tells_what_is_really_there() {
    for (path, left) in [("/file.bin", "file.bin.amdpart"), ("/watch/1", ".amd-")] {
        let s = Setup::new("lost-meanwhile").await;
        let id = s.half_way(path).await;
        let had = s.pauses(id).await.downloaded;
        let_through(&s.server);
        s.links_die();

        // The link is dead, and the data is there.
        let fails = async || {
            s.core.resume(id).await.unwrap();
            wait_for_failure(&s.core, id).await.0.downloaded
        };
        assert_eq!(fails().await, had, "{path}");
        // The folder is there, and the data is not.
        for name in s.files() {
            assert!(name.starts_with(left), "{name}");
            let gone = s.downloads().join(name);
            let _ = std::fs::remove_file(&gone);
            let _ = std::fs::remove_dir_all(&gone);
        }
        assert_eq!(fails().await, 0, "{path}");
        assert!(!s.files().iter().any(|name| name.ends_with(".amdpart")));
        s.core.shutdown().await.unwrap();
    }
}

/// Disk images are made with `hdiutil`, which needs no special rights.
#[cfg(target_os = "macos")]
fn hdiutil(args: &[&str], paths: &[&Path]) -> bool {
    let mut command = Command::new("hdiutil");
    let quiet = command.args(args).args(paths);
    let quiet = quiet.stdout(Stdio::null()).stderr(Stdio::null());
    quiet.status().unwrap().success()
}

#[cfg(target_os = "macos")]
fn make_disk(image: &Path, fs: &str) {
    let create = ["create", "-size", "40m", "-fs", fs, "-volname", "AMD-TEST"];
    assert!(hdiutil(&create, &[image]), "{fs}");
}

/// The disk of an image, connected at a folder. It goes away again when this
/// is dropped, also when the test fails; the folder stays.
#[cfg(target_os = "macos")]
struct Mounted(PathBuf);

#[cfg(target_os = "macos")]
impl Mounted {
    fn new(image: &Path, at: &Path) -> Self {
        std::fs::create_dir_all(at).unwrap();
        let args = ["attach", "-nobrowse", "-mountpoint"];
        assert!(hdiutil(&args, &[at, image]));
        Self(at.to_owned())
    }
}

#[cfg(target_os = "macos")]
impl Drop for Mounted {
    fn drop(&mut self) {
        hdiutil(&["detach", "-force"], &[&self.0]);
    }
}

/// A disk that is connected at the very folder of the downloads. When it is
/// pulled out the folder is there still, and is that of another disk.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes and mounts disk images"]
async fn a_disk_that_goes_away_under_its_folder_costs_nothing() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum End {
        /// Before the disk goes.
        Paused,
        /// After it.
        Pause,
        Failure,
    }
    for path in ["/file.bin", "/watch/1"] {
        for end in [End::Paused, End::Pause, End::Failure] {
            let case = format!("{path}, {end:?}");
            let mut s = Setup::new("lost-under-folder").await;
            let image = s.dir.join("disk.dmg");
            make_disk(&image, "APFS");
            let mounted = Mounted::new(&image, &s.downloads());
            let id = s.half_way(path).await;
            if end == End::Paused {
                let had = s.pauses(id).await.downloaded;
                drop(mounted);
                // Nobody has found out yet.
                assert_eq!(job(&s.core, id).await.downloaded, had, "{case}");
                let_through(&s.server);
                s.stays_away(id, had).await;
            } else if end == End::Pause {
                // It goes on, and neither writes nor saves anything until it
                // is told to stop. So it can't notice by itself before that.
                s.pauses(id).await;
                s.cfg.save_interval = Duration::from_secs(3600);
                s.restart().await;
                let_through(&s.server);
                let file = if path == "/file.bin" { path } else { "/v.mp4" };
                let gate = s.server.hold(file, 0);
                s.core.resume(id).await.unwrap();
                gate.holds(1).await;
                drop(mounted);
                s.core.pause(id).await.unwrap();
                wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
                gate.open();
            } else {
                drop(mounted);
                let_through(&s.server);
                expect_failure(&s.core, id, FailureKind::Disk).await;
            }
            s.is_out_of_reach(id).await;

            // The page can't be read: nothing new about the disk.
            s.links_die();
            s.core.resume(id).await.unwrap();
            wait_for_failure(&s.core, id).await;
            s.is_out_of_reach(id).await;
            s.links_live();
            // The folder that the disk has left can be written to.
            let had = job(&s.core, id).await.details.out_of_reach.unwrap();
            s.stays_away(id, had).await;

            let _mounted = Mounted::new(&image, &s.downloads());
            let from = s.server.state.range_log.lock().unwrap().len();
            let made = s.completes(id).await;
            if path == "/file.bin" {
                assert!(made == *s.server.body, "{case}");
                let asked = ranges_since(&s.server, from);
                let goes_on = asked.iter().all(|r| range_start(r) > 0);
                assert!(goes_on, "{case}: {asked:?}");
            } else {
                assert_eq!(movie(&made), joined(), "{case}");
            }
            let files = s.files();
            let own: Vec<_> = files
                .iter()
                .filter(|name| !name.starts_with(".f"))
                .collect();
            assert_eq!(own.len(), 1, "{case}: {files:?}");
            s.core.shutdown().await.unwrap();
        }
    }
}

/// The server sends its file only as a whole, so nothing was saved, and the
/// partial file is on the disk all the same. No second one is made beside it.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes and mounts disk images"]
async fn a_disk_that_goes_away_with_a_file_of_no_use_is_waited_for() {
    let mut s = Setup::new("lost-under-useless").await;
    let image = s.dir.join("disk.dmg");
    make_disk(&image, "APFS");
    let mounted = Mounted::new(&image, &s.downloads());
    s.server.state.ranges.store(false, Ordering::SeqCst);
    let gate = s.server.hold("/file.bin", 300 * KIB as u64);
    let id = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
    gate.holds(1).await;
    let part = s.downloads().join("file.bin.amdpart");
    let has_some = || std::fs::metadata(&part).is_ok_and(|file| file.len() > 0);
    wait_for(&s.core, id, "some of it", |_| has_some()).await;
    drop(mounted);
    gate.open();
    expect_failure(&s.core, id, FailureKind::Disk).await;
    for _ in 0..2 {
        s.stays_away(id, 0).await;
        s.restart().await;
    }

    let _mounted = Mounted::new(&image, &s.downloads());
    assert!(s.completes(id).await == *s.server.body);
    let files = s.files();
    let own: Vec<_> = files.iter().filter(|name| !name.starts_with('.')).collect();
    assert_eq!(own, ["file.bin"], "{files:?}");
    s.core.shutdown().await.unwrap();
}

/// A disk that is pulled out loses what the system had not brought to it yet,
/// and has the file in its full length all the same.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes and mounts disk images"]
async fn a_real_disk_that_is_pulled_out_leaves_no_holes() {
    const LEN: usize = 24 * 1024 * KIB;
    const HELD: u64 = 6 * 1024 * KIB as u64;

    for fs in ["MS-DOS FAT32", "ExFAT", "APFS"] {
        // Synced all the time, or not once before the disk goes.
        for every in [Duration::from_millis(50), Duration::from_secs(3600)] {
            let case = format!("{fs}, {every:?}");
            let mut s = Setup::new("lost-pulled-out").await;
            s.core.shutdown().await.unwrap();
            let [image, then, disk] = ["disk.dmg", "then.dmg", "disk"].map(|n| s.dir.join(n));
            make_disk(&image, fs);
            let mounted = Mounted::new(&image, &disk);
            s.cfg.download_dir = disk.join("downloads");
            s.cfg.connections = Some(2);
            s.cfg.save_interval = every;
            s.core = Core::spawn(s.cfg.clone()).await.unwrap();

            let body = s.server.replace_file(LEN, "\"v1\"");
            let gate = s.server.hold("/file.bin", HELD);
            // The job itself says only what was saved.
            let mut events = s.core.subscribe();
            let id = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
            let has_both = |event| matches!(event, CoreEvent::Progress(jobs) if jobs[0].downloaded >= 2 * HELD);
            let both = async { while !has_both(events.recv().await.unwrap()) {} };
            tokio::time::timeout(LONGEST_WAIT, both).await.unwrap();
            if every < Duration::from_secs(1) {
                // Or a sync could come between the copy and the end, and the
                // job would know of more than the copy has.
                let is_saved = |j: &JobView| j.downloaded >= 2 * HELD;
                wait_for(&s.core, id, "all of it synced", is_saved).await;
            }
            std::fs::copy(&image, &then).unwrap();
            drop(mounted);
            // It notices by itself that the disk is gone, or is told to stop
            // before that.
            let _ = s.core.pause(id).await;
            let has_stopped =
                |j: &JobView| matches!(j.state, JobState::Paused | JobState::Failed { .. });
            wait_for(&s.core, id, "its end", has_stopped).await;
            s.restart().await;

            let _mounted = Mounted::new(&then, &disk);
            gate.open();
            assert!(s.completes(id).await == *body, "{case}");
            s.core.shutdown().await.unwrap();
        }
    }
}
