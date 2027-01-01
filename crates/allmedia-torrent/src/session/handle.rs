//! What the caller holds of a running torrent.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

use super::addresses::PeerSource;
use super::config::{Enough, SeedLimit};
use super::trackers::TrackerInfo;
#[cfg(feature = "webseed")]
use super::web::WebSeedInfo;
use super::{Error, TorrentStorage};
use crate::peer::Bitfield;
use crate::picker::Priority;
use crate::{InfoHash, Metainfo};

/// What a torrent is doing.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TorrentState {
    /// It came as a magnet link, and asks peers what is in it. It goes on
    /// with that until it is stopped or paused, however long it takes.
    GettingDetails(DetailsSearch),
    /// The details are here ([`metainfo`](TorrentHandle::metainfo)), and it
    /// waits for [`choose`](TorrentHandle::choose), without connections.
    /// Nothing was written.
    WaitingForChoice,
    /// It finds out which pieces are on the disk.
    Checking {
        /// The pieces about which it is known.
        done: u32,
        /// All pieces.
        total: u32,
    },
    /// Pieces of the chosen files are missing.
    Downloading,
    /// All chosen files are complete, and others can have them.
    Seeding,
    /// It waits for [`resume`](TorrentHandle::resume), without connections.
    Paused,
    /// It cannot go on. [`resume`](TorrentHandle::resume) tries again.
    Failed(Error),
    /// It has ended, because somebody stopped it or because it has reached
    /// its [`SeedLimit`].
    Stopped,
}

/// How far a torrent is with getting its details from peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DetailsSearch {
    /// Nobody is connected.
    NoPeers,
    /// There are peers, but none that has the details and gives them.
    PeersWithoutDetails {
        /// How many are connected.
        peers: usize,
    },
    /// Peers are asked.
    Asking {
        /// How many of them say that they have the details.
        peers: usize,
        /// How much has arrived, from 0 to 99. It can go back when somebody
        /// has sent something false.
        percent: u8,
    },
}

/// How a torrent is doing. It is brought up to date four times a second.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TorrentStats {
    /// What it is doing.
    pub state: TorrentState,
    /// True if every chosen file is complete, as far as is known: not before
    /// the first check.
    pub is_complete: bool,
    /// All pieces of the torrent; 0 as long as the details are not known.
    pub pieces: u32,
    /// The pieces that are there and good.
    pub pieces_have: u32,
    /// The bytes of all pieces that the chosen files need.
    pub bytes_wanted: u64,
    /// Those of them that are there and good.
    pub bytes_have: u64,
    /// Bytes of blocks received since the torrent was added, from peers and
    /// from web seeds. The wasted ones count as well.
    pub downloaded: u64,
    /// Bytes of blocks sent to peers since the torrent was added.
    pub uploaded: u64,
    /// The same with what the resume state says about earlier runs.
    pub total_downloaded: u64,
    /// The same with what the resume state says about earlier runs.
    pub total_uploaded: u64,
    /// Bytes that came twice, or that belonged to a bad piece.
    pub wasted: u64,
    /// Bytes of blocks per second, over the last five seconds.
    pub down_speed: u64,
    /// Bytes of blocks per second, over the last five seconds.
    pub up_speed: u64,
    /// Peers that are connected.
    pub peers: usize,
    /// Those of them that have every piece.
    pub seeds: usize,
    /// Addresses of peers that are known, connected or not.
    pub addresses: usize,
    /// How often one of them was dialled since the torrent was added.
    pub dials: u64,
    /// How long it has been seeding, with earlier runs.
    pub seeding: Duration,
    /// It has reached this part of its [`SeedLimit`]. From then on it is about
    /// to end, or has ended, and another limit changes nothing. `None` if it
    /// was stopped before that.
    pub enough: Option<Enough>,
    /// Bytes held in memory for the disk and for peers.
    pub buffered: usize,
}

