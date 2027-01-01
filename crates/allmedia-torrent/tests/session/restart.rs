//! Pauses, ends and new beginnings.

use std::fs;
use std::io::Write;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use allmedia_torrent::InfoHash;
use allmedia_torrent::peer::{Bitfield, Block};
use allmedia_torrent::session::{
    Error, PeerSource, Session, TorrentHandle, TorrentRequest, TorrentState,
};
use allmedia_torrent::storage::{
    self, CheckProgress, DiskStorage, Layout, MemoryStorage, Selection, Storage,
};
use tokio::time::sleep;

use crate::storage_support::{Folder, Torrent, check};
use crate::support::*;

fn film() -> Torrent {
    Torrent::single("film.mkv", 64 * KIB, 4 * 1024 * KIB + 7)
}

#[tokio::test]
async fn nothing_verified_is_downloaded_again() {
    let torrent = film();
    let total = torrent.data.len() as u64;
    let (giver, _, _folder) = seed(&torrent, |request| request.up = rate(3 * 1024 * KIB)).await;
    let folder = Folder::new();

    // With a pause,
    let taker = session().await;
    let mut asked = request(&torrent, &folder);
    asked.peers.push(address(&giver));
    let taken = taker.add(asked).unwrap();
    until(&taken, "a quarter", |stats| stats.pieces_have > 16).await;
    taken.pause().await.unwrap();
    let stats = taken.stats();
    assert!(matches!(stats.state, TorrentState::Paused));
    assert_eq!((stats.peers, stats.is_complete), (0, false));
    sleep(Duration::from_millis(300)).await;
    let paused = taken.stats();
    assert_eq!((paused.downloaded, paused.peers), (stats.downloaded, 0));
    taken.resume().await.unwrap();
    until(&taken, "a half", |stats| stats.pieces_have > 32).await;
    // a stop,
    let state = taken.stop().await.unwrap();
    let first = taken.stats();
    let lost = |stats: &allmedia_torrent::session::TorrentStats, had: u64| {
        stats.downloaded - (stats.bytes_have - had)
    };
    // Blocks of pieces that were not whole, twice at most.
    assert!(lost(&first, 0) <= 40 * 64 * 1024, "{first:?}");

    // a start with the state,
    let mut asked = request(&torrent, &folder);
    asked.peers.push(address(&giver));
    asked.resume = state;
    let taken = taker.add(asked).unwrap();
    let again = until(&taken, "checked", |stats| stats.bytes_wanted > 0).await;
    assert!(again.bytes_have >= first.bytes_have);
    assert_eq!(again.total_downloaded, first.downloaded + again.downloaded);
    until(&taken, "three quarters", |stats| stats.pieces_have > 48).await;
    // an end without warning,
    drop(taker);
    let second = taken.stats();
    assert_no_tasks_but(&giver).await;

    // and a start without the state.
    let taker = session().await;
    let taken = taker.add(request(&torrent, &folder)).unwrap();
    let third = until(&taken, "checked", |stats| stats.bytes_wanted > 0).await;
    assert!(
        third.bytes_have >= second.bytes_have,
        "{third:?} {second:?}"
    );
    let peers = [address(&giver)];
    taken.add_peers(PeerSource::Caller, peers).await.unwrap();
    downloaded(&taken).await;
    let stats = taken.stats();
    assert_eq!(stats.downloaded - stats.wasted, total - third.bytes_have);
    println!(
        "{} bytes for a torrent of {total}",
        first.downloaded + second.downloaded + stats.downloaded
    );

    // Complete, with the state and without it: not a byte.
    let mut state = taken.stop().await.unwrap();
    for _ in 0..2 {
        let mut asked = request(&torrent, &folder);
        asked.peers.push(address(&giver));
        asked.resume = std::mem::take(&mut state);
        let taken = taker.add(asked).unwrap();
        downloaded(&taken).await;
        assert_eq!(taken.stats().downloaded, 0);
        taken.stop().await.unwrap();
    }
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

/// The files of the session that was dropped are free: what ran for it on
/// other threads is done.
async fn assert_no_tasks_but(giver: &allmedia_torrent::session::Session) {
    let handle = &giver.torrents()[0];
    until(handle, "alone", |stats| stats.peers == 0).await;
    sleep(Duration::from_millis(50)).await;
}

#[tokio::test]
async fn paused_from_the_start() {
    let torrent = film();
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut asked = request(&torrent, &folder);
    asked.peers.push(address(&giver));
    asked.paused = true;
    // What was known stays known, though nobody has looked.
    asked.resume = b"nonsense".to_vec();
    let taken = taker.add(asked).unwrap();
    sleep(Duration::from_millis(300)).await;
    let stats = taken.stats();
    assert!(matches!(stats.state, TorrentState::Paused), "{stats:?}");
    assert_eq!((stats.downloaded, stats.is_complete), (0, false));
    assert!(taken.pieces().await.unwrap().is_none());
    taken.resume_state().await.unwrap();
    taken.resume().await.unwrap();
    downloaded(&taken).await;
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

#[tokio::test]
async fn a_state_that_nobody_looked_at_stays_as_it_was() {
    let torrent = film();
    let (giver, given, folder) = seed(&torrent, |_| {}).await;
    let state = given.stop().await.unwrap();
    let mut asked = request(&torrent, &folder);
    asked.resume = state.clone();
    asked.paused = true;
    let given = giver.add(asked).unwrap();
    assert_eq!(given.resume_state().await.unwrap(), state);
    assert_eq!(given.stop().await.unwrap(), state);
    // Nor is it lost when the end comes in the middle of the first look.
    for _ in 0..10 {
        let mut asked = request(&torrent, &folder);
        asked.resume = state.clone();
        let given = giver.add(asked).unwrap();
        assert_eq!(given.stop().await.unwrap(), state);
    }
    stop([giver]).await;
}

#[tokio::test]
async fn a_state_with_counters_at_their_end_does_no_harm() {
    let torrent = film();
    let (giver, given, folder) = seed(&torrent, |_| {}).await;
    let mut state = given.stop().await.unwrap();
    // Sent, received and the seconds of seeding, and the hash of it all.
    let end = state.len() - InfoHash::LEN;
    state[32..56].fill(0xff);
    let hash = InfoHash::of(&state[..end]);
    state[end..].copy_from_slice(hash.as_bytes());
    let mut asked = request(&torrent, &folder);
    asked.resume = state.clone();
    let given = giver.add(asked).unwrap();
    downloaded(&given).await;

    let other = Folder::new();
    let taker = session().await;
    let mut asked = request(&torrent, &other);
    asked.peers.push(address(&giver));
    let taken = taker.add(asked).unwrap();
    downloaded(&taken).await;
    let total = torrent.data.len() as u64;
    let stats = until(&given, "all sent", |stats| stats.uploaded == total).await;
    assert_eq!(stats.total_uploaded, u64::MAX);
    assert_eq!(stats.total_downloaded, u64::MAX);
    let last = given.stop().await.unwrap();
    assert_eq!(last[..56], state[..56]);
    stop([giver, taker]).await;
    assert_same(&torrent, &other);
}

#[tokio::test]
async fn a_check_can_be_broken_off() {
    let torrent = Torrent::single("large", 64 * KIB, 40 * 1024 * KIB);
    let folder = Folder::new();
    torrent.save(&folder.root());
    let session = session().await;
    let handle = session.add(request(&torrent, &folder)).unwrap();
    until(&handle, "checking", |stats| {
        matches!(stats.state, TorrentState::Checking { .. })
    })
    .await;
    for _ in 0..5 {
        handle.pause().await.unwrap();
        assert!(matches!(handle.stats().state, TorrentState::Paused));
        handle.resume().await.unwrap();
        sleep(Duration::from_millis(5)).await;
    }
    downloaded(&handle).await;
    assert_eq!(
        handle.stats().pieces_have,
        torrent.info.piece_count() as u32
    );
    stop([session]).await;
}

#[tokio::test]
async fn a_torrent_fails_with_its_disk_and_goes_on_when_that_is_better() {
    let torrent = film();
    let (giver, _, _folder) = seed(&torrent, |request| request.up = rate(4 * 1024 * KIB)).await;
    let folder = Folder::new();
    // A folder stands where the file has to be.
    let path = folder.root().join("film.mkv");
    let mut asked = request(&torrent, &folder);
    fs::create_dir(&path).unwrap();
    let taker = session().await;
    asked.peers.push(address(&giver));
    let taken = taker.add(asked).unwrap();
    let error = taken.downloaded().await;
    assert!(matches!(error, Err(Error::Storage(_))), "{error:?}");
    assert!(matches!(taken.stats().state, TorrentState::Failed(_)));
    assert_eq!(taken.stats().peers, 0);

    fs::remove_dir(&path).unwrap();
    taken.resume().await.unwrap();
    until(&taken, "going on", |stats| stats.pieces_have > 9).await;
    downloaded(&taken).await;
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

#[tokio::test]
async fn what_the_storage_saved_will_do_as_well() {
    let torrent = film();
    let folder = Folder::new();
    torrent.save(&folder.root());
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    check(&storage);
    let state = storage.save_state().unwrap();
    // A change that only another check would find.
    let path = folder.root().join("film.mkv");
    let file = fs::File::options().write(true).open(path).unwrap();
    let time = file.metadata().unwrap().modified().unwrap();
    (&file).write_all(b"not a film").unwrap();
    file.set_modified(time).unwrap();
    drop(file);

    let session = session().await;
    let mut asked = request(&torrent, &folder);
    asked.resume = state;
    let handle = session.add(asked).unwrap();
    let stats = until(&handle, "looked at", |stats| stats.bytes_wanted > 0).await;
    assert!(stats.is_complete, "{stats:?}");
    assert_eq!((stats.total_uploaded, stats.total_downloaded), (0, 0));
    drop(handle);
    stop([session]).await;
}

/// A storage that looks at no piece before the gate is open, and finds the
/// first one wrong.
#[derive(Debug)]
struct Gated {
    memory: MemoryStorage,
    /// A check of all pieces waits at the gate once it has come so far.
    check_waits_at: Option<u32>,
    is_open: Mutex<bool>,
    opened: Condvar,
}

impl Storage for Gated {
    fn layout(&self) -> &Layout {
        self.memory.layout()
    }

    fn have(&self) -> Bitfield {
        self.memory.have()
    }

    fn wanted(&self) -> Bitfield {
        self.memory.wanted()
    }

    fn set_selection(&self, selection: Selection) -> Result<(), storage::Error> {
        self.memory.set_selection(selection)
    }

    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), storage::Error> {
        self.memory.write_block(block, data)
    }

    fn read_block(&self, block: Block) -> Result<Vec<u8>, storage::Error> {
        self.memory.read_block(block)
    }

    fn verify(&self, piece: u32) -> Result<bool, storage::Error> {
        self.wait();
        Ok(piece > 0 && self.memory.verify(piece)?)
    }

    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, storage::Error> {
        let mut progress = |at: CheckProgress| {
            progress(at);
            if self.check_waits_at == Some(at.done) {
                self.wait();
            }
        };
        self.memory.check(&mut progress, cancel)
    }
}

impl Gated {
    fn new(torrent: &Torrent) -> Arc<Self> {
        Arc::new(Self {
            memory: MemoryStorage::new(&torrent.info, Selection::all()).unwrap(),
            check_waits_at: None,
            is_open: Mutex::new(false),
            opened: Condvar::new(),
        })
    }

    /// Gets all bytes of the torrent from `giver`, and looks at none.
    async fn filled(
        self: &Arc<Self>,
        torrent: &Torrent,
        giver: &Session,
    ) -> (Session, TorrentHandle) {
        let as_storage: Arc<dyn Storage> = self.clone();
        let mut request = TorrentRequest::new(metainfo(torrent, &[]), as_storage);
        request.peers.push(address(giver));
        let taker = session().await;
        let taken = taker.add(request).unwrap();
        let all = torrent.info.total_length();
        until(&taken, "all", |stats| stats.downloaded == all).await;
        assert_eq!(taken.stats().bytes_have, 0);
        (taker, taken)
    }

    fn wait(&self) {
        let is_open = self.is_open.lock().unwrap();
        let wait = self.opened.wait_while(is_open, |is_open| !*is_open);
        drop(wait.unwrap());
    }

    fn open(&self) {
        *self.is_open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

/// Opens the gate at the end, also if the test fails: a thread that waited at
/// it for good would not let the test end.
struct OpensAtTheEnd(Arc<Gated>);

impl Drop for OpensAtTheEnd {
    fn drop(&mut self) {
        self.0.open();
    }
}

#[tokio::test]
async fn what_is_checked_while_it_stops_is_told_too() {
    let torrent = Torrent::single("a", 32 * KIB, 128 * KIB);
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let storage = Gated::new(&torrent);
    let _opens = OpensAtTheEnd(storage.clone());
    let (taker, taken) = storage.filled(&torrent, &giver).await;
    let stopping = tokio::spawn({
        let taken = taken.clone();
        async move { taken.stop().await }
    });
    until(&taken, "stopping", |stats| {
        matches!(stats.state, TorrentState::Paused)
    })
    .await;
    storage.open();
    stopping.await.unwrap().unwrap();
    assert_eq!(storage.have().count(), 3);
    let stats = taken.stats();
    assert_eq!((stats.bytes_have, stats.pieces_have), (96 * KIB as u64, 3));
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_check_tells_what_it_has_found_so_far() {
    const PIECE: usize = 16 * KIB;
    let torrent = Torrent::single("a", PIECE, 8 * PIECE);
    let storage = Gated::new(&torrent);
    let mut storage = Arc::into_inner(storage).unwrap();
    storage.check_waits_at = Some(5);
    for (piece, bytes) in torrent.data.chunks(PIECE).enumerate() {
        let block = Block {
            index: piece as u32,
            begin: 0,
            length: PIECE as u32,
        };
        // The third is damaged.
        let bytes = if piece == 2 { &[1; PIECE] } else { bytes };
        storage.write_block(block, bytes).unwrap();
    }
    let storage = Arc::new(storage);
    let _opens = OpensAtTheEnd(storage.clone());
    let as_storage: Arc<dyn Storage> = storage.clone();
    let session = session().await;
    let request = TorrentRequest::new(metainfo(&torrent, &[]), as_storage);
    let handle = session.add(request).unwrap();
    until(&handle, "five pieces", |stats| {
        matches!(stats.state, TorrentState::Checking { done: 5, .. })
    })
    .await;
    let found = handle.pieces().await.unwrap().unwrap();
    assert_eq!(found.iter().collect::<Vec<_>>(), [0, 1, 3, 4]);
    // So it does when it was broken off.
    handle.pause().await.unwrap();
    assert_eq!(handle.pieces().await.unwrap(), Some(found));
    storage.open();
    handle.resume().await.unwrap();
    until(&handle, "the end", |stats| stats.pieces_have == 7).await;
    stop([session]).await;
}

#[tokio::test]
async fn what_waits_for_the_disk_is_not_written_if_the_files_are_to_go() {
    const PIECES: usize = 40;
    let torrent = Torrent::single("a", 32 * KIB, PIECES * 32 * KIB);
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    // The second time somebody has stopped it before, and it still writes.
    for is_stopping in [false, true] {
        let storage = Gated::new(&torrent);
        let _opens = OpensAtTheEnd(storage.clone());
        let (taker, taken) = storage.filled(&torrent, &giver).await;
        let stopping = is_stopping.then(|| {
            let taken = taken.clone();
            tokio::spawn(async move { taken.stop().await })
        });
        if is_stopping {
            until(&taken, "stopping", |stats| {
                matches!(stats.state, TorrentState::Paused)
            })
            .await;
            assert!(taken.stats().buffered > PIECES / 2 * 32 * KIB);
        }
        let ending = tokio::spawn({
            let taken = taken.clone();
            async move { taken.discard().await }
        });
        until(&taken, "ending", |stats| {
            // A few are on their way to the disk.
            matches!(stats.state, TorrentState::Paused) && stats.buffered < PIECES / 2 * 32 * KIB
        })
        .await;
        storage.open();
        // It still says what is there: whoever deletes the files goes by that.
        let state = ending.await.unwrap().unwrap();
        assert!(!state.is_empty());
        if let Some(stopping) = stopping {
            assert_eq!(stopping.await.unwrap().unwrap(), state);
        }
        let written = storage.have().count();
        assert!(written < PIECES as u32 / 2, "{written} pieces were written");
        taker.stop().await;
    }
    giver.stop().await;
}
