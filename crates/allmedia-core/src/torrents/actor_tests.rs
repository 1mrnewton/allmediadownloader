//! The actor and a torrent whose task is the test: what comes in which order
//! is for the test to say.

#![allow(clippy::unwrap_used)]

use std::net::Ipv4Addr;

use allmedia_extract::Registry;
use allmedia_settings::Limit;
use allmedia_torrent::{
    bencode::Item,
    peer::Block,
    session::{
        Session, SessionConfig, TorrentHandle, TorrentRequest, TorrentState, TorrentStats,
        storage_state,
    },
    storage::{DiskStorage, Note, Owners, Selection, Storage},
};
use tokio::{
    sync::{OwnedMutexGuard, broadcast},
    task::JoinHandle,
};

use super::*;
use crate::{
    Command, CoreHandle,
    fresh::Adds,
    torrents::{
        TorrentFile,
        record::{OnDisk, Proof},
        run::{keep_state, stopped},
        test_dir::TestDir,
    },
};

const PIECE: usize = 16 * 1024;

/// A folder with these files, all of them zeros. A name can have folders.
fn torrent(files: &[(&str, usize)]) -> Metainfo {
    let content = vec![0; files.iter().map(|(_, length)| length).sum()];
    let hashes = content.chunks(PIECE).map(InfoHash::of);
    let hashes: Vec<u8> = hashes.flat_map(|hash| *hash.as_bytes()).collect();
    let entry = |(name, length): &(&str, usize)| {
        Item::dict([
            ("length", Item::from(*length as i64)),
            ("path", Item::list(name.split('/').map(Item::from))),
        ])
    };
    let info = Item::dict([
        ("files", Item::list(files.iter().map(entry))),
        ("name", Item::from("Test")),
        ("piece length", Item::from(PIECE as i64)),
        ("pieces", Item::from(hashes)),
    ]);
    let bytes = [&b"d4:info"[..], &info.encode(), b"e"].concat();
    Metainfo::from_bytes(&bytes).unwrap()
}

/// Everything is in this folder, and nobody else is reached.
fn config(dir: &Path) -> CoreConfig {
    let mut config = CoreConfig::new(dir.join("downloads"));
    config.database = Some(dir.join("jobs.sqlite3"));
    config.torrents.port = Some(0);
    config.torrents.ip = Ipv4Addr::LOCALHOST.into();
    config.torrents.dht = Some(false);
    config
}

struct Stage {
    actor: Actor,
    events: broadcast::Receiver<CoreEvent>,
    config: CoreConfig,
    id: JobId,
    torrent: Metainfo,
    /// What the task of the torrent would hear.
    stop: watch::Receiver<bool>,
    orders: mpsc::UnboundedReceiver<Order>,
    /// The last to go: everything else is in it.
    dir: TestDir,
}

const GENERATION: u64 = 1000;

impl Stage {
    async fn new(name: &str) -> Self {
        Self::with(name, Registry::new()).await
    }

    async fn with(name: &str, extractors: Registry) -> Self {
        let torrent = torrent(&[("a", 40_000), ("b", 30_000)]);
        Self::of(name, torrent, extractors).await
    }

    async fn of(name: &str, torrent: Metainfo, extractors: Registry) -> Self {
        let dir = TestDir::new(name);
        let mut config = config(&dir);
        config.extractors = extractors;
        let (sender, events) = broadcast::channel(1024);
        let mut actor = Actor::load(config.clone(), sender).await.unwrap();
        let file = TorrentFile::Bytes(torrent.to_bytes().into());
        let request = AddRequest {
            paused: true,
            ..AddRequest::torrent(file)
        };
        let id = actor.add(request).await.unwrap();
        let (_, stop) = watch::channel(false);
        let (_, orders) = mpsc::unbounded_channel();
        let mut stage = Self {
            actor,
            events,
            config,
            id,
            torrent,
            stop,
            orders,
            dir,
        };
        stage.begin().await;
        stage
    }

    async fn load(config: &CoreConfig) -> Actor {
        let (events, _) = broadcast::channel(1024);
        Actor::load(config.clone(), events).await.unwrap()
    }

    /// The torrent has a task and downloads.
    async fn begin(&mut self) {
        let (stop, stopped) = watch::channel(false);
        let (orders, ordered) = mpsc::unbounded_channel();
        (self.stop, self.orders) = (stopped, ordered);
        let live = Live {
            generation: GENERATION,
            stop,
            shared: Arc::default(),
            orders,
            handle: None,
            has_files: true,
            again: false,
            told: Instant::now(),
        };
        self.actor.torrents.live.insert(self.id, live);
        let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
        let run = Run {
            generation: GENERATION,
            task,
            phase: Phase::Starting,
            pause_requested: false,
        };
        self.actor.jobs.get_mut(&self.id).unwrap().run = Some(run);
        let state = JobState::Downloading;
        self.actor.set_state(self.id, state).await;
    }

    async fn tell(&mut self, step: Step) {
        let event = Event::Run {
            id: self.id,
            generation: GENERATION,
            step,
        };
        self.actor.torrent_event(event).await;
    }

    fn numbers() -> Numbers {
        Numbers {
            uploaded: 0,
            seeded: Duration::ZERO,
            missing: Some(0),
        }
    }

    /// These pieces are there.
    fn have(&self, pieces: impl IntoIterator<Item = u32>) -> Bitfield {
        let count = self.torrent.info().piece_count();
        let mut have = Bitfield::none(u32::try_from(count).unwrap());
        for piece in pieces {
            have.set(piece);
        }
        have
    }

