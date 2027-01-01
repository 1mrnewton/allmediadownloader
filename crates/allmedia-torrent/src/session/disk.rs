//! Work with the disk, off the async threads and a few jobs at a time.

use std::collections::{HashMap, VecDeque};
use std::future::pending;
use std::sync::Arc;

use tokio::sync::{Semaphore, oneshot};
use tokio::task::{JoinSet, spawn_blocking};

use super::TorrentStorage;
use crate::peer::{Bitfield, Block};
use crate::picker::PeerKey;
use crate::storage;

/// How many jobs of one torrent run at a time, at most.
const MOST_JOBS: usize = 4;

/// How many jobs run at a time in all torrents of a session.
///
/// A look through all files of a torrent can take minutes. Such checks have
/// places of their own, or a few of them would leave no thread to all other
/// torrents, and these could not even end.
#[derive(Debug, Clone)]
pub(super) struct Places {
    jobs: Arc<Semaphore>,
    checks: Arc<Semaphore>,
}

impl Places {
    /// So many for jobs, and half as many for checks.
    pub(super) fn new(jobs: usize) -> Self {
        let jobs = jobs.clamp(1, Semaphore::MAX_PERMITS);
        Self {
            jobs: Arc::new(Semaphore::new(jobs)),
            checks: Arc::new(Semaphore::new(jobs.div_ceil(2))),
        }
    }
}

/// Held by whoever wants the result of a check. A check that waits for its
/// place gives up waiting when this is dropped.
#[derive(Debug)]
pub(super) struct Interest {
    _sender: oneshot::Sender<()>,
}

/// A block and its bytes.
type Filled = (Block, Vec<u8>);

/// What a job of [`Disk::apart`], [`Disk::alone`] or [`Disk::check`] is.
type Work<T> = Box<dyn FnOnce(&TorrentStorage) -> T + Send>;

/// What has become of a job.
#[derive(Debug)]
pub(super) enum Done<T> {
    /// Blocks of a piece have been written. If it was the last of them, the
    /// piece has been checked, and is good or not.
    Written {
        piece: u32,
        result: Result<Option<bool>, storage::Error>,
    },
    /// Blocks for a peer.
    Read {
        peer: PeerKey,
        result: Result<Vec<Filled>, storage::Error>,
    },
    /// The result of any other work.
    Other(T),
    /// A job broke off.
    Crashed,
}

/// Which job it is, for the books. It comes back even if the job breaks off.
#[derive(Clone, Copy)]
enum Kind {
    /// So many bytes of this piece.
    Piece(u32, usize),
    Read,
    Alone,
    Apart,
}

/// Blocks of one piece that wait to be written. They are written in the
/// order they came, and never by two jobs at once: when a piece is started
/// over, the newer bytes must win.
#[derive(Default)]
struct Pending {
    blocks: Vec<Filled>,
    /// The last block has come, so the piece is to be checked.
    complete: bool,
    is_running: bool,
    is_queued: bool,
}

enum Task<T> {
    Piece(u32),
    Read(PeerKey, Vec<Block>),
    Alone(Work<T>),
    Check(Work<T>, oneshot::Receiver<()>),
}

/// The jobs of one torrent. `T` is what the special ones give.
pub(super) struct Disk<T> {
    storage: TorrentStorage,
    /// Shared by all torrents of the session.
    places: Places,
    jobs: JoinSet<(Kind, Done<T>)>,
    queue: VecDeque<Task<T>>,
    pieces: HashMap<u32, Pending>,
    /// Bytes that wait to be written or are being written.
    waiting: usize,
    /// Jobs that run, without those that run [`apart`](Self::apart).
    running: usize,
    /// One that runs by itself does so now.
    is_alone: bool,
}

