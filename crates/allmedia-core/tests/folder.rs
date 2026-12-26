//! Another folder for a job that has not begun, and none for one that has.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, sync::Arc};

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, FailureKind,
    JobId, JobState, JobView,
};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};

struct Setup {
    server: Server,
    /// What `/watch/1` has: a video and its sound.
    video: Arc<Vec<u8>>,
    cfg: CoreConfig,
    core: CoreHandle,
    dir: TestDir,
}

/// A core with a site that has a page and a list, which runs one download at
/// a time.
async fn setup(name: &str) -> Setup {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let video = server.add_file("/360.mp4", 100 * KIB, "\"small\"");
    let link_to = server.url_for("/360.mp4");
    let site = Site::new(move |url| {
        if url.path() == "/watch/list" {
            let items = vec![link(&link_to), link(&link_to)];
            return list(url, Some("Two"), items);
        }
        page(url, "Clip", vec![mp4("360", 360, link_to.clone())])
    });
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.max_active = Some(1);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    Setup {
        server,
        video,
        cfg,
        core,
        dir,
    }
}

impl Setup {
    async fn waiting(&self, path: &str) -> JobId {
        let request = AddRequest {
            ask: Ask::Always,
            ..AddRequest::new(format!("{}{path}", self.server.base))
        };
        let id = self.core.add(request).await.unwrap();
        wait_for(&self.core, id, "the question", |j| {
            j.details.awaiting_choice
        })
        .await;
        id
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    /// The folder changes to `to`: asked for, told and shown.
    async fn moves(&self, id: JobId, to: &str) -> PathBuf {
        let folder = self.dir.join(to);
        let mut events = self.core.subscribe();
        self.core.set_folder(id, &folder).await.unwrap();
        // Others can have something to tell meanwhile.
        let mut told = || {
            std::iter::from_fn(|| events.try_recv().ok())
                .filter(|event| matches!(event, CoreEvent::Changed(j) if j.id == id))
                .collect::<Vec<_>>()
        };
        let first = told();
        assert!(
            matches!(&*first, [CoreEvent::Changed(j)] if is_to_go_to(j, &folder)),
            "{first:?}"
        );
        assert!(is_to_go_to(&job(&self.core, id).await, &folder));
        // The same again is no news.
        self.core.set_folder(id, &folder).await.unwrap();
        assert!(told().is_empty());
        folder
    }

    async fn is_refused(&self, id: JobId, to: &str) {
        let before = job(&self.core, id).await;
        let folder = self.dir.join(to);
        let refused = self.core.set_folder(id, &folder).await;
        assert!(
            matches!(refused, Err(CoreError::NotAllowed(_))),
            "{refused:?}"
        );
        let now = job(&self.core, id).await;
        assert_eq!(
            (now.dest, now.details.folder),
            (before.dest, before.details.folder)
        );
        assert!(!folder.exists());
    }
}

fn is_to_go_to(j: &JobView, folder: &std::path::Path) -> bool {
    j.details.folder.as_deref() == Some(folder)
}

async fn is_in(core: &CoreHandle, id: JobId, file: PathBuf, body: &[u8]) {
    let done = wait_for(core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(file.clone()));
    assert_eq!(done.details.folder.as_deref(), file.parent());
    assert_eq!(std::fs::read(file).unwrap(), body);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_job_puts_its_file_into_the_new_folder() {
    let mut s = setup("folder-waiting").await;
    let id = s.waiting("/watch/1").await;
    let shown = job(&s.core, id).await.details.folder;
    assert_eq!(shown, Some(s.dir.join("downloads")));
    let folder = s.moves(id, "new/deeper").await;
    assert!(!folder.exists(), "not before there is a file for it");
    s.restart().await;
    assert!(is_to_go_to(&job(&s.core, id).await, &folder));
    let choice = Choice::Formats(vec!["360".into()]);
    s.core.choose(id, choice).await.unwrap();
    is_in(&s.core, id, folder.join("Clip.mp4"), &s.video).await;
    assert!(!s.dir.join("downloads").exists());
    // It is there now, and stays.
    s.is_refused(id, "again").await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_a_waiting_list_go_there_too() {
    let s = setup("folder-list").await;
    let id = s.waiting("/watch/list").await;
    let folder = s.moves(id, "list").await;
    let items = Choice::Items {
        items: vec![0, 1],
        selector: None,
    };
    s.core.choose(id, items).await.unwrap();
    let done = wait_for_list(&s.core, "the items", |jobs| {
        jobs.len() == 2 && jobs.iter().all(|j| j.state == JobState::Completed)
    });
    for j in done.await {
        assert_eq!(j.dest.unwrap().parent(), Some(&*folder));
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_in_the_queue_moves_and_one_that_runs_does_not() {
    let s = setup("folder-running").await;
    // More than the first piece of the file, and less than all of it.
    let gate = s.server.hold("/file.bin", 64 * KIB as u64);
    let running = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
    let queued = s.core.add(AddRequest::new(s.server.url())).await.unwrap();
    let paused = AddRequest {
        paused: true,
        ..AddRequest::new(s.server.url())
    };
    let paused = s.core.add(paused).await.unwrap();
    wait_for(&s.core, running, "some of it", |j| j.downloaded > 0).await;
    s.is_refused(running, "elsewhere").await;
    let first = s.moves(queued, "first").await;
    let second = s.moves(paused, "second").await;

    // Nor does one that has stopped on the way.
    s.core.pause(running).await.unwrap();
    wait_for(&s.core, running, "the pause", is(JobState::Paused)).await;
    s.is_refused(running, "elsewhere").await;
    gate.open();
    s.core.resume_all().await.unwrap();
    for (id, folder) in [
        (running, s.dir.join("downloads")),
        (queued, first),
        (paused, second),
    ] {
        is_in(&s.core, id, folder.join("file.bin"), &s.server.body).await;
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_stopped_with_nothing_moves() {
    let mut s = setup("folder-nothing").await;
    // A file, and one that is made of two.
    s.server.add_body("/v.mp4", fixture("h264.mp4"), "\"v\"");
    s.server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
    let pair = [
        h264("v", 720, s.server.url_for("/v.mp4")),
        aac("a", s.server.url_for("/a.m4a")),
    ];
    let site = Site::new(move |url| page(url, "Pair", pair.to_vec()));
    s.cfg.extractors = site.registry();
    s.restart().await;

    let gates = ["/file.bin", "/v.mp4", "/a.m4a"].map(|path| s.server.hold(path, 0));
    let old = s.dir.join("downloads");
    let mut moved = Vec::new();
    for (link, held) in [
        (s.server.url().to_string(), 0),
        (format!("{}/watch/1", s.server.base), 1),
    ] {
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        wait_for(&s.core, id, "the start", is(JobState::Downloading)).await;
        gates[held].holds(1).await;
        s.is_refused(id, "elsewhere").await;
        s.core.pause(id).await.unwrap();
        let j = wait_for(&s.core, id, "the pause", is(JobState::Paused)).await;
        assert_eq!(j.downloaded, 0);
        let folder = s.moves(id, &format!("new-{held}")).await;
        assert!(files_in(&old).is_empty(), "{:?}", files_in(&old));
        moved.push((id, folder));
    }
    s.restart().await;
    for (id, folder) in &moved {
        assert!(is_to_go_to(&job(&s.core, *id).await, folder));
    }
    gates.iter().for_each(|gate| gate.open());
    s.core.resume_all().await.unwrap();
    let file = moved[0].1.join("file.bin");
    is_in(&s.core, moved[0].0, file, &s.server.body).await;
    let done = wait_for(&s.core, moved[1].0, "completion", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(moved[1].1.join("Pair.mp4")));
    assert!(files_in(&old).is_empty());
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leave_to_replace_a_file_does_not_go_along() {
    let s = setup("folder-replace").await;
    for folder in ["a", "b"] {
        std::fs::create_dir(s.dir.join(folder)).unwrap();
        std::fs::write(s.dir.join(folder).join("x.bin"), folder).unwrap();
    }
    let request = AddRequest {
        dir: Some(s.dir.join("a")),
        filename: Some("x.bin".into()),
        replace: true,
        paused: true,
        ..AddRequest::new(s.server.url())
    };
    let moved = s.core.add(request.clone()).await.unwrap();
    // One that is told the folder it has already keeps its leave.
    let stays = s.core.add(request).await.unwrap();
    s.core.set_folder(stays, s.dir.join("a")).await.unwrap();
    let b = s.moves(moved, "b").await;
    s.core.resume_all().await.unwrap();
    is_in(&s.core, moved, b.join("x (1).bin"), &s.server.body).await;
    assert_eq!(std::fs::read(b.join("x.bin")).unwrap(), b"b");
    let a = s.dir.join("a").join("x.bin");
    is_in(&s.core, stays, a, &s.server.body).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_number_stays_in_the_folder_it_is_for() {
    let mut s = setup("folder-number").await;
    let old = s.dir.join("downloads");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("file.bin"), "mine").unwrap();
    std::fs::write(old.join("own.bin"), "mine").unwrap();
    let gate = s.server.hold("/file.bin", 0);
    let mut stopped = Vec::new();
    // One that is called what its server says, and one that the user named.
    for name in [None, Some("own.bin")] {
        let request = AddRequest {
            filename: name.map(str::to_owned),
            ..AddRequest::new(s.server.url())
        };
        let id = s.core.add(request).await.unwrap();
        wait_for(&s.core, id, "the start", is(JobState::Downloading)).await;
        s.core.pause(id).await.unwrap();
        let j = wait_for(&s.core, id, "the pause", is(JobState::Paused)).await;
        assert!(j.name.contains(" (1)"), "{}", j.name);
        stopped.push(id);
    }
    s.restart().await;
    let new = s.dir.join("new");
    for (id, name) in stopped.iter().zip(["file.bin", "own.bin"]) {
        s.moves(*id, "new").await;
        assert_eq!(job(&s.core, *id).await.name, name);
    }
    s.restart().await;
    gate.open();
    s.core.resume_all().await.unwrap();
    for (id, name) in stopped.iter().zip(["file.bin", "own.bin"]) {
        is_in(&s.core, *id, new.join(name), &s.server.body).await;
    }
    // In a folder where the name is taken, it gets a number there.
    std::fs::write(s.dir.join("own.bin"), "mine").unwrap();
    let request = AddRequest {
        filename: Some("own.bin".into()),
        paused: true,
        ..AddRequest::new(s.server.url())
    };
    let id = s.core.add(request).await.unwrap();
    s.core.set_folder(id, &*s.dir).await.unwrap();
    s.core.resume(id).await.unwrap();
    is_in(&s.core, id, s.dir.join("own (1).bin"), &s.server.body).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_leave_to_replace_a_file_does_not_go_along() {
    let s = setup("folder-replace").await;
    for folder in ["a", "b"] {
        std::fs::create_dir(s.dir.join(folder)).unwrap();
        std::fs::write(s.dir.join(folder).join("x.bin"), folder).unwrap();
    }
    let request = AddRequest {
        dir: Some(s.dir.join("a")),
        filename: Some("x.bin".into()),
        replace: true,
        paused: true,
        ..AddRequest::new(s.server.url())
    };
    let moved = s.core.add(request.clone()).await.unwrap();
    // One that is told the folder it has already keeps its leave.
    let stays = s.core.add(request).await.unwrap();
    s.core.set_folder(stays, s.dir.join("a")).await.unwrap();
    let b = s.moves(moved, "b").await;
    s.core.resume_all().await.unwrap();
    is_in(&s.core, moved, b.join("x (1).bin"), &s.server.body).await;
    assert_eq!(std::fs::read(b.join("x.bin")).unwrap(), b"b");
    let a = s.dir.join("a").join("x.bin");
    is_in(&s.core, stays, a, &s.server.body).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_cannot_be_made_is_changed_for_one_that_can() {
    let s = setup("folder-failed").await;
    let in_the_way = s.dir.join("a-file");
    std::fs::write(&in_the_way, "").unwrap();
    let request = AddRequest {
        dir: Some(in_the_way),
        ..AddRequest::new(s.server.url())
    };
    let id = s.core.add(request).await.unwrap();
    expect_failure(&s.core, id, FailureKind::Disk).await;
    let folder = s.moves(id, "good").await;
    s.core.resume(id).await.unwrap();
    is_in(&s.core, id, folder.join("file.bin"), &s.server.body).await;

    let refused = s.core.set_folder(id, "good").await;
    assert!(
        matches!(refused, Err(CoreError::InvalidFolder(_))),
        "{refused:?}"
    );
    let refused = s.core.set_folder(JobId::new(), &*s.dir).await;
    assert!(
        matches!(refused, Err(CoreError::NoSuchJob(_))),
        "{refused:?}"
    );
    s.core.shutdown().await.unwrap();
}