    async fn complete(&mut self) {
        let have = self.have(0..5);
        self.tell(Step::Complete(Self::numbers(), have)).await;
    }

    async fn end(&mut self, end: End) {
        let files = OnDisk {
            have: Some(self.have(0..5)),
            ..OnDisk::default()
        };
        let last = Last {
            numbers: Some(Self::numbers()),
            files,
            ..Last::default()
        };
        self.tell(Step::Ended(end, last)).await;
    }

    /// Hears that the files of a torrent that was removed have gone.
    async fn gone(&mut self) {
        let gone = async {
            loop {
                let news = self.actor.irx.recv().await.unwrap();
                let is_it = matches!(news, Internal::Torrent(Event::Gone(_)));
                self.actor.internal(news).await;
                if is_it {
                    return;
                }
            }
        };
        tokio::time::timeout(LONG, gone).await.unwrap();
    }

    /// The torrent is complete and does not run, and somebody has changed one
    /// of its files.
    async fn at_rest(&mut self) -> PathBuf {
        self.actor.pause(self.id).await.unwrap();
        self.complete().await;
        self.end(End::Stopped).await;
        assert!(!self.actor.has_live_torrents());
        let dest = self.config.download_dir.join("Test");
        let changed = dest.join("a");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&changed, b"mine").unwrap();
        self.actor.jobs.get_mut(&self.id).unwrap().rec.dest = Some(dest);
        let torrent = self.actor.torrent_mut(self.id).unwrap();
        torrent.origins.set(0, Origin::Whole);
        changed
    }

    fn entry(&self) -> &Entry {
        &self.actor.jobs[&self.id]
    }

    fn is_told_to_stop(&self) -> bool {
        *self.stop.borrow()
    }
}

/// Waits until the files of a torrent that was removed have gone, and the job
/// with them.
async fn until_gone(actor: &mut Actor, id: JobId) {
    let gone = tokio::time::timeout(LONG, async {
        while actor.jobs.contains_key(&id) {
            let news = actor.irx.recv().await.unwrap();
            actor.internal(news).await;
        }
    });
    gone.await.unwrap();
}

#[tokio::test]
async fn a_pause_right_before_the_end_of_the_download_holds() {
    let mut stage = Stage::new("pause-complete").await;
    stage.actor.pause(stage.id).await.unwrap();
    assert!(stage.is_told_to_stop());
    // Said before the task has heard of the pause.
    stage.complete().await;
    stage.end(End::Stopped).await;
    assert_eq!(stage.entry().rec.state, JobState::Completed);
    assert!(stage.entry().is_seeding_paused());
    assert!(!stage.actor.has_live_torrents());

    let Stage {
        actor,
        config,
        id,
        dir: _dir,
        ..
    } = stage;
    drop(actor);
    let mut actor = Stage::load(&config).await;
    actor.begin_torrents().await;
    assert!(actor.jobs[&id].is_seeding_paused());
    assert!(!actor.has_live_torrents());
}

#[tokio::test]
async fn a_pause_that_is_taken_back_right_before_the_end_does_not_hold() {
    let mut stage = Stage::new("pause-back").await;
    stage.actor.pause(stage.id).await.unwrap();
    stage.actor.resume(stage.id).await.unwrap();
    stage.complete().await;
    stage.end(End::Stopped).await;
    assert!(stage.entry().is_seeding());
    // The first task was told to stop, so it has another.
    assert!(stage.actor.has_live_torrents());
    stage.actor.stop_torrents();
}

#[tokio::test]
async fn it_is_not_complete_while_the_session_is_to_hear_of_more_files() {
    let mut stage = Stage::new("complete-early").await;
    let skip = vec![(1, FilePriority::Skip)];
    let dest = stage.config.download_dir.join("Test");
    stage.actor.jobs.get_mut(&stage.id).unwrap().rec.dest = Some(dest);
    let torrent = stage.actor.torrent_mut(stage.id).unwrap();
    torrent.origins.set(1, Origin::Made);
    let set = async |stage: &mut Stage, files| {
        let (reply, answer) = oneshot::channel();
        let command = TorrentCommand::SetFiles(stage.id, files, reply);
        stage.actor.torrent_command(command).await;
        let Some(Order::Files { reply, .. }) = stage.orders.recv().await else {
            panic!("no order")
        };
        reply.send(Ok(())).unwrap();
        answer.await.unwrap().unwrap();
    };
    set(&mut stage, skip).await;
    set(&mut stage, vec![(1, FilePriority::High)]).await;
    // `a` alone, which ends in the third piece.
    let have = stage.have(0..3);
    let few = Step::Complete(Stage::numbers(), have.clone());
    stage.tell(few).await;
    assert_eq!(stage.entry().rec.state, JobState::Downloading);

    // It stops there: the bytes are those of the files that are wanted now.
    stage.actor.pause(stage.id).await.unwrap();
    let files = OnDisk {
        have: Some(have),
        ..OnDisk::default()
    };
    let last = Last {
        numbers: Some(Stage::numbers()),
        files,
        ..Last::default()
    };
    stage.tell(Step::Ended(End::Stopped, last)).await;
    let rec = &stage.entry().rec;
    assert_eq!(rec.state, JobState::Paused);
    let missing = 70_000 - 3 * PIECE as u64;
    assert_eq!(
        (rec.total, rec.downloaded),
        (Some(70_000), 70_000 - missing)
    );
}

