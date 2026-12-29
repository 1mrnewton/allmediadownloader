//! What the rows of a list show beside the downloads: their small pictures,
//! the room on the disks, and that there is no network.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Conditions, Core, CoreConfig, CoreError, CoreEvent, CoreHandle,
    DiskLook, DiskProblem, FailureKind, JobId, JobState, JobView, LookAtDisk, Url,
    settings::{Category, Days, Slot, Time},
};
use allmedia_extract::{ExtractError, Extraction, types::Thumbnail};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{clock::Fed, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::broadcast::Receiver,
};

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
    let has_picture = |j: &JobView| j.details.picture.is_some();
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
    let nobody = format!("{}/t.png", Dead::new().base);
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
    let has_room = |j: &JobView| j.details.has_room;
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

// ---- network ----------------------------------------------------------------

/// A server that is not running: its port refuses connections.
struct Dead {
    address: SocketAddr,
    base: String,
}

/// The heads of the requests a server got.
#[derive(Clone, Default)]
struct Heads(Arc<Mutex<Vec<String>>>);

impl Heads {
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl Dead {
    /// The port is one that no system hands out by itself, for it is to stay
    /// free until the server runs again. (One that is only taken and not
    /// listened at refuses nothing on macOS: it says nothing.)
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let next = std::process::id() * 40 + NEXT.fetch_add(1, Ordering::SeqCst);
            let port = 20_000 + u16::try_from(next % 10_000).unwrap();
            let address = SocketAddr::from(([127, 0, 0, 1], port));
            if std::net::TcpListener::bind(address).is_ok() {
                let base = format!("http://{address}");
                return Self { address, base };
            }
        }
    }

    fn several<const N: usize>() -> [Self; N] {
        std::array::from_fn(|_| Self::new())
    }

    fn file(&self) -> AddRequest {
        AddRequest::new(format!("{}/file.bin", self.base))
    }

    /// It runs again, and has the same small file behind every link.
    async fn revive(self) -> Heads {
        let heads = Heads::default();
        let log = heads.clone();
        let listener = TcpListener::bind(self.address).await.unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    match socket.read_u8().await {
                        Ok(byte) => head.push(byte),
                        Err(_) => break,
                    }
                }
                let head = String::from_utf8(head).unwrap();
                let mut answer = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_vec();
                if !head.starts_with("HEAD ") {
                    answer.extend(b"files");
                }
                log.0.lock().unwrap().push(head);
                let _ = socket.write_all(&answer).await;
                let _ = socket.shutdown().await;
            }
        });
        heads
    }
}

/// Something that listens at `address` and reads what comes, and answers with
/// `answer`, or not at all to a `HEAD` if there is none.
async fn odd_server(address: SocketAddr, answer: Option<&'static [u8]>) {
    let listener = TcpListener::bind(address).await.unwrap();
    tokio::spawn(async move {
        let mut silent = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = [0; 4096];
            let read = socket.read(&mut head).await.unwrap_or(0);
            let is_head = head[..read].starts_with(b"HEAD ");
            let answer = match answer {
                Some(answer) => answer,
                None if is_head => {
                    silent.push(socket);
                    continue;
                }
                None => b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfiles",
            };
            let _ = socket.write_all(answer).await;
            let _ = socket.shutdown().await;
        }
    });
}

/// Something that takes every connection at `address`, reads the first message
/// and resets the connection, or with `resets` off never says a word.
async fn no_handshake(address: SocketAddr, resets: bool) {
    let listener = TcpListener::bind(address).await.unwrap();
    tokio::spawn(async move {
        let mut silent = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            if resets {
                let _ = socket.read(&mut [0; 4096]).await;
                socket.set_zero_linger().unwrap();
            } else {
                silent.push(socket);
            }
        }
    });
}

/// With looks for the network that follow each other quickly.
fn without_network(dir: &Path) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.watch.network_first_pause = Duration::from_millis(20);
    cfg.watch.network_longest_pause = Duration::from_millis(100);
    cfg
}

/// With none that a test could live to see.
fn without_looks(dir: &Path) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.watch.network_first_pause = Duration::from_secs(3600);
    cfg.watch.network_longest_pause = Duration::from_secs(3600);
    cfg
}

