//! What the rows of a list show beside the downloads: their small pictures,
//! and the room on the disks.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Conditions, Core, CoreConfig, CoreError, CoreEvent, DiskLook,
    DiskProblem, FailureKind, JobState, LookAtDisk, Url,
};
use allmedia_extract::{ExtractError, Extraction, types::Thumbnail};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::*;
use tokio::sync::broadcast::Receiver;

const PNG: &[u8] = include_bytes!("../../allmedia-thumbs/tests/pictures/plain.png");

/// What a page with one video and `picture` answers.
fn page_with(picture: Url, video: Url) -> impl Fn(&Url) -> Result<Extraction, ExtractError> {
    move |url| {
        let mut info = media(url, "Sunset", vec![mp4("hd", 1080, video.clone())]);
        info.thumbnails = vec![thumbnail(picture.clone())];
        Ok(Extraction::Media(Box::new(info)))
    }
}

fn thumbnail(url: Url) -> Thumbnail {
    Thumbnail {
        url,
        width: Some(640),
        height: Some(360),
    }
}

fn site_with(picture: &str, server: &Server) -> Site {
    Site::new(page_with(server.url_for(picture), server.url()))
}

fn with_database(dir: &Path, site: &Site) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.database = Some(dir.join("data").join("amd.sqlite3"));
    fs::create_dir_all(dir.join("data")).unwrap();
    cfg.extractors = site.registry();
    cfg
}

fn page_of(server: &Server) -> AddRequest {
    AddRequest::new(format!("{}/watch/1", server.base))
}