impl TorrentStats {
    pub(super) fn new(state: TorrentState, pieces: u32) -> Self {
        Self {
            state,
            is_complete: false,
            pieces,
            pieces_have: 0,
            bytes_wanted: 0,
            bytes_have: 0,
            downloaded: 0,
            uploaded: 0,
            total_downloaded: 0,
            total_uploaded: 0,
            wasted: 0,
            down_speed: 0,
            up_speed: 0,
            peers: 0,
            seeds: 0,
            addresses: 0,
            dials: 0,
            seeding: Duration::ZERO,
            enough: None,
            buffered: 0,
        }
    }
}

/// A connected peer, as the details of a torrent show it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PeerInfo {
    /// The other end of the connection.
    pub address: SocketAddr,
    /// Who named it.
    pub source: PeerSource,
    /// It connected to us, not we to it.
    pub is_incoming: bool,
    /// Name and version of its client. Text from a stranger.
    pub client: Option<String>,
    /// How many pieces it has.
    pub pieces: u32,
    /// It has all of them.
    pub is_seed: bool,
    /// Bytes of blocks from it.
    pub downloaded: u64,
    /// Bytes of blocks to it.
    pub uploaded: u64,
    /// Bytes per second from it.
    pub down_speed: u64,
    /// Bytes per second to it.
    pub up_speed: u64,
    /// It gives us what we ask for ("unchoked").
    pub is_serving_us: bool,
    /// We give it what it asks for.
    pub is_served: bool,
    /// It has something that we want.
    pub is_interesting: bool,
    /// We have something that it wants.
    pub is_interested: bool,
    /// It has not sent what we asked for in a long time.
    pub is_snubbed: bool,
}

/// What a handle asks of the task that owns the torrent.
#[derive(Debug)]
pub(super) enum Command {
    Pause(oneshot::Sender<()>),
    Resume(oneshot::Sender<()>),
    SetFiles(Vec<Priority>, oneshot::Sender<Result<(), Error>>),
    SetSequential(bool),
    SetSeeding(SeedLimit),
    SetUploadSlots(usize),
    AddPeers(PeerSource, Vec<SocketAddr>),
    ResumeState(oneshot::Sender<Result<Vec<u8>, Error>>),
    Peers(oneshot::Sender<Vec<PeerInfo>>),
    Trackers(oneshot::Sender<Vec<TrackerInfo>>),
    #[cfg(feature = "webseed")]
    WebSeeds(oneshot::Sender<Vec<WebSeedInfo>>),
    Pieces(oneshot::Sender<Option<Bitfield>>),
    /// Where the files go, and how much each is wanted.
    Choose(
        TorrentStorage,
        Vec<Priority>,
        oneshot::Sender<Result<(), Error>>,
    ),
    Stop(Rest, oneshot::Sender<()>),
}

/// What becomes of the bytes that have arrived and are not written yet, when a
/// torrent ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rest {
    Written,
    Dropped,
}

/// A torrent of a [`Session`](super::Session).
///
/// Clones of it stand for the same torrent. It goes on when all handles are
/// gone; [`Session::get`](super::Session::get) gives a new one. After the
/// torrent has ended every request is answered with [`Error::Stopped`], and
/// [`stats`](Self::stats) keeps the last word.
#[derive(Debug, Clone)]
pub struct TorrentHandle {
    pub(super) info_hash: InfoHash,
    pub(super) commands: mpsc::Sender<Command>,
    pub(super) stats: watch::Receiver<TorrentStats>,
    /// The resume state at the end.
    pub(super) last_state: Arc<OnceLock<Vec<u8>>>,
    /// Empty until the details are known.
    pub(super) metainfo: Arc<OnceLock<Metainfo>>,
}

impl TorrentHandle {
    /// Which torrent it is.
    pub fn info_hash(&self) -> InfoHash {
        self.info_hash
    }

    /// How it is doing now.
    pub fn stats(&self) -> TorrentStats {
        self.stats.borrow().clone()
    }

    /// What is in the torrent, with its trackers. `None` as long as a torrent
    /// that came as a magnet link gets its details.
    ///
    /// Keep [`Metainfo::to_bytes`]: with it the next run need not ask peers
    /// again.
    pub fn metainfo(&self) -> Option<&Metainfo> {
        self.metainfo.get()
    }