impl<T: Send + 'static> Disk<T> {
    pub(super) fn new(storage: TorrentStorage, places: Places) -> Self {
        Self {
            storage,
            places,
            jobs: JoinSet::new(),
            queue: VecDeque::new(),
            pieces: HashMap::new(),
            waiting: 0,
            running: 0,
            is_alone: false,
        }
    }

    /// The pieces that the storage knows to be there.
    pub(super) fn have(&self) -> Bitfield {
        self.storage.get().have()
    }

    /// How many bytes wait to be written.
    pub(super) fn waiting(&self) -> usize {
        self.waiting
    }

    /// True if nothing is left to do.
    pub(super) fn is_idle(&self) -> bool {
        self.jobs.is_empty() && self.queue.is_empty()
    }

    /// Writes a block. `complete` if it was the last one of its piece, which
    /// is then checked.
    pub(super) fn write(&mut self, block: Block, data: Vec<u8>, complete: bool) {
        self.waiting += data.len();
        let piece = self.pieces.entry(block.index).or_default();
        piece.blocks.push((block, data));
        piece.complete |= complete;
        if !piece.is_running && !piece.is_queued {
            piece.is_queued = true;
            self.queue.push_back(Task::Piece(block.index));
        }
        self.start();
    }

    /// Reads blocks for a peer.
    pub(super) fn read(&mut self, peer: PeerKey, blocks: Vec<Block>) {
        self.queue.push_back(Task::Read(peer, blocks));
        self.start();
    }

    /// Runs `work` after everything asked for so far and before everything
    /// that comes later.
    pub(super) fn alone(&mut self, work: impl FnOnce(&TorrentStorage) -> T + Send + 'static) {
        self.queue.push_back(Task::Alone(Box::new(work)));
        self.start();
    }

    /// Like [`alone`](Self::alone), for a look through all files. If the
    /// interest is dropped before that begins, `work` runs at once: it has to
    /// see that nobody wants it any more.
    pub(super) fn check(
        &mut self,
        work: impl FnOnce(&TorrentStorage) -> T + Send + 'static,
    ) -> Interest {
        let (sender, is_unwanted) = oneshot::channel();
        self.queue
            .push_back(Task::Check(Box::new(work), is_unwanted));
        self.start();
        Interest { _sender: sender }
    }

    /// Runs `work` beside everything else, at once.
    pub(super) fn apart(&mut self, work: impl FnOnce(&TorrentStorage) -> T + Send + 'static) {
        self.spawn(Kind::Apart, None, move |storage| Done::Other(work(storage)));
    }

    /// Forgets what has not begun, with works to be done
    /// [`alone`](Self::alone) and checks.
    pub(super) fn clear(&mut self) {
        self.queue.clear();
        self.pieces.retain(|_, piece| {
            for (_, data) in piece.blocks.drain(..) {
                self.waiting -= data.len();
            }
            piece.complete = false;
            piece.is_queued = false;
            piece.is_running
        });
    }

    fn start(&mut self) {
        while self.running < MOST_JOBS && !self.is_alone {
            // It waits until those before it are done.
            let is_next_alone =
                matches!(self.queue.front(), Some(Task::Alone(_) | Task::Check(..)));
            if is_next_alone && self.running > 0 {
                return;
            }
            let Some(task) = self.queue.pop_front() else {
                return;
            };
            match task {
                Task::Piece(index) => {
                    let Some(piece) = self.pieces.get_mut(&index) else {
                        continue;
                    };
                    piece.is_queued = false;
                    piece.is_running = true;
                    let blocks = std::mem::take(&mut piece.blocks);
                    let complete = std::mem::take(&mut piece.complete);
                    let bytes = blocks.iter().map(|(_, data)| data.len()).sum();
                    let kind = Kind::Piece(index, bytes);
                    self.spawn(kind, None, move |storage| Done::Written {
                        piece: index,
                        result: write(storage, index, &blocks, complete),
                    });
                }
                Task::Read(peer, blocks) => {
                    self.spawn(Kind::Read, None, move |storage| {
                        let storage = storage.get();
                        let read = |block| Ok((block, storage.read_block(block)?));
                        let result = blocks.into_iter().map(read).collect();
                        Done::Read { peer, result }
                    });
                }
                Task::Alone(work) => {
                    self.is_alone = true;
                    self.spawn(Kind::Alone, None, move |storage| Done::Other(work(storage)));
                }
                Task::Check(work, is_unwanted) => {
                    self.is_alone = true;
                    let is_unwanted = Some(is_unwanted);
                    self.spawn(Kind::Alone, is_unwanted, move |storage| {
                        Done::Other(work(storage))
                    });
                }
            }
            self.running += 1;
        }
    }

    /// `is_unwanted` is there for a check, and ends when nobody wants it.
    fn spawn(
        &mut self,
        kind: Kind,
        is_unwanted: Option<oneshot::Receiver<()>>,
        work: impl FnOnce(&TorrentStorage) -> Done<T> + Send + 'static,
    ) {
        let storage = self.storage.clone();
        let Places { jobs, checks } = self.places.clone();
        self.jobs.spawn(async move {
            let permit = match is_unwanted {
                None => jobs.acquire_owned().await.ok(),
                Some(is_unwanted) => tokio::select! {
                    permit = checks.acquire_owned() => permit.ok(),
                    _ = is_unwanted => None,
                },
            };
            let job = spawn_blocking(move || {
                // Given back when the work is done, also if nobody waits for
                // it any more.
                let _permit = permit;
                work(&storage)
            });
            (kind, job.await.unwrap_or(Done::Crashed))
        });
    }

    /// Waits for the next job to end. Never comes back while there is none.
    /// If the future is dropped nothing is lost.
    pub(super) async fn next(&mut self) -> Done<T> {
        let (kind, done) = match self.jobs.join_next().await {
            Some(Ok(finished)) => finished,
            // The task around a job does nothing that could break off.
            Some(Err(_)) => return Done::Crashed,
            None => pending().await,
        };
        match kind {
            Kind::Piece(index, bytes) => {
                self.waiting -= bytes;
                self.running -= 1;
                if let Some(piece) = self.pieces.get_mut(&index) {
                    piece.is_running = false;
                    if piece.blocks.is_empty() {
                        self.pieces.remove(&index);
                    } else {
                        // At the front: what came meanwhile may be older than
                        // a work that waits to be alone.
                        piece.is_queued = true;
                        self.queue.push_front(Task::Piece(index));
                    }
                }
            }
            Kind::Read => self.running -= 1,
            Kind::Alone => {
                self.running -= 1;
                self.is_alone = false;
            }
            Kind::Apart => {}
        }
        self.start();
        done
    }
}