#[tokio::test]
async fn a_torrent_is_removed_once() {
    let mut stage = Stage::new("removed-once").await;
    let id = stage.id;
    stage.actor.remove(id, false).await.unwrap();
    let again = stage.actor.remove(id, true).await;
    assert!(matches!(again, Err(CoreError::NoSuchJob(no)) if no == id));
    // The first one said that the files stay.
    assert_eq!(stage.entry().removing, Some(false));
    let mut removed = 0;
    while let Ok(event) = stage.events.try_recv() {
        removed += usize::from(matches!(event, CoreEvent::Removed(_)));
    }
    assert_eq!(removed, 1);
}

/// The look at the files can take long, and the actor does not wait for it. So
/// it can't be the one to say which file stays.
#[tokio::test]
async fn who_removes_a_torrent_that_does_not_run_hears_from_the_one_who_looks() {
    let mut stage = Stage::new("removed-at-rest").await;
    let id = stage.id;
    let (reply, _hears) = oneshot::channel();
    // It runs, and is only told to stop.
    assert!(stage.actor.answer_when_gone(id, true, reply).is_some());
    let changed = stage.at_rest().await;
    let (reply, mut answer) = oneshot::channel();
    assert!(stage.actor.answer_when_gone(id, true, reply).is_none());
    let removals = stage.actor.torrents.hub.kept.removals.clone();
    let held = removals.clone().lock_owned().await;
    stage.actor.remove(id, true).await.unwrap();
    // Gone for everybody but the actor.
    assert!(answer.try_recv().is_err());
    assert!(stage.actor.views().is_empty());
    assert!(stage.actor.has_live_torrents());
    // There is nobody to answer for one that is on its way.
    let (reply, _hears) = oneshot::channel();
    assert!(stage.actor.answer_when_gone(id, true, reply).is_some());
    drop(held);
    let left = answer.await.unwrap().unwrap().left;
    assert_eq!(left, Some(changed.clone()));
    assert!(changed.exists());
    stage.gone().await;
    assert!(!stage.actor.jobs.contains_key(&id));
    assert!(!stage.actor.has_live_torrents());
    assert_eq!(*removals.lock().await, 1);
}

/// The app is killed while somebody still looks at the files, or before the
/// session has closed them.
#[tokio::test]
async fn a_removal_that_was_cut_off_is_ended_by_the_next_start() {
    for is_live in [false, true] {
        let mut stage = Stage::new("removed-cut-off").await;
        let changed = stage.at_rest().await;
        // This one is as the torrent has left it.
        let own = changed.with_file_name("b");
        std::fs::write(&own, [0; 30_000]).unwrap();
        let whole = Proof::of(Note::Whole(&std::fs::metadata(&own).unwrap()));
        let kept = stage.actor.torrents.hub.kept.clone();
        kept.note(stage.id, 1, whole);
        let rec = &mut stage.actor.jobs.get_mut(&stage.id).unwrap().rec;
        rec.filename = Some("Test".into());
        stage.actor.save(stage.id, Part::Destination).await;
        if is_live {
            stage.begin().await;
        }
        let held = kept.removals.clone().lock_owned().await;
        stage.actor.remove(stage.id, true).await.unwrap();
        assert_eq!(stage.actor.torrents.going.is_empty(), is_live);
        let Stage {
            actor,
            config,
            id,
            dir: _dir,
            ..
        } = stage;
        // What it has begun waits for `held`, and gets no further.
        drop(actor);
        assert!(changed.exists() && own.exists());

        let mut actor = Stage::load(&config).await;
        // Nobody sees it any more, and nothing of it is done twice.
        assert!(actor.views().is_empty());
        assert!(matches!(
            actor.remove(id, false).await,
            Err(CoreError::NoSuchJob(_))
        ));
        actor.begin_torrents().await;
        actor.schedule().await;
        assert!(actor.jobs[&id].run.is_none());
        until_gone(&mut actor, id).await;
        assert!(changed.exists() && !own.exists(), "{is_live}");
        assert!(actor.store.get_job(id).await.unwrap().is_none());
        assert!(actor.torrents.hub.kept.metainfo(id).await.is_none());
        drop(actor);
        drop(held);
    }
}

/// The app is killed when the files have gone and the folders they were in have
/// not, or some of both.
#[tokio::test]
async fn the_next_start_deletes_the_folders_of_a_removal_that_was_cut_off() {
    for (kept_back, all) in [(0, true), (1, true), (0, false)] {
        let files = [("x/y/a", 40_000), ("x/b", 30_000), ("z/c", 20_000)];
        let torrent = torrent(&files);
        let mut stage = Stage::of("folders-cut-off", torrent, Registry::new()).await;
        stage.actor.pause(stage.id).await.unwrap();
        stage.end(End::Stopped).await;
        let dest = stage.config.download_dir.join("Test");
        let files = files.map(|(name, length)| (dest.join(name), length));
        let kept = stage.actor.torrents.hub.kept.clone();
        for (at, (path, length)) in files.iter().enumerate() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; *length]).unwrap();
            let whole = Proof::of(Note::Whole(&std::fs::metadata(path).unwrap()));
            kept.note(stage.id, at, whole);
        }
        // They came after the torrent.
        let mine = dest.join("z/mine");
        std::fs::write(&mine, b"mine").unwrap();
        std::fs::create_dir(dest.join("empty")).unwrap();
        let entry = stage.actor.jobs.get_mut(&stage.id).unwrap();
        entry.rec.dest = Some(dest.clone());
        entry.rec.filename = Some("Test".into());
        stage.actor.save(stage.id, Part::Destination).await;
        let held = kept.removals.clone().lock_owned().await;
        stage.actor.remove(stage.id, all).await.unwrap();
        let Stage {
            actor,
            config,
            id,
            dir: _dir,
            ..
        } = stage;
        drop(actor);
        for (path, _) in &files[kept_back..] {
            std::fs::remove_file(path).unwrap();
        }

        let mut actor = Stage::load(&config).await;
        actor.begin_torrents().await;
        until_gone(&mut actor, id).await;
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
        let mut left: Vec<_> = std::fs::read_dir(&dest).unwrap().flatten().collect();
        left.sort_by_key(std::fs::DirEntry::file_name);
        let left: Vec<_> = left.iter().map(std::fs::DirEntry::file_name).collect();
        assert_eq!(left, ["empty", "z"], "{kept_back} {all}");
        drop(held);
    }
}