    /// Waits until it is known what is in the torrent. There is no time
    /// limit: peers that have the details can come at any time. How it is
    /// going is in [`TorrentState::GettingDetails`]. An error says that the
    /// torrent has failed, or was stopped before.
    pub async fn details(&self) -> Result<&Metainfo, Error> {
        self.wait_for(|stats| match &stats.state {
            _ if self.metainfo.get().is_some() => Some(Ok(())),
            TorrentState::Failed(error) => Some(Err(error.clone())),
            TorrentState::Stopped => Some(Err(Error::Stopped)),
            _ => None,
        })
        .await?;
        self.metainfo.get().ok_or(Error::NoDetails)
    }

    /// Starts a torrent that [waits](TorrentState::WaitingForChoice) for it:
    /// says where its files go, and how much each of them is wanted, in the
    /// order of [`Info::files`](crate::Info::files). An empty list means that
    /// all of them are.
    ///
    /// If it was [paused](Self::pause) meanwhile, it begins with the pause. If
    /// this gives an error, the torrent goes on waiting.
    pub async fn choose(
        &self,
        storage: impl Into<TorrentStorage>,
        files: Vec<Priority>,
    ) -> Result<(), Error> {
        let storage = storage.into();
        self.ask(|answer| Command::Choose(storage, files, answer))
            .await?
    }

    async fn send(&self, command: Command) -> Result<(), Error> {
        self.commands
            .send(command)
            .await
            .map_err(|_| Error::Stopped)
    }

    async fn ask<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, Error> {
        let (answer, answered) = oneshot::channel();
        self.send(command(answer)).await?;
        answered.await.map_err(|_| Error::Stopped)
    }

    /// Closes all connections and asks for nothing until
    /// [`resume`](Self::resume). A check is broken off and goes on then. What
    /// has arrived is still written. A torrent that waits for the choice of
    /// its files goes on waiting, and does not start with the choice.
    pub async fn pause(&self) -> Result<(), Error> {
        self.ask(Command::Pause).await
    }

    /// Goes on after a pause, or tries again after a failure. A torrent that
    /// waits for the choice of its files goes on waiting. The files that
    /// have changed since are checked again after a failure.
    pub async fn resume(&self) -> Result<(), Error> {
        self.ask(Command::Resume).await
    }

    /// Says how much each file is wanted, in the order of
    /// [`Info::files`](crate::Info::files). Comes back when the storage has
    /// taken it over; if it could not, everything stays as it was. Before the
    /// torrent has started this is [`Error::NoDetails`]; see
    /// [`choose`](Self::choose).
    pub async fn set_files(&self, files: Vec<Priority>) -> Result<(), Error> {
        self.ask(|answer| Command::SetFiles(files, answer)).await?
    }

    /// Switches between pieces in the order of the files and those that are
    /// rare first.
    pub async fn set_sequential(&self, is_sequential: bool) -> Result<(), Error> {
        self.send(Command::SetSequential(is_sequential)).await
    }

    /// Changes when it has given enough. It is too late for that once it has
    /// reached the limit before this one ([`TorrentStats::enough`]).
    pub async fn set_seed_limit(&self, limit: SeedLimit) -> Result<(), Error> {
        self.send(Command::SetSeeding(limit)).await
    }

    /// Changes [`TorrentRequest::upload_slots`](super::TorrentRequest::upload_slots).
    /// This counts at once, also for a torrent that runs: with more slots,
    /// peers that wait get one, and with fewer, some lose theirs. What is on
    /// its way to those still arrives.
    pub async fn set_upload_slots(&self, slots: usize) -> Result<(), Error> {
        self.send(Command::SetUploadSlots(slots)).await
    }

    /// Names peers to connect to. This is the way in for all of them,
    /// whoever found them; a private torrent takes none from the DHT or from
    /// other peers.
    pub async fn add_peers(
        &self,
        source: PeerSource,
        peers: impl IntoIterator<Item = SocketAddr>,
    ) -> Result<(), Error> {
        let peers = peers.into_iter().collect();
        self.send(Command::AddPeers(source, peers)).await
    }