/// Writes blocks of one piece, and checks the piece if it is `complete`.
fn write(
    storage: &TorrentStorage,
    piece: u32,
    blocks: &[Filled],
    complete: bool,
) -> Result<Option<bool>, storage::Error> {
    let storage = storage.get();
    for (block, data) in blocks {
        match storage.write_block(*block, data) {
            // The check below will say that it is good.
            Ok(()) | Err(storage::Error::AlreadyVerified(_)) => {}
            Err(error) => return Err(error),
        }
    }
    complete.then(|| storage.verify(piece)).transpose()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::bencode::Item;
    use crate::storage::{MemoryStorage, Selection, Storage};
    use crate::{Info, InfoHash};

    const PIECE: usize = 32 * 1024;

    /// Pieces of 32 KiB in which every byte is the number of the piece.
    fn disk(pieces: u8) -> (Disk<&'static str>, Arc<MemoryStorage>) {
        let hashes = (0..pieces).flat_map(|piece| *InfoHash::of(&[piece; PIECE]).as_bytes());
        let info = Item::dict([
            ("length", Item::from(i64::from(pieces) * PIECE as i64)),
            ("name", Item::from("a")),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes.collect::<Vec<u8>>())),
        ]);
        let info = Info::from_bytes(&info.encode()).unwrap();
        let storage = Arc::new(MemoryStorage::new(&info, Selection::all()).unwrap());
        (Disk::new(storage.clone().into(), Places::new(2)), storage)
    }

    fn half(piece: u8, second: bool) -> Block {
        Block {
            index: u32::from(piece),
            begin: if second { PIECE as u32 / 2 } else { 0 },
            length: PIECE as u32 / 2,
        }
    }

    async fn all(disk: &mut Disk<&'static str>) -> Vec<String> {
        let mut done = Vec::new();
        while !disk.is_idle() {
            done.push(match disk.next().await {
                Done::Written { piece, result } => format!("{piece} {:?}", result.unwrap()),
                Done::Read { peer, result } => format!("{peer}: {}", result.unwrap().len()),
                Done::Other(name) => name.to_owned(),
                Done::Crashed => "crashed".to_owned(),
            });
        }
        done
    }

    #[tokio::test]
    async fn a_piece_is_checked_once_after_its_last_block() {
        let (mut disk, storage) = disk(9);
        for piece in 0..9 {
            // The first time with bytes that are wrong, as if it had been
            // started over: the later ones have to win.
            disk.write(half(piece, false), vec![99; PIECE / 2], false);
            disk.write(half(piece, false), vec![piece; PIECE / 2], false);
            disk.write(half(piece, true), vec![piece; PIECE / 2], true);
        }
        assert_eq!(disk.waiting(), 9 * PIECE * 3 / 2);
        let done = all(&mut disk).await;
        for piece in 0..9 {
            let good = format!("{piece} Some(true)");
            assert_eq!(done.iter().filter(|done| **done == good).count(), 1);
        }
        assert!(storage.have().is_all());
        assert_eq!((disk.waiting(), disk.running), (0, 0));
        assert!(disk.pieces.is_empty());

        disk.read(PeerKey(3), vec![half(1, true), half(2, false)]);
        assert_eq!(all(&mut disk).await, ["peer 3: 2"]);
    }

    #[tokio::test]
    async fn work_that_is_done_alone_has_a_before_and_an_after() {
        let (mut disk, _) = disk(6);
        let before = Arc::new(Mutex::new(None));
        for piece in 0..6 {
            disk.write(half(piece, false), vec![piece; PIECE / 2], false);
        }
        for piece in 0..3 {
            disk.write(half(piece, true), vec![piece; PIECE / 2], true);
        }
        let note = before.clone();
        disk.alone(move |storage| {
            *note.lock().unwrap() = Some(storage.get().have().count());
            "alone"
        });
        for piece in 3..6 {
            disk.read(PeerKey(1), vec![half(piece - 3, true)]);
        }
        let done = all(&mut disk).await;
        assert_eq!(*before.lock().unwrap(), Some(3));
        let at = done.iter().position(|done| done == "alone").unwrap();
        assert!(
            done[..at].iter().all(|done| !done.starts_with("peer")),
            "{done:?}"
        );
        assert!(
            done[at + 1..].iter().all(|done| done.starts_with("peer")),
            "{done:?}"
        );
    }

    #[tokio::test]
    async fn what_has_not_begun_can_be_dropped() {
        let (mut disk, storage) = disk(200);
        for piece in 0..200 {
            disk.write(half(piece, false), vec![piece; PIECE / 2], false);
            disk.write(half(piece, true), vec![piece; PIECE / 2], true);
        }
        disk.alone(|_| "never");
        disk.clear();
        let done = all(&mut disk).await;
        assert!(done.len() <= MOST_JOBS && !done.contains(&"never".to_owned()));
        assert_eq!((disk.waiting(), disk.running, disk.pieces.len()), (0, 0, 0));
        assert!(storage.have().count() <= MOST_JOBS as u32);
        // And it goes on.
        disk.alone(|_| "later");
        assert_eq!(all(&mut disk).await, ["later"]);
    }

    #[tokio::test]
    async fn checks_do_not_hold_up_others() {
        // One place for jobs and one for checks.
        let places = Places::new(1);
        let mut disks: Vec<_> = (0..3)
            .map(|_| {
                let (mut disk, _) = disk(1);
                disk.places = places.clone();
                disk
            })
            .collect();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let (begin, begun) = oneshot::channel();
        let _interest = disks[0].check(move |_| {
            begin.send(()).unwrap();
            // Until the test says so.
            let _ = finished.recv();
            "checked"
        });
        begun.await.unwrap();
        // The torrent itself can be asked what it knows, and others work.
        disks[0].apart(|_| "saved");
        assert!(matches!(disks[0].next().await, Done::Other("saved")));
        disks[1].write(half(0, false), vec![0; PIECE / 2], false);
        disks[1].write(half(0, true), vec![0; PIECE / 2], true);
        disks[1].alone(|_| "alone");
        let done = all(&mut disks[1]).await;
        assert_eq!(done, ["0 None", "0 Some(true)", "alone"]);

        // A second check has to wait, but not when nobody wants it.
        let interest = disks[2].check(|_| "given up");
        disks[2].apart(|_| "saved");
        assert!(matches!(disks[2].next().await, Done::Other("saved")));
        assert!(!disks[2].is_idle());
        drop(interest);
        assert_eq!(all(&mut disks[2]).await, ["given up"]);
        finish.send(()).unwrap();
        assert_eq!(all(&mut disks[0]).await, ["checked"]);
    }

    #[tokio::test]
    async fn a_job_that_breaks_off_is_noticed() {
        let (mut disk, _) = disk(1);
        disk.apart(|_| panic!("on purpose"));
        assert!(matches!(disk.next().await, Done::Crashed));
        disk.apart(|_| "still here");
        assert_eq!(all(&mut disk).await, ["still here"]);
    }
}