/// The user has moved a folder of the torrent and linked to where it is now.
#[cfg(unix)]
#[tokio::test]
async fn an_empty_folder_behind_a_link_stays() {
    for all in [false, true] {
        let torrent = torrent(&[("x/y/a", 40_000), ("z/b", 30_000)]);
        let mut stage = Stage::of("folders-linked", torrent, Registry::new()).await;
        stage.actor.pause(stage.id).await.unwrap();
        stage.end(End::Stopped).await;
        let dest = stage.config.download_dir.join("Test");
        let elsewhere = stage.dir.join("elsewhere");
        std::fs::create_dir_all(elsewhere.join("y")).unwrap();
        std::fs::create_dir_all(dest.join("z")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dest.join("x")).unwrap();
        let entry = stage.actor.jobs.get_mut(&stage.id).unwrap();
        entry.rec.dest = Some(dest.clone());
        entry.rec.filename = Some("Test".into());
        stage.actor.remove(stage.id, all).await.unwrap();
        until_gone(&mut stage.actor, stage.id).await;
        assert!(elsewhere.join("y").exists(), "{all}");
        assert!(dest.join("x").is_symlink() && !dest.join("z").exists());
    }
}

/// The torrent had found its files in the folders of somebody else. Which ones
/// those were is known after a restart too.
#[tokio::test]
async fn a_folder_that_was_there_before_the_torrent_stays() {
    let torrent = torrent(&[("x/a", 2 * PIECE), ("x/y/b", 30_000), ("z/c", 20_000)]);
    let info = torrent.info().clone();
    let mut stage = Stage::of("folders-before", torrent, Registry::new()).await;
    let folder = stage.config.download_dir.clone();
    let dest = folder.join("Test");
    std::fs::create_dir_all(dest.join("x/y")).unwrap();
    std::fs::write(dest.join("x/a"), vec![0; 2 * PIECE]).unwrap();
    // The last two files are only wanted later.
    let marks = Marks::all(&info).only(&[0]);
    let never = AtomicBool::new(false);
    let place = place::find(&folder, &info, &marks, &[], &never).unwrap();
    assert!(place.is_adopted);
    let (reply, taken) = oneshot::channel();
    stage.tell(Step::Placed(place, reply)).await;
    assert!(matches!(taken.await.unwrap(), Taken::No));
    let torrent = stage.actor.torrent_mut(stage.id).unwrap();
    torrent.origins.set(1, Origin::Made);
    torrent.origins.set(2, Origin::Made);
    stage.actor.pause(stage.id).await.unwrap();
    stage.end(End::Stopped).await;
    let Stage {
        actor,
        config,
        id,
        dir: _dir,
        ..
    } = stage;
    drop(actor);

    // Both files had their folders, and have gone. So has the one that was
    // there before.
    std::fs::create_dir_all(dest.join("z")).unwrap();
    std::fs::remove_file(dest.join("x/a")).unwrap();
    let mut actor = Stage::load(&config).await;
    actor.remove(id, true).await.unwrap();
    until_gone(&mut actor, id).await;
    assert!(dest.join("x/y").exists());
    assert!(!dest.join("z").exists());
}

/// What was found so far is shown, and before anything was looked at what was
/// known when it was saved last.
#[tokio::test]
async fn a_torrent_whose_files_are_checked_tells_which_bytes_are_there() {
    let mut stage = Stage::new("ranges").await;
    let root = stage.config.download_dir.clone();
    std::fs::create_dir_all(root.join("Test")).unwrap();
    std::fs::write(root.join("Test/a"), [0; 40_000]).unwrap();
    std::fs::write(root.join("Test/b"), [0; 30_000]).unwrap();
    let open = || DiskStorage::open(&root, stage.torrent.info(), Selection::all()).unwrap();
    let (looked, other) = (Arc::new(open()), open());
    for piece in [0, 1, 3] {
        looked.verify(piece).unwrap();
        other.verify(piece).unwrap();
    }
    other.verify(4).unwrap();
    let saved = other.save_state().unwrap();
    stage.actor.jobs.get_mut(&stage.id).unwrap().rec.dest = Some(root.join("Test"));
    let kept = stage.actor.torrents.hub.kept.clone();

    let session = session().await;
    let piece = PIECE as u64;
    let cases = [
        // Broken off after a few pieces.
        (looked, [(0, 2 * piece), (3 * piece, 4 * piece)]),
        (Arc::new(open()), [(0, 2 * piece), (3 * piece, 70_000)]),
    ];
    for (storage, expected) in cases {
        let mut request = TorrentRequest::new(stage.torrent.clone(), storage);
        request.paused = true;
        request.resume = saved.clone();
        let handle = session.add(request).unwrap();
        let state = handle.resume_state().await.unwrap();
        kept.keep_resume(stage.id, state).await;
        let live = stage.actor.torrents.live.get_mut(&stage.id).unwrap();
        live.handle = Some(handle.clone());
        let (reply, details) = oneshot::channel();
        stage.actor.torrent_details(stage.id, reply);
        let details = details.await.unwrap().unwrap();
        let ranges: Vec<_> = details.ranges.iter().map(|r| (r.start, r.end)).collect();
        assert_eq!(ranges, expected);
        handle.stop().await.unwrap();
    }
    session.stop().await;
}