    /// What to keep for the next run: hand it over as
    /// [`TorrentRequest::resume`](super::TorrentRequest::resume). It can be
    /// asked for at any time. Take it now and then, and the last one after a
    /// crash saves most of the check.
    ///
    /// Of a torrent that has ended it gives the state at the end.
    pub async fn resume_state(&self) -> Result<Vec<u8>, Error> {
        match self.ask(Command::ResumeState).await {
            Ok(state) => state,
            Err(error) => self.last_state.get().cloned().ok_or(error),
        }
    }

    /// The peers that are connected.
    pub async fn peers(&self) -> Result<Vec<PeerInfo>, Error> {
        self.ask(Command::Peers).await
    }

    /// The trackers, in the order of the torrent, and then the DHT if the
    /// torrent uses it.
    pub async fn trackers(&self) -> Result<Vec<TrackerInfo>, Error> {
        self.ask(Command::Trackers).await
    }

    /// The web seeds, in the order of the torrent: 32 at most, and only those
    /// whose address begins with `http` or `https`. Empty if they are
    /// [switched off](super::SessionConfig::web_seeds).
    #[cfg(feature = "webseed")]
    pub async fn web_seeds(&self) -> Result<Vec<WebSeedInfo>, Error> {
        self.ask(Command::WebSeeds).await
    }

    /// The pieces that are there and good. While the files are checked those
    /// that were found so far, and `None` if that is none.
    pub async fn pieces(&self) -> Result<Option<Bitfield>, Error> {
        self.ask(Command::Pieces).await
    }

    /// Ends the torrent: closes the connections, writes what has arrived,
    /// flushes the files, and tells the trackers, for which it waits a
    /// moment only. Then the session has forgotten the torrent, and nobody
    /// uses its storage any more.
    ///
    /// Gives the state to keep for the next run. If the torrent has ended
    /// already, that is the state at that time.
    pub async fn stop(&self) -> Result<Vec<u8>, Error> {
        self.end(Rest::Written).await
    }

    /// Like [`stop`](Self::stop), for a torrent whose files are deleted next:
    /// what has arrived and is not written yet is dropped, and nobody waits
    /// until the disk has the rest. If it is ending already, this makes no
    /// difference.
    pub async fn discard(&self) -> Result<Vec<u8>, Error> {
        self.end(Rest::Dropped).await
    }

    async fn end(&self, rest: Rest) -> Result<Vec<u8>, Error> {
        // If it is ending already, nobody answers.
        let _ = self.ask(|answer| Command::Stop(rest, answer)).await;
        self.commands.closed().await;
        self.last_state.get().cloned().ok_or(Error::Stopped)
    }

    /// Waits until every chosen file is complete. An error says that the
    /// torrent has failed, or was stopped before.
    ///
    /// This does not end by itself while the torrent waits for its details
    /// or for the [choice](Self::choose).
    pub async fn downloaded(&self) -> Result<(), Error> {
        self.wait_for(|stats| match &stats.state {
            TorrentState::Failed(error) => Some(Err(error.clone())),
            TorrentState::Checking { .. } => None,
            _ if stats.is_complete => Some(Ok(())),
            TorrentState::Stopped => Some(Err(Error::Stopped)),
            _ => None,
        })
        .await
    }

    /// Waits until the torrent has ended: somebody has stopped it, or it has
    /// reached its [`SeedLimit`], which [`TorrentStats::enough`] tells. An
    /// error says that it has failed.
    pub async fn wait(&self) -> Result<(), Error> {
        self.wait_for(|stats| match &stats.state {
            TorrentState::Failed(error) => Some(Err(error.clone())),
            TorrentState::Stopped => Some(Ok(())),
            _ => None,
        })
        .await
    }

    async fn wait_for(
        &self,
        verdict: impl Fn(&TorrentStats) -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        let mut stats = self.stats.clone();
        loop {
            if let Some(verdict) = verdict(&stats.borrow_and_update()) {
                return verdict;
            }
            if stats.changed().await.is_err() {
                // The session was dropped.
                return Err(Error::Stopped);
            }
        }
    }
}