/// The files in the folder of the pictures.
fn kept(dir: &Path) -> Vec<String> {
    let folder = dir.join("data").join("thumbnails");
    let names = fs::read_dir(folder).unwrap();
    names
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_has_its_picture_as_a_file_also_after_a_restart() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture");
    let cfg = with_database(&dir, &site);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();
    let mut request = page_of(&server);
    // The picture is on the page's own origin.
    request.headers = vec![("Cookie".into(), "k=1".into())];
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "the file and the picture", |j| {
        j.state == JobState::Completed && j.details.picture.is_some()
    })
    .await;

    let picture = done.details.picture.clone().unwrap();
    assert_eq!(fs::read(&picture.path).unwrap(), PNG);
    let dimensions = |at: usize| u32::from_be_bytes(PNG[at..at + 4].try_into().unwrap());
    let size = (dimensions(16), dimensions(20));
    assert_eq!((picture.width, picture.height), size);
    assert!(picture.path.starts_with(dir.join("data")));
    let asked = server.state.requests_to("/t.png");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("cookie"), Some("k=1"));
    // One event tells of it. Those after it only repeat it.
    let mut news = 0;
    let mut had_one = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Added(j) | CoreEvent::Changed(j) = event {
            let has_one = j.details.picture.is_some();
            news += usize::from(has_one && !had_one);
            had_one = has_one;
        }
    }
    assert_eq!((news, had_one), (1, true));
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    // At once, with the first answer.
    assert_eq!(job(&core, id).await, done);
    core.shutdown().await.unwrap();
    assert_eq!(server.state.requests_to("/t.png").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_a_new_link_for_its_picture_keeps_the_one_that_is_here() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-link");
    let cfg = with_database(&dir, &site);
    let gate = server.hold("/file.bin", 0);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core.add(page_of(&server)).await.unwrap();
    let has_picture = |j: &allmedia_core::JobView| j.details.picture.is_some();
    let first = wait_for(&core, id, "the picture", has_picture).await;

    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    site.set(page_with(server.url_for("/signed-anew.png"), server.url()));
    gate.open();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.picture, first.details.picture);
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(job(&core, id).await.details.picture, first.details.picture);
    core.shutdown().await.unwrap();
    assert_eq!(server.state.requests_to("/signed-anew.png").len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_cannot_be_had_changes_nothing_about_the_download() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/silent.png", PNG.to_vec(), "\"t\"");
    let silent = server.hold("/silent.png", 0);
    for (name, path) in [("gone", "/gone.png"), ("silent", "/silent.png")] {
        let site = site_with(path, &server);
        let dir = temp_dir(&format!("picture-{name}"));
        let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
        let id = core.add(page_of(&server)).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(done.details.picture, None);
        assert_eq!(done.details.failure, None);
        let file = done.dest.unwrap();
        assert_eq!(fs::read(file).unwrap(), *server.body);
        wait_until("the picture to be asked for", || {
            server.state.requests_to(path).len() == 1
        })
        .await;
        core.shutdown().await.unwrap();
        assert_eq!(kept(&dir), [""; 0]);
    }
    silent.open();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_is_removed_leaves_nothing_of_its_picture() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let picture = server.hold("/t.png", 0);
    let file = server.hold("/file.bin", 0);
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-removed");
    let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
    let id = core.add(page_of(&server)).await.unwrap();
    picture.holds(1).await;
    core.remove(id, true).await.unwrap();
    let mut events = core.subscribe();
    picture.open();
    file.open();

    // Another job, which comes after all that was left of the first.
    server.add_body("/other.png", PNG.to_vec(), "\"o\"");
    let link = server.url_for("/other.png");
    let found = core.picture(link.as_str(), &server.base).await.unwrap();
    let found = found.unwrap();
    assert_eq!(core.list().await.unwrap(), []);
    core.shutdown().await.unwrap();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, CoreEvent::Changed(_)), "{event:?}");
    }
    // The first one may have come in whole before it was called off.
    let kept = kept(&dir);
    let name = found.path.file_name().unwrap().to_str().unwrap();
    assert!(kept.iter().any(|n| n == name), "{kept:?}");
    let is_whole = |n: &String| n.ends_with(".png");
    assert!(kept.len() <= 2 && kept.iter().all(is_whole), "{kept:?}");
    let left: Vec<_> = fs::read_dir(dir.join("downloads"))
        .map(|names| names.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    assert_eq!(left, [""; 0].map(std::path::PathBuf::from));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_a_list_have_theirs_before_they_run() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let video = server.url();
    let base = server.url_for("/");
    let site = Site::new(move |url| {
        let item = |n: usize| {
            let mut info = media(
                url,
                &format!("Item {n}"),
                vec![mp4("hd", 720, video.clone())],
            );
            info.id = n.to_string();
            let picture = base.join(&format!("/{n}.png")).unwrap();
            info.thumbnails = vec![thumbnail(picture)];
            whole(info)
        };
        list(url, Some("Album"), (0..6).map(item).collect())
    });
    for n in 0..6 {
        server.add_body(&format!("/{n}.png"), PNG.to_vec(), "\"t\"");
    }
    let gate = server.hold("/file.bin", 0);
    let dir = temp_dir("picture-list");
    let mut cfg = with_database(&dir, &site);
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    core.add(page_of(&server)).await.unwrap();
    let jobs = wait_for_list(&core, "every picture", |jobs| {
        jobs.len() == 6 && jobs.iter().all(|j| j.details.picture.is_some())
    })
    .await;
    assert!(jobs[1..].iter().all(|j| j.state == JobState::Queued));
    gate.open();
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_waits_for_a_choice_has_its_picture() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-choice");
    let core = Core::spawn(with_database(&dir, &site)).await.unwrap();
    let mut request = page_of(&server);
    request.ask = Ask::Always;
    let id = core.add(request).await.unwrap();
    wait_for(&core, id, "the question with a picture", |j| {
        j.details.awaiting_choice && j.details.picture.is_some()
    })
    .await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_can_be_had_without_a_job() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    let link = server.url_for("/t.png");
    let site = site_with("/t.png", &server);
    let dir = temp_dir("picture-alone");
    let cfg = with_database(&dir, &site);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let page = format!("{}/watch/1", server.base);
    let picture = core.picture(link.as_str(), &page).await.unwrap().unwrap();
    assert_eq!(fs::read(&picture.path).unwrap(), PNG);
    assert_eq!(
        core.picture(link.as_str(), &page).await.unwrap(),
        Some(picture)
    );
    assert_eq!(server.state.requests_to("/t.png").len(), 1);

    // A page on the internet has no business with this machine.
    let other = server.url_for("/other.png");
    let public = "https://site.example/watch/1";
    assert_eq!(core.picture(other.as_str(), public).await.unwrap(), None);
    assert_eq!(server.state.requests_to("/other.png").len(), 0);
    let gone = server.url_for("/gone.png");
    assert_eq!(core.picture(gone.as_str(), &page).await.unwrap(), None);
    // Nothing listens at the port of a listener that is gone.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("http://{}/t.png", closed.local_addr().unwrap());
    drop(closed);
    let Err(CoreError::Failed(failure)) = core.picture(&nobody, &page).await else {
        panic!("a picture from nowhere");
    };
    assert_eq!(failure.kind, FailureKind::Network);
    core.shutdown().await.unwrap();
    drop(core);

    // Nor does a core have any that keeps nothing, or is told to have none.
    let without = CoreConfig {
        pictures: false,
        ..cfg.clone()
    };
    let in_memory = CoreConfig {
        database: None,
        ..cfg
    };
    for cfg in [without, in_memory] {
        let core = Core::spawn(cfg).await.unwrap();
        assert_eq!(core.picture(link.as_str(), &page).await.unwrap(), None);
        core.shutdown().await.unwrap();
    }
    assert_eq!(server.state.requests_to("/t.png").len(), 1);
}

// ---- disks ------------------------------------------------------------------

/// Disks that are as full as a test says.
#[derive(Clone, Default)]
struct Disks(Arc<(Mutex<Looks>, Condvar)>);