/// A disk can take long for what it is given last, and that would be deleted
/// right after.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_still_to_be_written_is_dropped_if_the_files_go() {
    const FILES: usize = 60;
    // The user removes the torrent when it runs, or has paused it before and
    // it is stopping.
    for (files_go, is_stopping) in [(true, false), (true, true), (false, false)] {
        let mut stage = Stage::new("dropped").await;
        let shared = stage.actor.torrents.live[&stage.id].shared.clone();
        match is_stopping {
            true => stage.actor.pause(stage.id).await.unwrap(),
            false => drop(stage.actor.remove(stage.id, files_go).await.unwrap()),
        }
        assert!(stage.is_told_to_stop());

        let dir = TestDir::new("dropped-files");
        let names: Vec<String> = (0..FILES).map(|at| at.to_string()).collect();
        let files: Vec<_> = names.iter().map(|name| (&**name, PIECE)).collect();
        let torrent = torrent(&files);
        let giver = giver(&dir, &torrent, &files).await;

        // Nothing gets to the disk before the test lets go of this.
        let disk = Arc::new(std::sync::Mutex::new(()));
        let is_slow = disk.clone();
        let owners = Owners::new([], move |_, note| {
            if matches!(note, Note::Making) {
                drop(is_slow.lock().unwrap());
            }
        });
        let root = dir.join("taker");
        let storage = DiskStorage::open_among(&root, torrent.info(), Selection::all(), owners);
        let mut request = TorrentRequest::new(torrent.clone(), storage.unwrap());
        request.peers.push(giver.local_addr());
        let taker = session().await;
        let ending = {
            let held = disk.lock().unwrap();
            let handle = taker.add(request).unwrap();
            let all = (FILES * PIECE) as u64;
            until_torrent(&handle, |stats| stats.downloaded == all);
            let ending = tokio::spawn({
                let handle = handle.clone();
                async move { stopped(&handle, &shared).await }
            });
            if is_stopping {
                until_torrent(&handle, |stats| matches!(stats.state, TorrentState::Paused));
                assert!(handle.stats().buffered > FILES / 2 * PIECE);
                tokio::task::block_in_place(|| {
                    let removed = stage.actor.remove(stage.id, files_go);
                    tokio::runtime::Handle::current().block_on(removed).unwrap();
                });
            }
            // A few are on their way.
            let most = if files_go {
                FILES / 2 * PIECE
            } else {
                usize::MAX
            };
            until_torrent(&handle, |stats| {
                matches!(stats.state, TorrentState::Paused) && stats.buffered < most
            });
            drop(held);
            ending
        };
        assert!(!ending.await.unwrap().unwrap().is_empty());
        let there = std::fs::read_dir(root.join("Test")).unwrap().count();
        match files_go {
            true => assert!(there < FILES / 2, "{there} files were written"),
            false => assert_eq!(there, FILES),
        }
        taker.stop().await;
        giver.stop().await;
    }
}

