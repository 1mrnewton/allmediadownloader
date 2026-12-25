//! Failures that cost what was downloaded: the job must not say that there
//! is something to go on from. And the ones that only look like it.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, sync::atomic::Ordering};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreHandle, FailureKind, JobId, JobState, JobView,
};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

const SIZE: usize = 2048 * KIB;

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    server: Server,
    core: CoreHandle,
}

impl Setup {
    async fn new(name: &str) -> Self {
        let server = serve(ServerConfig::new(SIZE)).await;
        server.add_body("/v.mp4", padded(fixture("h264.mp4"), 4 * SIZE), "\"v\"");
        server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
        let pair = vec![
            h264("v", 1080, server.url_for("/v.mp4")),
            aac("a", server.url_for("/a.m4a")),
        ];
        let site = Site::new(move |url| page(url, "Sunset", pair.clone()));
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = 1;
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.extractors = site.registry();
        cfg.resume_on_start = false;
        let core = Core::spawn(cfg.clone()).await.unwrap();
        Self {
            dir,
            cfg,
            server,
            core,
        }
    }

    fn downloads(&self) -> PathBuf {
        self.dir.join("downloads")
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.downloads())
    }

    /// In one step, because the download goes on writing.
    fn delete_folder(&self) {
        let deleted = self.dir.join("deleted");
        std::fs::rename(self.downloads(), &deleted).unwrap();
        std::fs::remove_dir_all(deleted).unwrap();
    }

    /// A download of `path` that has some of it and gets no further.
    async fn half_way(&self, path: &str) -> JobId {
        hold_back(&self.server);
        let link = self.server.url_for(path);
        let id = self.core.add(AddRequest::new(link)).await.unwrap();
        // More than the sound, which is there in no time.
        let sound = fixture("aac.m4a").len() as u64;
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
            assert_eq!(self.files(), [""; 0]);
            self.restart().await;
        }
    }

    async fn completes(&self, id: JobId) -> Vec<u8> {
        self.core.resume(id).await.unwrap();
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
    s.has_nothing(id, FailureKind::Disk).await;
    assert!(s.completes(id).await == *s.server.body);
    assert_eq!(s.files(), ["file.bin"]);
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
    s.has_nothing(id, FailureKind::Disk).await;
    assert_eq!(movie(&s.completes(id).await), joined());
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
        let full = job(&s.core, id).await.details.disk_full.unwrap();
        assert!(full.needed >= huge && full.free > 0 && full.free < huge);
        assert_eq!(full.missing(), full.needed - full.free);
        assert_eq!(s.files(), [""; 0]);
        s.restart().await;
    }
    // With room again it is history.
    s.server.state.announced_len.store(0, Ordering::SeqCst);
    assert!(s.completes(id).await == *s.server.body);
    assert_eq!(job(&s.core, id).await.details.disk_full, None);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_for_another_reason_tells_what_is_really_there() {
    for (path, left) in [("/file.bin", "file.bin.amdpart"), ("/watch/1", ".amd-")] {
        let s = Setup::new("lost-meanwhile").await;
        let id = s.half_way(path).await;
        let had = s.pauses(id).await.downloaded;
        let_through(&s.server);
        *s.server.state.valid_path.lock().unwrap() = "/gone".into();
        s.server.expire("/v.mp4");
        s.server.expire("/a.m4a");

        // The link is dead, and the data is there.
        let fails = async || {
            s.core.resume(id).await.unwrap();
            wait_for_failure(&s.core, id).await.0.downloaded
        };
        assert_eq!(fails().await, had, "{path}");
        // The whole folder is away: that can be a disk that is not
        // connected, so this costs nothing.
        let away = s.dir.join("away");
        if path == "/file.bin" {
            std::fs::rename(s.downloads(), &away).unwrap();
            assert_eq!(fails().await, had, "{path}");
            let _ = std::fs::remove_dir(s.downloads());
            std::fs::rename(&away, s.downloads()).unwrap();
        }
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