#[derive(Default)]
struct Looks {
    /// Free bytes of the disk that has this folder. `None`: it hangs.
    free: Vec<(PathBuf, Option<u64>)>,
    begun: HashMap<PathBuf, usize>,
}

impl Disks {
    fn set(&self, folder: &Path, free: impl Into<Option<u64>>) {
        let (looks, changed) = &*self.0;
        let mut looks = looks.lock().unwrap();
        looks.free.retain(|(f, _)| f != folder);
        looks.free.push((folder.to_owned(), free.into()));
        changed.notify_all();
    }

    /// How many looks have begun at the disk of this folder.
    fn looks_at(&self, folder: &Path) -> usize {
        let looks = self.0.0.lock().unwrap();
        looks.begun.get(folder).copied().unwrap_or_default()
    }

    async fn two_more_looks_at(&self, folder: &Path) {
        // Two, for the first of them may have found what was there before.
        let enough = self.looks_at(folder) + 3;
        wait_until("looks at the disk", || self.looks_at(folder) >= enough).await;
    }

    fn look(&self, folder: &Path) -> DiskLook {
        let (looks, changed) = &*self.0;
        let mut looks = looks.lock().unwrap();
        *looks.begun.entry(folder.to_owned()).or_default() += 1;
        loop {
            let of = |(disk, free): &(PathBuf, _)| Some((disk.clone(), *free));
            let disk = looks.free.iter().find(|(d, _)| folder.starts_with(d));
            if let Some((disk, Some(free))) = disk.and_then(of) {
                return DiskLook {
                    id: disk.display().to_string(),
                    name: disk.file_name().map(|n| n.to_string_lossy().into()),
                    free,
                };
            }
            looks = changed.wait(looks).unwrap();
        }
    }

    fn config(&self, dir: &Path) -> CoreConfig {
        let mut cfg = config(dir);
        let disks = self.clone();
        cfg.watch.disk = LookAtDisk::new(move |folder| Ok(disks.look(folder)));
        cfg.watch.disk_every = Duration::from_millis(50);
        cfg
    }
}

/// The next conditions that are told.
async fn told(events: &mut Receiver<CoreEvent>) -> Arc<Conditions> {
    let next = async {
        loop {
            if let CoreEvent::Conditions(now) = events.recv().await.unwrap() {
                return now;
            }
        }
    };
    let next = tokio::time::timeout(Duration::from_secs(30), next).await;
    next.expect("nothing was told")
}

/// Waits until conditions are told that are like this.
async fn wait_for_conditions(
    events: &mut Receiver<CoreEvent>,
    f: impl Fn(&Conditions) -> bool,
) -> Arc<Conditions> {
    loop {
        let now = told(events).await;
        if f(&now) {
            return now;
        }
    }
}

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