/// Waits on this thread: it holds what others wait for.
fn until_torrent(handle: &TorrentHandle, is_so: impl Fn(&TorrentStats) -> bool) {
    let since = Instant::now();
    while !is_so(&handle.stats()) {
        assert!(since.elapsed() < LONG, "{:?}", handle.stats());
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One that talks to nobody outside this machine.
async fn session() -> Session {
    let net = allmedia_net::Net::new(&allmedia_net::NetConfig::default()).unwrap();
    let mut config = SessionConfig::new(net);
    config.listen = (Ipv4Addr::LOCALHOST, 0).into();
    config.dht = None;
    Session::start(config).await.unwrap()
}

/// One that has these files of zeros, in `giver` in this folder, and gives
/// them.
async fn giver(dir: &TestDir, torrent: &Metainfo, files: &[(&str, usize)]) -> Session {
    let root = dir.join("giver");
    std::fs::create_dir_all(root.join("Test")).unwrap();
    for (name, length) in files {
        std::fs::write(root.join("Test").join(name), vec![0; *length]).unwrap();
    }
    let giver = session().await;
    let storage = DiskStorage::open(root, torrent.info(), Selection::all()).unwrap();
    let given = giver.add(TorrentRequest::new(torrent.clone(), storage));
    given.unwrap().downloaded().await.unwrap();
    giver
}

#[tokio::test]
async fn one_that_is_added_again_waits_until_the_first_has_gone() {
    let mut stage = Stage::new("again").await;
    let first = stage.id;
    stage.complete().await;
    stage.actor.remove(first, false).await.unwrap();
    let file = TorrentFile::Bytes(stage.torrent.to_bytes().into());
    let second = stage.actor.add(AddRequest::torrent(file)).await.unwrap();
    let is_running = |stage: &Stage| stage.actor.jobs[&second].run.is_some();
    assert!(!is_running(&stage));
    assert_eq!(stage.actor.jobs[&second].rec.state, JobState::Queued);
    // It has closed its files, and now they are looked at.
    stage.end(End::Stopped).await;
    stage.actor.schedule().await;
    assert!(!is_running(&stage));
    stage.gone().await;
    assert!(!stage.actor.jobs.contains_key(&first));
    assert!(is_running(&stage));
    stage.actor.stop_torrents();
}

/// The state of a job, once it is told.
async fn until(events: &mut broadcast::Receiver<CoreEvent>, id: JobId, state: JobState) {
    let told = async {
        loop {
            match events.recv().await {
                Ok(CoreEvent::Changed(job)) if job.id == id => {
                    assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
                    if job.state == state {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => panic!("it has ended"),
                _ => {}
            }
        }
    };
    let told = tokio::time::timeout(LONG, told).await;
    told.unwrap_or_else(|_| panic!("it is not {state:?}"));
}

/// Asks a core for something, and waits for the answer.
async fn ask<T>(
    commands: &mpsc::UnboundedSender<Command>,
    command: impl FnOnce(oneshot::Sender<T>) -> Command,
) -> T {
    let (reply, answer) = oneshot::channel();
    assert!(commands.send(command(reply)).is_ok());
    let answer = tokio::time::timeout(LONG, answer).await;
    answer.expect("an answer").expect("the core is there")
}

#[tokio::test]
async fn nobody_waits_while_the_files_of_a_torrent_are_removed() {
    let extractors = CoreConfig::new(PathBuf::new()).extractors;
    let mut stage = Stage::with("removed-beside", extractors).await;
    let changed = stage.at_rest().await;
    let Stage {
        actor,
        mut events,
        id,
        dir: _dir,
        ..
    } = stage;
    let removals = actor.torrents.hub.kept.removals.clone();
    let held = removals.clone().lock_owned().await;
    let (commands, received) = mpsc::unbounded_channel();
    let running = tokio::spawn(actor.run(received));
    let (reply, mut removed) = oneshot::channel();
    let remove = Command::Remove {
        id,
        delete_files: true,
        reply,
    };
    assert!(commands.send(remove).is_ok());

    // A download starts and ends, and one that has nobody to get it from is
    // paused.
    let server = allmedia_testkit::serve(allmedia_testkit::ServerConfig::new(70_000)).await;
    let request = AddRequest::new(server.url().to_string());
    let add = |request: AddRequest| {
        let adding = Box::new(request.into());
        ask(&commands, |r| Command::Add(Adds::One(adding, r)))
    };
    let file = add(request).await.unwrap().id;
    until(&mut events, file, JobState::Completed).await;
    let other = TorrentFile::Bytes(torrent(&[("c", 50_000)]).to_bytes().into());
    let request = AddRequest::torrent(other);
    let other = add(request).await.unwrap().id;
    until(&mut events, other, JobState::Downloading).await;
    let paused = ask(&commands, |r| Command::Pause(other, r)).await;
    paused.unwrap();
    until(&mut events, other, JobState::Paused).await;

    assert!(removed.try_recv().is_err(), "it was held up");
    assert_eq!(*held, 0);
    drop(held);
    let left = removed.await.unwrap().unwrap().left;
    assert_eq!(left, Some(changed));
    ask(&commands, Command::Shutdown).await.unwrap();
    running.await.unwrap();
}

/// It ends when the files have gone. If that takes too long it gives up, and
/// the job does not come back all the same.
#[tokio::test]
async fn a_shutdown_waits_for_the_files_of_a_torrent_that_was_removed() {
    for gives_up in [false, true] {
        let mut stage = Stage::new("removed-last").await;
        let changed = stage.at_rest().await;
        let kept = stage.actor.torrents.hub.kept.clone();
        let held = kept.removals.clone().lock_owned().await;
        stage.actor.grace = match gives_up {
            true => Duration::ZERO,
            false => LONG,
        };
        stage.actor.remove(stage.id, true).await.unwrap();
        let Stage {
            actor,
            config,
            id,
            dir: _dir,
            ..
        } = stage;
        let (commands, received) = mpsc::unbounded_channel();
        let mut running = tokio::spawn(actor.run(received));
        let (reply, ended) = oneshot::channel();
        assert!(commands.send(Command::Shutdown(reply)).is_ok());
        if gives_up {
            ended.await.unwrap().unwrap();
            running.await.unwrap();
            assert_eq!(*held, 0);
        } else {
            let early = tokio::time::timeout(Duration::from_millis(200), &mut running).await;
            assert!(early.is_err(), "it has ended before the files have gone");
            drop(held);
            ended.await.unwrap().unwrap();
            running.await.unwrap();
            assert_eq!(*kept.removals.lock().await, 1);
        }
        assert!(changed.exists());
        assert!(Stage::load(&config).await.jobs.is_empty());
        assert!(kept.metainfo(id).await.is_none());
    }
}

#[tokio::test]
async fn other_files_before_it_has_a_place_are_for_the_next_run() {
    let mut stage = Stage::new("no-place").await;
    let (reply, answer) = oneshot::channel();
    let files = vec![(1, FilePriority::Skip)];
    let command = TorrentCommand::SetFiles(stage.id, files, reply);
    stage.actor.torrent_command(command).await;
    answer.await.unwrap().unwrap();
    assert!(stage.is_told_to_stop());
    // It has just found one.
    let root = stage.config.download_dir.clone();
    let place = Place {
        dest: root.join("Test"),
        root,
        is_apart: false,
        is_adopted: true,
        resume: Vec::new(),
        folders: Vec::new(),
    };
    let (reply, taken) = oneshot::channel();
    stage.tell(Step::Placed(place, reply)).await;
    assert!(matches!(taken.await, Ok(Taken::Stop)));
    assert_eq!(stage.entry().rec.dest, None);
    stage.tell(Step::Ended(End::Stopped, Last::default())).await;
    // It is its turn again at once.
    assert!(stage.entry().run.is_some());
    assert_eq!(stage.entry().rec.total, Some(40_000));
    stage.actor.stop_torrents();
}

/// What the limiter does with the bytes, and that it divides its rate among
/// all who share it, is tested where it is, with a clock of the test.
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_and_a_file_take_their_bytes_from_the_same_limit() {
    const FILE: usize = 700_000;
    const TORRENT: usize = 900_000;
    let dir = TestDir::new("one-limit");
    let files = [("a", TORRENT)];
    let torrent = torrent(&files);
    let giver = giver(&dir, &torrent, &files).await;
    let server = allmedia_testkit::serve(allmedia_testkit::ServerConfig::new(FILE)).await;

    let config = config(&dir);
    let (sender, mut events) = broadcast::channel(4096);
    let actor = Actor::load(config, sender).await.unwrap();
    let limit = actor.engine.global_limit().clone();
    let (commands, received) = mpsc::unbounded_channel();
    let core = tokio::spawn(actor.run(received));
    let rate = Limit {
        on: true,
        kbs: 4096,
    };
    let (reply, set) = oneshot::channel();
    let _ = commands.send(Command::ChangeSetting(Change::LimitDownload(rate), reply));
    set.await.unwrap().unwrap();
    let peer = giver.local_addr().to_string();
    let magnet = torrent.magnet().with_peer(&peer).to_string();
    let (reply, added) = oneshot::channel();
    let both = [magnet, server.url().to_string()].map(|link| AddRequest::new(link).into());
    let _ = commands.send(Command::Add(Adds::Many(both.into(), reply)));
    let mut left: Vec<JobId> = added.await.unwrap().jobs.into_iter().flatten().collect();
    assert_eq!(left.len(), 2);
    let all = async {
        while !left.is_empty() {
            if let CoreEvent::Changed(job) = events.recv().await.unwrap() {
                assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
                left.retain(|id| *id != job.id || job.state != JobState::Completed);
            }
        }
    };
    let long = Duration::from_secs(60);
    tokio::time::timeout(long, all).await.unwrap();
    // Each byte once, and what the peer said beside the pieces.
    let all = (FILE + TORRENT) as u64;
    let accounted = limit.accounted();
    assert!((all..all + 50_000).contains(&accounted), "{accounted}");
    let (reply, closed) = oneshot::channel();
    let _ = commands.send(Command::Shutdown(reply));
    closed.await.unwrap().unwrap();
    core.await.unwrap();
    giver.stop().await;
}

/// A torrent that is told as complete while the disk still has to flush its
/// files: it does so once the test lets go of `flushes`.
struct Unflushed {
    id: JobId,
    torrent: Metainfo,
    downloads: PathBuf,
    kept: Kept,
    flushes: Option<OwnedMutexGuard<usize>>,
    commands: mpsc::UnboundedSender<Command>,
    running: JoinHandle<()>,
    seeder: CoreHandle,
}

/// For what happens at once, however slow the machine is.
const LONG: Duration = Duration::from_secs(60);

impl Unflushed {
    /// One with so many files of 4 KiB, from another core.
    async fn new(dir: &TestDir, files: usize) -> Self {
        let names: Vec<String> = (0..files).map(|at| format!("{at}")).collect();
        let files: Vec<(&str, usize)> = names.iter().map(|name| (&**name, 4096)).collect();
        let torrent = torrent(&files);
        let has_it = config(&dir.join("seeder"));
        std::fs::create_dir_all(has_it.download_dir.join("Test")).unwrap();
        for name in &names {
            let path = has_it.download_dir.join("Test").join(name);
            std::fs::write(path, [0; 4096]).unwrap();
        }
        let seeder = crate::Core::spawn(has_it).await.unwrap();
        let file = TorrentFile::Bytes(torrent.to_bytes().into());
        let id = seeder.add(AddRequest::torrent(file)).await.unwrap();
        let address = loop {
            let listens = seeder.torrent(id).await.unwrap().listens_at;
            let is_seeding = seeder.list().await.unwrap().iter().any(|job| {
                let torrent = job.details.torrent.as_ref();
                torrent.is_some_and(TorrentFacts::is_seeding)
            });
            match listens.filter(|_| is_seeding) {
                Some(address) => break address,
                None => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };

        let wants_it = config(&dir.join("other"));
        let downloads = wants_it.download_dir.clone();
        let (sender, mut events) = broadcast::channel(1024);
        let mut actor = Actor::load(wants_it, sender).await.unwrap();
        let kept = actor.torrents.hub.kept.clone();
        let flushes = kept.file_flushes.clone().lock_owned().await;
        let magnet = torrent.magnet().with_peer(&address.to_string());
        let request = AddRequest::new(magnet.to_string());
        let id = actor.add(request).await.unwrap();
        let (commands, received) = mpsc::unbounded_channel();
        let running = tokio::spawn(actor.run(received));
        let is_done = |event: &CoreEvent| match event {
            CoreEvent::Changed(job) => {
                assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
                job.id == id && job.state == JobState::Completed
            }
            _ => false,
        };
        let done = async {
            loop {
                match events.recv().await {
                    Ok(event) if is_done(&event) => break,
                    Err(broadcast::error::RecvError::Closed) => panic!("it has ended"),
                    _ => {}
                }
            }
        };
        let done = tokio::time::timeout(LONG, done).await;
        done.expect("it is complete before the disk has its files");
        let this = Self {
            id,
            torrent,
            downloads,
            kept,
            flushes: Some(flushes),
            commands,
            running,
            seeder,
        };
        this.assert_waits();
        this
    }

    fn assert_waits(&self) {
        let flushes = self.flushes.as_deref();
        assert_eq!(flushes, Some(&0), "the disk has begun to flush");
    }

    fn shut_down(&self) -> oneshot::Receiver<Result<(), CoreError>> {
        let (reply, ended) = oneshot::channel();
        assert!(self.commands.send(Command::Shutdown(reply)).is_ok());
        ended
    }

    /// How many pieces the state names that was saved last.
    async fn saved(&self) -> usize {
        let saved = self.kept.resume(self.id).await;
        let state = storage_state(&saved, self.torrent.info_hash()).unwrap();
        let info = self.torrent.info();
        let storage = DiskStorage::open(&self.downloads, info, Selection::all()).unwrap();
        let since = storage.since(&state).unwrap().unwrap();
        since.had().count() as usize
    }
}

/// The disk is slow to say that it has something, and a torrent can have
/// thousands of files.
#[tokio::test]
async fn the_disk_is_not_waited_for_once_for_each_file() {
    const FILES: usize = 600;
    let dir = TestDir::new("many-files");
    let since = Instant::now();
    let mut unflushed = Unflushed::new(&dir, FILES).await;
    let id = unflushed.id;
    // Nor does one who wants other files wait for it.
    let (reply, answer) = oneshot::channel();
    let files = vec![(0, FilePriority::High)];
    let choice = Command::Torrent(TorrentCommand::SetFiles(id, files, reply));
    assert!(unflushed.commands.send(choice).is_ok());
    let answer = tokio::time::timeout(LONG, answer).await;
    answer.expect("the files are chosen").unwrap().unwrap();
    unflushed.assert_waits();

    // A shutdown gives up on a disk that takes too long.
    unflushed.flushes = None;
    let kept = unflushed.kept.clone();
    while *kept.file_flushes.lock().await == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let downloads = unflushed.downloads.clone();
    unflushed.shut_down().await.unwrap().unwrap();
    unflushed.running.await.unwrap();
    unflushed.seeder.shutdown().await.unwrap();

    // Each second, at the end, and for the lists at the beginning.
    let flushes = kept.flushes.load(Ordering::Relaxed) as u64;
    let most = since.elapsed().as_secs() + 4;
    assert!(flushes <= most, "{flushes} for {FILES} files");
    let proofs = kept.proofs(id).await;
    assert_eq!(proofs.len(), FILES);
    assert!(
        proofs
            .values()
            .all(|proof| matches!(proof, Proof::Whole(_)))
    );
    assert_eq!(
        std::fs::read_dir(downloads.join("Test")).unwrap().count(),
        FILES
    );
}

/// Or an older state could take the place of the last one.
#[tokio::test]
async fn a_torrent_ends_after_the_state_that_is_being_saved() {
    let dir = TestDir::new("last-state");
    let mut unflushed = Unflushed::new(&dir, 5).await;
    let mut ended = unflushed.shut_down();
    let early = tokio::time::timeout(Duration::from_millis(200), &mut ended).await;
    assert!(early.is_err(), "it has ended while a state was being saved");
    unflushed.assert_waits();
    unflushed.flushes = None;
    ended.await.unwrap().unwrap();
    let pieces = unflushed.torrent.info().piece_count();
    assert_eq!(unflushed.saved().await, pieces);
    unflushed.running.await.unwrap();
    unflushed.seeder.shutdown().await.unwrap();
}

/// After a power failure a piece of the state that is not right says that
/// somebody has written to the file.
#[tokio::test]
async fn no_state_is_saved_with_pieces_that_the_disk_does_not_have() {
    let dir = TestDir::new("true-state");
    let torrent = torrent(&[("a", 40_000)]);
    let folder = dir.join("downloads");
    let storage = DiskStorage::open(&folder, torrent.info(), Selection::all()).unwrap();
    let storage = Arc::new(storage);
    let write = |index: u32| {
        let block = Block {
            index,
            begin: 0,
            length: PIECE as u32,
        };
        storage.write_block(block, &[0; PIECE]).unwrap();
        assert!(storage.verify(index).unwrap());
        storage.save_state().unwrap()
    };
    let kept = Kept::new(Some(&dir.join("jobs.sqlite3")));
    let id = JobId::new();
    let first = write(0);
    keep_state(&kept, id, first.clone(), &storage).await;
    assert_eq!(kept.resume(id).await, first);

    // The disk can't be made to have this one, for its file has gone.
    let second = write(1);
    std::fs::remove_file(folder.join("Test/a")).unwrap();
    keep_state(&kept, id, second, &storage).await;
    assert_eq!(kept.resume(id).await, first);
}