fn waits(j: &JobView) -> bool {
    matches!(j.state, JobState::Failed { .. }) && j.details.waits_for_network
}

fn has_failed_alone(j: &JobView) -> bool {
    matches!(j.state, JobState::Failed { .. }) && !j.details.waits_for_network
}

/// A site that says no to every link without having asked anybody.
fn refusing_site() -> Site {
    Site::new(|_| Err(ExtractError::LoginRequired))
}

/// What was told about the network so far, each change once.
fn network_news(events: &mut Receiver<CoreEvent>) -> Vec<bool> {
    let mut news = vec![false];
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Conditions(now) = event {
            news.push(now.no_network);
        }
    }
    news.dedup();
    news
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_network_the_jobs_wait_and_then_go_on_by_themselves() {
    let alive = serve(ServerConfig::new(300 * KIB)).await;
    let dir = temp_dir("network");
    let core = Core::spawn(without_network(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let done = core.add(AddRequest::new(alive.url())).await.unwrap();
    wait_for(&core, done, "completion", is(JobState::Completed)).await;
    let asked = alive.state.requests.load(Ordering::SeqCst);

    let [a, b, c, d, e] = Dead::several();
    let mut request = d.file();
    request.paused = true;
    let paused = core.add(request).await.unwrap();
    let mut request = a.file();
    request.headers = vec![("Cookie".into(), "k=1".into())];
    let first = core.add(request).await.unwrap();
    let second = core.add(b.file()).await.unwrap();
    let third = core.add(c.file()).await.unwrap();
    for id in [first, second, third] {
        let job = wait_for(&core, id, "the wait", waits).await;
        assert_eq!(job.details.failure, Some(FailureKind::Network));
        let unreached = job.details.facts.unreached.unwrap();
        assert!(job.url.starts_with(&format!("{}/", unreached.server)));
        assert!(unreached.refused && !unreached.is_proxy);
    }
    assert!(core.conditions().await.unwrap().no_network);
    // There is one that a paused job needs. Nobody asks it.
    let of_paused = d.revive().await;
    // What is added now is not even tried, and what is paused stays so.
    let late = core.add(e.file()).await.unwrap();
    core.pause(second).await.unwrap();
    let second_now = job(&core, second).await;
    assert_eq!(second_now.state, JobState::Paused);
    assert!(!second_now.details.waits_for_network);
    assert_eq!(second_now.details.failure, None);
    // For several looks.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(job(&core, late).await.state, JobState::Queued);
    assert!(waits(&job(&core, first).await));

    let heads = a.revive().await;
    wait_for(&core, first, "completion", is(JobState::Completed)).await;
    // The others are tried too. That they are gone is their own fault now.
    wait_for(&core, third, "a failure", has_failed_alone).await;
    wait_for(&core, late, "a failure", has_failed_alone).await;
    for id in [paused, second] {
        assert_eq!(job(&core, id).await.state, JobState::Paused);
    }
    assert!(!core.conditions().await.unwrap().no_network);
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true, false]);

    // One look has found it, with nothing of the user's in it.
    let heads = heads.all();
    let looks = heads.iter().filter(|head| head.starts_with("HEAD "));
    assert_eq!(looks.count(), 1, "{heads:#?}");
    assert!(heads[0].starts_with("HEAD / HTTP/1.1\r\n"));
    assert!(!heads[0].contains("k=1") && heads[1].contains("k=1"));
    // Nobody waited for these, so they were not asked.
    assert_eq!(of_paused.all(), [""; 0]);
    assert_eq!(alive.state.requests.load(Ordering::SeqCst), asked);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_dead_host_among_three_is_not_the_network() {
    let (one, two) = (
        serve(ServerConfig::new(300 * KIB)).await,
        serve(ServerConfig::new(300 * KIB)).await,
    );
    let gates = [one.hold("/file.bin", 0), two.hold("/file.bin", 0)];
    let dir = temp_dir("network-one-dead");
    let mut cfg = without_network(&dir);
    cfg.max_active = Some(8);
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let mut good = Vec::new();
    for server in [&one, &two] {
        good.push(core.add(AddRequest::new(server.url())).await.unwrap());
    }
    // However often it is tried.
    let dead = Dead::new();
    for _ in 0..4 {
        let id = core.add(dead.file()).await.unwrap();
        wait_for(&core, id, "a failure", has_failed_alone).await;
    }
    for gate in &gates {
        gate.open();
    }
    for id in good {
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_is_an_error_is_an_answer() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let dir = temp_dir("network-error");
    let core = Core::spawn(without_network(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 6] = Dead::several();
    for two in dead.chunks(2) {
        for server in two {
            let id = core.add(server.file()).await.unwrap();
            wait_for(&core, id, "a failure", has_failed_alone).await;
        }
        let gone = AddRequest::new(server.url_for("/gone.bin"));
        let id = core.add(gone).await.unwrap();
        let gone = wait_for(&core, id, "a failure", has_failed_alone).await;
        assert!(gone.details.facts.status.is_some(), "{gone:?}");
        assert_eq!(gone.details.facts.unreached, None);
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_asked_without_a_job_is_answered_too() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    server.add_body("/t.png", PNG.to_vec(), "\"t\"");
    server.add_body("/new.png", PNG.to_vec(), "\"n\"");
    let dir = temp_dir("network-inspect");
    let site = site_with("/t.png", &server);
    let mut cfg = with_database(&dir, &site);
    cfg.watch = without_looks(&dir).watch;
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let mut request = page_of(&server);
    request.ask = Ask::Always;
    let asks = core.add(request).await.unwrap();
    // Its picture is here from now on.
    wait_for(&core, asks, "the question with a picture", |j| {
        j.details.awaiting_choice && j.details.picture.is_some()
    })
    .await;
    let picture = async |path| {
        let link = server.url_for(path);
        let found = core.picture(link.as_str(), &server.base).await.unwrap();
        assert!(found.is_some());
    };

    let dead: [Dead; 6] = Dead::several();
    let gone = server.url_for("/gone.zip");
    for (n, nobody) in dead[..5].iter().enumerate() {
        let id = core.add(nobody.file()).await.unwrap();
        wait_for(&core, id, "a failure", has_failed_alone).await;
        match n {
            0 => drop(core.inspect(server.url().as_str()).await.unwrap()),
            1 => drop(core.inspect(gone.as_str()).await.unwrap_err()),
            2 => picture("/new.png").await,
            _ => {}
        }
    }
    // What was here all the time is no answer.
    picture("/t.png").await;
    core.choices(asks).await.unwrap();
    let last = core.add(dead[5].file()).await.unwrap();
    wait_for(&core, last, "the wait", waits).await;
    assert!(core.conditions().await.unwrap().no_network);
    picture("/t.png").await;
    core.choices(asks).await.unwrap();
    assert!(waits(&job(&core, last).await));

    core.inspect(server.url().as_str()).await.unwrap();
    wait_for(&core, last, "a failure", has_failed_alone).await;
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_that_the_link_alone_tells_is_no_answer() {
    let dir = temp_dir("network-by-link");
    let mut cfg = without_looks(&dir);
    cfg.extractors = refusing_site().registry();
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 3] = Dead::several();
    let story = format!("{}/watch/1", dead[0].base);
    let mut ids = Vec::new();
    for server in &dead {
        ids.push(core.add(server.file()).await.unwrap());
        // As a job it changes nothing about what the others count for.
        let refused = core.add(AddRequest::new(&*story)).await.unwrap();
        // The last one stays in the queue, because there is no network then.
        if ids.len() < dead.len() {
            let refused = wait_for(&core, refused, "a failure", has_failed_alone).await;
            assert_eq!(refused.details.failure, Some(FailureKind::SignInNeeded));
        }
    }
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    // And as a look it ends nothing.
    let Err(CoreError::Failed(failure)) = core.inspect(&story).await else {
        panic!("no refusal");
    };
    assert_eq!(failure.kind, FailureKind::SignInNeeded);
    // For several ticks.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(core.conditions().await.unwrap().no_network);
    for id in ids {
        assert!(waits(&job(&core, id).await));
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bytes_of_a_download_show_that_there_is_a_network() {
    let server = serve(ServerConfig::new(3000 * KIB)).await;
    let gate = server.hold("/file.bin", 100 * KIB as u64);
    let dir = temp_dir("network-bytes");
    let mut cfg = without_looks(&dir);
    cfg.max_active = Some(8);
    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    gate.holds(1).await;
    let dead: [Dead; 3] = Dead::several();
    let mut waiting = Vec::new();
    for server in &dead {
        waiting.push(core.add(server.file()).await.unwrap());
    }
    for id in &waiting {
        wait_for(&core, *id, "the wait", waits).await;
    }
    gate.open();
    wait_for(&core, id, "completion", is(JobState::Completed)).await;
    for id in &waiting {
        wait_for(&core, *id, "a failure", has_failed_alone).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_a_good_secure_connection_is_there() {
    let dir = temp_dir("network-tls");
    let core = Core::spawn(without_network(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 3] = Dead::several();
    let ids = add_secure(&core, &dead).await;
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    for server in &dead {
        let answer = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n";
        odd_server(server.address, Some(answer)).await;
    }
    // Each fails for its own reason, and says which.
    for id in ids {
        let failed = wait_for(&core, id, "a failure", has_failed_alone).await;
        let JobState::Failed { reason } = &failed.state else {
            panic!("{failed:?}");
        };
        assert!(reason.contains("TLS"), "{reason}");
        assert_eq!(failed.details.facts.unreached, None);
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true, false]);
}

/// Adds a file of each server with an `https` link.
async fn add_secure(core: &CoreHandle, servers: &[Dead]) -> Vec<JobId> {
    let mut ids = Vec::new();
    for server in servers {
        let link = format!("https://{}/file.bin", server.address);
        ids.push(core.add(AddRequest::new(link)).await.unwrap());
    }
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_resets_the_secure_connection_is_there() {
    let dir = temp_dir("network-tls-reset");
    let core = Core::spawn(without_network(&dir)).await.unwrap();
    let mut events = core.subscribe();
    // Servers that run and do this are never taken for no network.
    let alive: [Dead; 3] = Dead::several();
    for server in &alive {
        no_handshake(server.address, true).await;
    }
    for id in add_secure(&core, &alive).await {
        let failed = wait_for(&core, id, "a failure", has_failed_alone).await;
        assert_eq!(failed.details.facts.unreached, None);
    }
    assert_eq!(network_news(&mut events), [false]);

    // And they end the wait for it.
    let dead: [Dead; 3] = Dead::several();
    let ids = add_secure(&core, &dead).await;
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    for server in &dead {
        no_handshake(server.address, true).await;
    }
    for id in ids {
        wait_for(&core, id, "a failure", has_failed_alone).await;
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_is_silent_when_the_connection_is_made_secure_is_there() {
    let dir = temp_dir("network-tls-silent");
    let mut cfg = without_network(&dir);
    // The time for connecting runs out, and not that for an answer.
    cfg.net.connect_timeout = Duration::from_millis(500);
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 3] = Dead::several();
    let ids = add_secure(&core, &dead).await;
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    for server in &dead {
        no_handshake(server.address, false).await;
    }
    for id in ids {
        wait_for(&core, id, "a failure", has_failed_alone).await;
    }
    assert!(!core.conditions().await.unwrap().no_network);
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_leaves_the_look_without_an_answer_is_there() {
    let dir = temp_dir("network-silent");
    let mut cfg = without_network(&dir);
    cfg.net.connect_timeout = Duration::from_secs(1);
    cfg.net.read_timeout = Duration::from_secs(2);
    let core = Core::spawn(cfg).await.unwrap();
    let dead: [Dead; 3] = Dead::several();
    let ids = all_wait(&core, &dead).await;
    for server in &dead {
        odd_server(server.address, None).await;
    }
    for id in ids {
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_looks_for_the_network_at_once() {
    let dir = temp_dir("network-retry");
    let core = Core::spawn(without_looks(&dir)).await.unwrap();
    let [a, b, c] = Dead::several();
    let mut ids = Vec::new();
    for server in [&a, &b, &c] {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    let (first, second) = (a.revive().await, b.revive().await);
    core.resume(ids[1]).await.unwrap();
    // It has found the network for the others too.
    for id in &ids[..2] {
        wait_for(&core, *id, "completion", is(JobState::Completed)).await;
    }
    wait_for(&core, ids[2], "a failure", has_failed_alone).await;
    core.shutdown().await.unwrap();
    assert!(second.all()[0].starts_with("HEAD / "));
    assert!(first.all()[0].starts_with("GET /file.bin "));
}

#[tokio::test(flavor = "multi_thread")]
async fn when_nobody_waits_nothing_is_said_about_the_network() {
    let dir = temp_dir("network-nobody");
    let core = Core::spawn(without_looks(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 3] = Dead::several();
    let mut ids = Vec::new();
    for server in &dead {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    core.remove(ids[0], true).await.unwrap();
    wait_for_conditions(&mut events, |c| c.no_network).await;
    core.pause_all().await.unwrap();
    wait_for_conditions(&mut events, |c| !c.no_network).await;
    for id in &ids[1..] {
        assert_eq!(job(&core, *id).await.state, JobState::Paused);
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_with_nothing_to_choose_from_without_a_network_asks_when_it_is_back() {
    let dir = temp_dir("network-choice");
    let [page, a, b, c] = Dead::several();
    let video = Url::parse(&page.file().url).unwrap();
    let offers = move |url: &Url| {
        let info = media(url, "Sunset", vec![mp4("hd", 1080, video.clone())]);
        Ok(Extraction::Media(Box::new(info)))
    };
    let site = Site::new(offers.clone());
    let mut cfg = without_looks(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut request = AddRequest::new(format!("{}/watch/1", page.base));
    request.ask = Ask::Always;
    let id = core.add(request).await.unwrap();
    let asks = |j: &JobView| j.details.awaiting_choice;
    wait_for(&core, id, "the question", asks).await;
    core.shutdown().await.unwrap();
    drop(core);

    // What it offered was only in memory, and its server is not there.
    let core = Core::spawn(cfg).await.unwrap();
    site.set(|url| Err(ExtractError::PlainFile(url.clone())));
    let dead = [a, b, c];
    let others = all_wait(&core, &dead).await;
    assert!(asks(&job(&core, id).await));
    let Err(CoreError::Failed(failure)) = core.choices(id).await else {
        panic!("something to choose from");
    };
    assert_eq!(failure.kind, FailureKind::Network);
    assert!(waits(&job(&core, id).await));

    site.set(offers);
    for server in dead {
        server.revive().await;
    }
    core.resume(others[0]).await.unwrap();
    // By itself, like the others.
    wait_for(&core, id, "the question", asks).await;
    for id in others {
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_does_not_wait_sees_every_job_fail() {
    let dir = temp_dir("network-off");
    let mut cfg = without_looks(&dir);
    cfg.wait_for_network = false;
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 5] = Dead::several();
    let mut ids = Vec::new();
    for server in &dead {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in ids {
        wait_for(&core, id, "a failure", has_failed_alone).await;
    }
    core.shutdown().await.unwrap();
    assert_eq!(network_news(&mut events), [false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_waits_for_the_network_goes_on_after_a_restart() {
    let dir = temp_dir("network-restart");
    let mut cfg = without_looks(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let [a, b, c] = Dead::several();
    let mut ids = Vec::new();
    for server in [&a, &b, &c] {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    core.shutdown().await.unwrap();
    drop(core);

    // Still none: they are tried, and wait again.
    let core = Core::spawn(cfg.clone()).await.unwrap();
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    core.shutdown().await.unwrap();
    drop(core);

    // Told to start nothing by itself, the core pauses them.
    cfg.resume_on_start = false;
    let core = Core::spawn(cfg.clone()).await.unwrap();
    for job in core.list().await.unwrap() {
        assert_eq!(job.state, JobState::Paused);
        assert_eq!(job.details.failure, None);
    }
    core.shutdown().await.unwrap();
    drop(core);

    cfg.resume_on_start = true;
    let core = Core::spawn(cfg).await.unwrap();
    for job in core.list().await.unwrap() {
        assert_eq!(job.state, JobState::Paused, "that was the user's choice");
    }
    for server in [a, b, c] {
        server.revive().await;
    }
    core.resume_all().await.unwrap();
    for id in ids {
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

// ---- with the timetable -----------------------------------------------------

const HOUR: i64 = 60 * 60;

/// Adds a file of each server and waits until all of them wait.
async fn all_wait<const N: usize>(core: &CoreHandle, dead: &[Dead; N]) -> [JobId; N] {
    let mut ids = Vec::new();
    for server in dead {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in &ids {
        wait_for(core, *id, "the wait", waits).await;
    }
    ids.try_into().unwrap()
}

/// How often it was said that everything has finished, and how many downloads
/// had completed when it was said first.
fn ends(events: &mut Receiver<CoreEvent>) -> (usize, usize) {
    let (mut ends, mut completed) = (0, 0);
    while let Ok(event) = events.try_recv() {
        match event {
            CoreEvent::AllFinished(_) => ends += 1,
            CoreEvent::Finished { .. } if ends == 0 => completed += 1,
            _ => {}
        }
    }
    (ends, completed)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_the_network_is_not_finished() {
    let dir = temp_dir("network-finished");
    let mut cfg = without_looks(&dir);
    cfg.timetable = true;
    // The first has ended before the last one shows what it was.
    cfg.max_active = Some(1);
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let dead: [Dead; 3] = Dead::several();
    // In one batch: after the first one alone, everything has finished.
    let requests = dead.iter().map(Dead::file).collect();
    let added = core.add_many(requests).await.unwrap();
    let ids: Vec<JobId> = added.jobs.into_iter().map(Result::unwrap).collect();
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    wait_for_conditions(&mut events, |c| c.no_network).await;
    assert_eq!(ends(&mut events), (0, 0));

    for server in dead {
        server.revive().await;
    }
    core.resume(ids[1]).await.unwrap();
    for id in &ids {
        wait_for(&core, *id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
    assert_eq!(ends(&mut events), (1, 3));
}

#[tokio::test(flavor = "multi_thread")]
async fn pausing_what_waits_for_the_network_finishes_nothing() {
    let dir = temp_dir("network-pause-end");
    let mut cfg = without_looks(&dir);
    cfg.timetable = true;
    let core = Core::spawn(cfg).await.unwrap();
    let dead: [Dead; 3] = Dead::several();
    all_wait(&core, &dead).await;
    let mut events = core.subscribe();
    core.pause_all().await.unwrap();
    while core.conditions().await.unwrap().no_network {
        told(&mut events).await;
    }
    core.shutdown().await.unwrap();
    assert_eq!(ends(&mut events), (0, 0));
}

/// A core that downloads between eight and nine in the evening. It is half
/// past eight on the first day of 1970, in UTC.
async fn in_the_evening(mut cfg: CoreConfig) -> (CoreHandle, Fed) {
    let clock = Fed::new(20 * HOUR + HOUR / 2, |_| 0);
    cfg.timetable = true;
    cfg.clock = Arc::new(clock.clone());
    let core = Core::spawn(cfg).await.unwrap();
    let evening = Slot {
        days: Days::EVERY,
        start: Time::parse("20:00").unwrap(),
        stop: Time::parse("21:00").unwrap(),
        limit: None,
    };
    for change in [Change::Times(vec![evening]), Change::Scheduled(true)] {
        core.change_setting(change).await.unwrap();
    }
    (core, clock)
}

fn waits_for_tomorrow(j: &JobView) -> bool {
    j.state == JobState::Queued
        && !j.details.waits_for_network
        && j.details.starts_at == Some((24 + 20) * HOUR * 1000)
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_network_is_back_the_schedule_still_counts() {
    let dir = temp_dir("network-schedule");
    let (core, clock) = in_the_evening(without_network(&dir)).await;
    let [a, b, by_hand, unasked] = Dead::several();
    let mut request = by_hand.file();
    request.paused = true;
    let at_once = core.add(request).await.unwrap();
    core.start_now(at_once).await.unwrap();
    let mut ids = Vec::new();
    for server in [&a, &b] {
        ids.push(core.add(server.file()).await.unwrap());
    }
    for id in ids.iter().chain([&at_once]) {
        wait_for(&core, *id, "the wait", waits).await;
    }
    clock.pass_to(22 * HOUR).await;
    // That it is too late changes nothing about the wait.
    assert!(waits(&job(&core, ids[0]).await));
    // This one needs no network before tomorrow.
    let later = core.add(unasked.file()).await.unwrap();
    assert!(waits_for_tomorrow(&job(&core, later).await));
    let of_later = unasked.revive().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(core.conditions().await.unwrap().no_network);
    assert_eq!(of_later.all(), [""; 0]);

    by_hand.revive().await;
    wait_for(&core, at_once, "completion", is(JobState::Completed)).await;
    let others = [a.revive().await, b.revive().await];
    for id in &ids {
        assert!(waits_for_tomorrow(&job(&core, *id).await));
    }
    // Nobody has anything to ask of their servers now.
    for heads in &others {
        assert_eq!(heads.all(), [""; 0]);
    }
    clock.pass_to(44 * HOUR).await;
    for id in ids.iter().chain([&later]) {
        wait_for(&core, *id, "completion", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_network_that_is_gone_again_when_the_time_comes_is_noticed() {
    let dir = temp_dir("network-schedule-again");
    let (core, clock) = in_the_evening(without_looks(&dir)).await;
    let [a, b, c, alive] = Dead::several();
    let ids = all_wait(&core, &[a, b, c]).await;
    clock.pass_to(22 * HOUR).await;
    // Another server shows that the network is back.
    let mut request = alive.file();
    request.paused = true;
    let other = core.add(request).await.unwrap();
    alive.revive().await;
    core.start_now(other).await.unwrap();
    wait_for(&core, other, "completion", is(JobState::Completed)).await;
    for id in ids {
        assert!(waits_for_tomorrow(&job(&core, id).await));
    }
    clock.pass_to(44 * HOUR).await;
    for id in ids {
        wait_for(&core, id, "the wait", waits).await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_started_by_hand_that_is_paused_without_a_network_goes_by_the_times_again() {
    let dir = temp_dir("network-start-now");
    let (core, clock) = in_the_evening(without_looks(&dir)).await;
    clock.pass_to(22 * HOUR).await;
    let dead: [Dead; 3] = Dead::several();
    let mut ids = Vec::new();
    for server in &dead {
        let id = core.add(server.file()).await.unwrap();
        assert!(waits_for_tomorrow(&job(&core, id).await));
        core.start_now(id).await.unwrap();
        ids.push(id);
    }
    for id in &ids {
        wait_for(&core, *id, "the wait", waits).await;
    }
    core.pause(ids[0]).await.unwrap();
    core.resume(ids[0]).await.unwrap();
    assert!(waits_for_tomorrow(&job(&core, ids[0]).await));
    // Starting it by hand looks for the network at once.
    let [first, ..] = dead;
    let heads = first.revive().await;
    core.start_now(ids[0]).await.unwrap();
    wait_for(&core, ids[0], "completion", is(JobState::Completed)).await;
    assert!(heads.all()[0].starts_with("HEAD / "));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_a_category_counts_for_its_own_disk() {
    let server = serve(ServerConfig::new(3000 * KIB)).await;
    let gate = server.hold("/file.bin", 0);
    let dir = temp_dir("disk-category");
    let programs = temp_dir("disk-category-programs");
    let disks = Disks::default();
    disks.set(&dir, GIB);
    disks.set(&programs, 9 * MIB);
    let mut cfg = disks.config(&dir);
    cfg.timetable = true;
    let core = Core::spawn(cfg).await.unwrap();
    let category = Category {
        name: "Programs".into(),
        folder: Some(programs.to_path_buf()),
        types: vec!["bin".into()],
        ..Category::default()
    };
    core.change_setting(Change::Categories(vec![category]))
        .await
        .unwrap();
    let mut events = core.subscribe();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    let is_low = |c: &Conditions| c.disk_of(&programs).is_some_and(|disk| disk.is_low());
    let low = wait_for_conditions(&mut events, is_low).await;
    assert_eq!(low.disks.len(), 2);
    assert!(low.disks[0].is_for_new && !low.disks[0].is_low());
    assert!(!low.disks[1].is_for_new);
    gate.open();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert!(done.dest.unwrap().starts_with(&*programs));
    core.shutdown().await.unwrap();
}