#[tokio::test(flavor = "multi_thread")]
async fn the_room_on_the_disk_is_told_when_it_changes() {
    let dir = temp_dir("disk-told");
    let disks = Disks::default();
    disks.set(&dir, 100 * GIB);
    let core = Core::spawn(disks.config(&dir)).await.unwrap();
    let downloads = dir.join("downloads");
    // Nobody listens and nothing runs. Only a look too many could be seen
    // here, so a slow machine finds nothing wrong.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(disks.looks_at(&downloads), 0);
    assert_eq!(*core.conditions().await.unwrap(), Conditions::default());

    let mut events = core.subscribe();
    let first = told(&mut events).await;
    assert_eq!(first.disks.len(), 1);
    let disk = &first.disks[0];
    assert_eq!(disk.name.as_deref(), dir.file_name().unwrap().to_str());
    assert_eq!(disk.folders, std::slice::from_ref(&downloads));
    assert_eq!((disk.free, disk.missing), (100 * GIB, 0));
    assert!(disk.is_for_new && !disk.is_low());
    assert_eq!(core.conditions().await.unwrap(), first);
    assert_eq!(first.disk_of(&downloads), Some(disk));
    assert_eq!(first.disk_of(&dir), None);

    // The same again and again, and a little less, is no news.
    disks.two_more_looks_at(&downloads).await;
    disks.set(&dir, 100 * GIB - 1);
    disks.two_more_looks_at(&downloads).await;
    disks.set(&dir, 60 * GIB);
    assert_eq!(told(&mut events).await.disks[0].free, 60 * GIB);
    disks.two_more_looks_at(&downloads).await;

    // Another folder for new downloads, on another disk.
    let other = temp_dir("disk-told-other");
    disks.set(&other, 5 * GIB);
    let change = Change::SaveTo(Some(other.to_path_buf()));
    core.change_setting(change).await.unwrap();
    let now = told(&mut events).await;
    assert_eq!(now.disks.len(), 1);
    assert_eq!(now.disks[0].folders, [other.to_path_buf()]);
    assert_eq!(now.disks[0].free, 5 * GIB);
    disks.two_more_looks_at(&other).await;
    core.shutdown().await.unwrap();
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, CoreEvent::Conditions(_)), "{event:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_is_low_when_the_downloads_that_run_do_not_fit() {
    let server = serve(ServerConfig::new(3000 * KIB)).await;
    let gate = server.hold("/file.bin", 0);
    let dir = temp_dir("disk-low");
    let elsewhere = temp_dir("disk-low-elsewhere");
    let disks = Disks::default();
    disks.set(&dir, GIB);
    disks.set(&elsewhere, 9 * MIB);
    let core = Core::spawn(disks.config(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let mut request = AddRequest::new(server.url());
    request.dir = Some(elsewhere.to_path_buf());
    let id = core.add(request).await.unwrap();
    // 3000 KiB, and 8 MiB to spare.
    let missing = 3000 * KIB as u64 + 8 * MIB - 9 * MIB;
    let low = wait_for_conditions(&mut events, |c| c.disks.len() == 2).await;
    let low = match low.disks[1].is_low() {
        true => low,
        // Its size was not known at first.
        false => wait_for_conditions(&mut events, |c| c.disks[1].is_low()).await,
    };
    assert!(!low.disks[0].is_low() && low.disks[0].is_for_new);
    assert!(!low.disks[1].is_for_new);
    assert_eq!(low.disks[1].folders, [elsewhere.to_path_buf()]);
    assert_eq!(low.disks[1].free, 9 * MIB);
    // The first bytes may be there, or the room for all of them.
    assert!((1..=missing).contains(&low.disks[1].missing), "{low:?}");
    // It goes on all the same.
    gate.open();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;
    let later = wait_for_conditions(&mut events, |c| c.disks.len() == 1).await;
    assert!(!later.disks[0].is_low());
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_disk_that_does_not_answer_holds_up_nothing() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let gate = server.hold("/file.bin", 0);
    let dir = temp_dir("disk-hangs");
    let elsewhere = temp_dir("disk-hangs-elsewhere");
    let disks = Disks::default();
    disks.set(&dir, None);
    disks.set(&elsewhere, GIB);
    let core = Core::spawn(disks.config(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let downloads = dir.join("downloads");
    wait_until("a look that hangs", || disks.looks_at(&downloads) == 1).await;
    assert_eq!(core.list().await.unwrap(), []);
    // The other disk is told, and a download is made.
    let mut request = AddRequest::new(server.url());
    request.dir = Some(elsewhere.to_path_buf());
    let id = core.add(request).await.unwrap();
    let now = told(&mut events).await;
    assert_eq!(now.disks.len(), 1);
    assert_eq!(now.disks[0].folders, [elsewhere.to_path_buf()]);
    assert!(!now.disks[0].is_for_new);
    disks.two_more_looks_at(&elsewhere).await;
    gate.open();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;
    core.shutdown().await.unwrap();
    // It has hung all the time, and was asked only once.
    assert_eq!(disks.looks_at(&downloads), 1);
    disks.set(&dir, GIB);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_whose_disk_was_full_says_when_there_is_room() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.state.announced_len.store(1 << 50, Ordering::SeqCst);
    let dir = temp_dir("disk-full");
    let disks = Disks::default();
    disks.set(&dir, GIB);
    let core = Core::spawn(disks.config(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    expect_failure(&core, id, FailureKind::Disk).await;
    let full = job(&core, id).await;
    assert!(!full.details.has_room);
    let Some(DiskProblem::Full { room: Some(room) }) = full.details.facts.disk else {
        panic!("{full:?}");
    };
    let downloads = dir.join("downloads");
    disks.set(&dir, room.needed - 1);
    disks.two_more_looks_at(&downloads).await;
    assert_eq!(job(&core, id).await, full);

    disks.set(&dir, room.needed);
    let has_room = |j: &allmedia_core::JobView| j.details.has_room;
    let ready = wait_for(&core, id, "room", has_room).await;
    // It says so and does no more.
    disks.two_more_looks_at(&downloads).await;
    assert_eq!(job(&core, id).await, ready);
    assert_eq!(ready.state, full.state);
    assert_eq!(ready.details.facts, full.details.facts);
    let mut changes = 0;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Changed(j) = event {
            changes += usize::from(j.details.has_room);
        }
    }
    assert_eq!(changes, 1);

    // Somebody else took it.
    disks.set(&dir, GIB);
    wait_for(&core, id, "no room", |j| !has_room(j)).await;
    disks.set(&dir, 1 << 51);
    wait_for(&core, id, "room", has_room).await;
    server.state.announced_len.store(0, Ordering::SeqCst);
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert!(!done.details.has_room);
    core.shutdown().await.unwrap();
}
