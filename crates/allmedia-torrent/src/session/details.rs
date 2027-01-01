//! A torrent that came as a magnet link, until its files have a place.
//!
//! The link names the torrent and says nothing about its contents. So the
//! first thing is to find peers and to ask them for the info dictionary, the
//! details. When they are here, the caller sees them and says which files are
//! wanted and where they go, unless that was said with the link. Then this
//! task goes on as a [`Torrent`].
//!
//! # A new connection to each peer
//!
//! Between the two all connections are closed, and those who were there are
//! the first to be dialled again. That costs one more handshake with each,
//! and it saves three things that are hard to get right on a connection that
//! has begun without details: a peer has said which pieces it has before
//! anybody knew how many there are; we could not say which ones we have; and
//! only now do we know whether the torrent is private. Then nobody may hear
//! from us that we use the DHT or tell of other peers, and those who came
//! from there must go.
//!
//! While the caller thinks about the choice nobody is connected either.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use tokio::net::lookup_host;
use tokio::sync::oneshot;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tracing::debug;

use super::addresses::PeerSource;
use super::crowd::Crowd;
use super::handle::{Command, DetailsSearch, TorrentState, TorrentStats};
use super::swarm::{Rules, Swarm};
use super::torrent::{Channels, Options, TICK, Torrent, What, can_have_peers, check, pieces};
use super::{Error, TorrentStorage};
use crate::peer_id::random_bytes;
use crate::picker::Priority;
use crate::storage::{DiskStorage, Selection};
use crate::{Info, Magnet, Metainfo, metainfo};

/// So many of the peers in a link are used. Anybody can write a link.
const MOST_NAMED: usize = 50;

/// How long the system may take to find the address of one of them.
const RESOLVE: Duration = Duration::from_secs(10);

/// While nobody knows how much is missing, trackers are told this. With 0
/// they would take us for a seed.
const SOME: u64 = 16 * 1024;

/// What the caller wants of a magnet link.
pub(super) struct Wanted {
    pub(super) link: Magnet,
    /// Where the files go, if there is nothing to be asked.
    pub(super) folder: Option<PathBuf>,
    pub(super) files: Vec<Priority>,
    pub(super) resume: Vec<u8>,
    pub(super) options: Options,
}

enum Phase {
    /// Peers are asked.
    Looking,
    Paused,
    /// The details are here.
    Waiting,
    /// The files are given their place.
    Opening,
    Failed(Error),
}

/// What comes after the details.
enum Next {
    Stop(Option<oneshot::Sender<()>>),
    Start(TorrentStorage, Vec<Priority>),
}

/// See the [module](self).
pub(super) struct Seeker {
    wanted: Wanted,
    crowd: Crowd,
    channels: Channels,
    phase: Phase,
    /// The caller has asked for a pause and not for the end of it. So the
    /// torrent does not go on when it has all it needs to start.
    is_paused: bool,
    /// The storage in the folder that the caller named.
    storage: JoinSet<Result<TorrentStorage, Error>>,
}

impl Seeker {
    pub(super) fn new(wanted: Wanted, crowd: Crowd, channels: Channels) -> Self {
        Self {
            wanted,
            crowd,
            channels,
            phase: Phase::Paused,
            is_paused: false,
            storage: JoinSet::new(),
        }
    }

    /// Runs until the torrent is stopped, and all of its life if it starts.
    pub(super) async fn run(mut self, is_paused: bool) {
        self.name_peers();
        self.is_paused = is_paused;
        if !is_paused {
            self.look();
        }
        self.publish();
        let mut ticks = interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let next = loop {
            tokio::select! {
                command = self.channels.commands.recv() => match command {
                    Some(Command::Stop(answer)) => break Next::Stop(Some(answer)),
                    Some(Command::Choose(storage, files, answer)) => {
                        let result = self.choose(&storage, &files);
                        let is_good = result.is_ok();
                        let _ = answer.send(result);
                        if is_good {
                            break Next::Start(storage, files);
                        }
                    }
                    Some(command) => self.command(command),
                    // The session has no torrents any more.
                    None => break Next::Stop(None),
                },
                news = self.crowd.next(true) => self.crowd.take(news),
                Some(opened) = self.storage.join_next() => {
                    match opened.unwrap_or(Err(Error::Crashed)) {
                        Ok(storage) => {
                            let files = std::mem::take(&mut self.wanted.files);
                            break Next::Start(storage, files);
                        }
                        Err(error) => self.fail(error),
                    }
                }
                _ = ticks.tick() => {
                    self.crowd.tick();
                    self.publish();
                }
            }
            if let Some(details) = self.crowd.settle(false).details {
                self.found(details);
                self.publish();
            }
        };
        match next {
            Next::Stop(answer) => self.finish(answer).await,
            Next::Start(storage, files) => {
                let is_paused = self.is_paused;
                if let Some(torrent) = self.into_torrent(storage, files) {
                    torrent.run(is_paused).await;
                }
            }
        }
    }

    /// Takes the peers that the link names.
    fn name_peers(&mut self) {
        let named: BTreeSet<&String> = self.wanted.link.peers().iter().take(MOST_NAMED).collect();
        let mut peers = Vec::new();
        for peer in named {
            if let Ok(address) = peer.parse::<SocketAddr>() {
                peers.push(address);
                continue;
            }
            let peer = peer.clone();
            self.crowd.look_up(async move {
                match timeout(RESOLVE, lookup_host(&peer)).await {
                    Ok(Ok(found)) => found.take(4).collect(),
                    _ => {
                        debug!(peer, "a peer in the link has no address");
                        Vec::new()
                    }
                }
            });
        }
        self.crowd.add_peers(PeerSource::Caller, peers);
    }

    /// Asks peers for the details.
    fn look(&mut self) {
        let seed = match random_bytes() {
            Ok(seed) => u64::from_be_bytes(seed),
            Err(error) => return self.fail(error.into()),
        };
        let rules = Rules {
            timing: self.crowd.shared().timing,
            upload_slots: 0,
            port: self.crowd.shared().port,
            node_port: self.crowd.node_port(),
        };
        // What an earlier search had is gone. That is little: a pause is
        // rare, and details are small.
        let swarm = Swarm::searching(self.wanted.link.info_hash(), rules, seed);
        self.crowd.set_swarm(Some(swarm));
        self.crowd.open();
        self.phase = Phase::Looking;
    }

    /// Closes all connections and lets nobody in.
    fn leave(&mut self) {
        self.crowd.close();
        self.crowd.set_swarm(None);
    }

    fn fail(&mut self, error: Error) {
        debug!(info_hash = %self.wanted.link.info_hash(), %error, "a torrent has failed");
        self.leave();
        self.phase = Phase::Failed(error);
    }

    /// The dictionary is here.
    fn found(&mut self, details: Result<Box<Info>, metainfo::Error>) {
        self.leave();
        // It has been checked that they belong together.
        let metainfo = details
            .map(|info| Metainfo::from_magnet(*info, &self.wanted.link))
            .map_err(Error::Details);
        match metainfo {
            Ok(Some(metainfo)) => {
                if metainfo.info().is_private() {
                    self.crowd.make_private();
                }
                let _ = self.channels.metainfo.set(metainfo);
                self.open();
            }
            Ok(None) => self.fail(Error::OtherStorage),
            Err(error) => self.fail(error),
        }
    }

    /// Goes on with the details that are known: by itself, if the caller has
    /// said all there is to say.
    fn open(&mut self) {
        let Some(metainfo) = self.channels.metainfo.get() else {
            return;
        };
        let info = metainfo.info();
        if let Err(error) = can_have_peers(metainfo).and_then(|()| pieces(info).map(drop)) {
            return self.fail(error);
        }
        self.phase = Phase::Waiting;
        let files = self.wanted.files.len();
        if let Some(folder) = &self.wanted.folder
            && (files == 0 || files == info.files().len())
        {
            self.phase = Phase::Opening;
            self.crowd.hold();
            let (folder, info) = (folder.clone(), info.clone());
            self.storage.spawn(async move {
                let opened = spawn_blocking(move || {
                    DiskStorage::open(folder, &info, Selection::all()).map(TorrentStorage::from)
                });
                opened
                    .await
                    .map_err(|_| Error::Crashed)?
                    .map_err(Error::from)
            });
        }
    }

    /// Looks at whether the torrent can start like this.
    fn choose(&self, storage: &TorrentStorage, files: &[Priority]) -> Result<(), Error> {
        match (&self.phase, self.channels.metainfo.get()) {
            (Phase::Waiting, Some(metainfo)) => check(metainfo, storage, files),
            (Phase::Opening, _) => Err(Error::AlreadyStarted),
            (Phase::Failed(error), _) => Err(error.clone()),
            _ => Err(Error::NoDetails),
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Pause(answer) => {
                self.is_paused = true;
                match self.phase {
                    Phase::Looking => {
                        self.leave();
                        self.phase = Phase::Paused;
                    }
                    // Trackers hear that nobody is there now.
                    Phase::Opening => self.leave(),
                    Phase::Paused | Phase::Waiting | Phase::Failed(_) => {}
                }
                self.publish();
                let _ = answer.send(());
            }
            Command::Resume(answer) => {
                self.is_paused = false;
                match self.phase {
                    // The same details would be of no more use.
                    Phase::Failed(Error::Details(_)) => {}
                    Phase::Failed(_) if self.channels.metainfo.get().is_some() => self.open(),
                    Phase::Failed(_) | Phase::Paused => self.look(),
                    Phase::Opening => self.crowd.hold(),
                    Phase::Looking | Phase::Waiting => {}
                }
                self.publish();
                let _ = answer.send(());
            }
            Command::SetFiles(_, answer) => {
                let _ = answer.send(Err(Error::NoDetails));
            }
            Command::SetSequential(is_sequential) => {
                self.wanted.options.is_sequential = is_sequential;
            }
            Command::SetSeeding(limit) => self.wanted.options.seed_limit = limit,
            Command::SetUploadSlots(slots) => self.wanted.options.upload_slots = slots,
            Command::AddPeers(source, peers) => self.crowd.add_peers(source, peers),
            Command::ResumeState(answer) => {
                let _ = answer.send(Ok(self.wanted.resume.clone()));
            }
            Command::Peers(answer) => {
                let _ = answer.send(self.crowd.peers());
            }
            Command::Trackers(answer) => {
                let _ = answer.send(self.crowd.trackers());
            }
            #[cfg(feature = "webseed")]
            Command::WebSeeds(answer) => {
                let _ = answer.send(self.crowd.web_seeds());
            }
            Command::Pieces(answer) => {
                let _ = answer.send(None);
            }
            // The loop has taken them.
            Command::Choose(..) | Command::Stop(_) => {}
        }
    }

    fn state(&self) -> TorrentState {
        match &self.phase {
            Phase::Looking => TorrentState::GettingDetails(self.search()),
            Phase::Paused => TorrentState::Paused,
            Phase::Waiting => TorrentState::WaitingForChoice,
            Phase::Opening if self.is_paused => TorrentState::Paused,
            // It is about to be checked what is there.
            Phase::Opening => TorrentState::Checking { done: 0, total: 0 },
            Phase::Failed(error) => TorrentState::Failed(error.clone()),
        }
    }

    fn search(&self) -> DetailsSearch {
        let Some(swarm) = &self.crowd.swarm else {
            return DetailsSearch::NoPeers;
        };
        match swarm.search() {
            _ if swarm.count() == 0 => DetailsSearch::NoPeers,
            Some(search) if !search.needs_peers => DetailsSearch::Asking {
                peers: search.sources,
                percent: search.percent,
            },
            _ => DetailsSearch::PeersWithoutDetails {
                peers: swarm.count(),
            },
        }
    }

    fn publish(&self) {
        let known = self.channels.metainfo.get();
        let left = match (known, self.wanted.link.length()) {
            (Some(metainfo), _) => metainfo.info().total_length(),
            (None, Some(length)) => length,
            (None, None) => 0,
        };
        self.crowd.tell(left.max(SOME));
        let pieces = known.and_then(|metainfo| pieces(metainfo.info()).ok());
        let mut stats = TorrentStats::new(self.state(), pieces.unwrap_or(0));
        self.crowd.fill(&mut stats);
        self.channels.stats.send_replace(stats);
    }

    /// The same torrent, with files.
    fn into_torrent(self, storage: TorrentStorage, files: Vec<Priority>) -> Option<Torrent> {
        let info = self.channels.metainfo.get()?.info().clone();
        let what = What {
            info,
            storage,
            files,
            resume: self.wanted.resume,
            options: self.wanted.options,
        };
        Some(Torrent::new(what, self.crowd, self.channels))
    }

    /// Leaves nothing behind.
    async fn finish(mut self, answer: Option<oneshot::Sender<()>>) {
        self.storage.shutdown().await;
        self.leave();
        self.publish();
        self.crowd.hang_up().await;
        self.crowd.say_goodbye().await;
        let _ = self.channels.last_state.set(self.wanted.resume.clone());
        let stats = self.channels.stats.clone();
        // From here on the session has forgotten the torrent.
        drop(self);
        stats.send_modify(|stats| stats.state = TorrentState::Stopped);
        if let Some(answer) = answer {
            let _ = answer.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::{Notify, Semaphore, mpsc, watch};

    use super::super::bans::Bans;
    use super::super::config::{SeedLimit, Timing};
    use super::super::crowd::{Setup, Shared};
    use super::super::disk::Places;
    use super::super::handle::TorrentHandle;
    use super::super::listener::Torrents;
    use super::*;
    use crate::storage::MemoryStorage;
    use crate::{InfoHash, PeerId};

    const INFO: &[u8] =
        b"d6:lengthi5e4:name1:a12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaae";

    /// A torrent that knows nobody, and what the caller holds of it.
    fn seeker(info_hash: InfoHash) -> (Seeker, TorrentHandle) {
        let shared = Shared {
            peer_id: PeerId::new([1; 20]),
            port: 1,
            connections: Arc::new(Semaphore::new(9)),
            bans: Arc::new(Bans::new()),
            disk: Places::new(1),
            max_peers: 9,
            max_peers_per_ip: 9,
            disk_queue: 9,
            timing: Timing::default(),
        };
        let setup = Setup {
            info_hash,
            is_private: false,
            peers: Vec::new(),
            down: None,
            up: None,
            announcer: None,
            dht: None,
            #[cfg(feature = "webseed")]
            web: None,
        };
        let (to_commands, commands) = mpsc::channel(1);
        let (to_arrivals, arrivals) = mpsc::channel(1);
        let stats = watch::Sender::new(TorrentStats::new(TorrentState::Paused, 0));
        let channels = Channels {
            commands,
            stats,
            last_state: Arc::default(),
            metainfo: Arc::default(),
            discards: watch::Sender::new(false).subscribe(),
        };
        let handle = TorrentHandle {
            info_hash,
            commands: to_commands,
            stats: channels.stats.subscribe(),
            last_state: channels.last_state.clone(),
            metainfo: channels.metainfo.clone(),
            discards: watch::Sender::new(false),
        };
        let torrents = Arc::new(Torrents::default());
        let place = torrents.enter(info_hash, handle.clone(), to_arrivals);
        let crowd = Crowd::new(setup, shared, place.unwrap(), arrivals);
        let wanted = Wanted {
            link: Magnet::new(info_hash),
            folder: None,
            files: Vec::new(),
            resume: Vec::new(),
            options: Options {
                is_sequential: false,
                seed_limit: SeedLimit::NONE,
                upload_slots: 1,
            },
        };
        (Seeker::new(wanted, crowd, channels), handle)
    }

    #[tokio::test]
    async fn a_name_that_is_found_after_the_start_still_counts() {
        let info = Info::from_bytes(INFO).unwrap();
        let (mut seeker, handle) = seeker(info.info_hash());
        let answer = Arc::new(Notify::new());
        let waits = answer.clone();
        seeker.crowd.look_up(async move {
            waits.notified().await;
            vec![SocketAddr::from(([127, 0, 0, 1], 9))]
        });
        // The details have come before, and the torrent begins.
        let storage = Arc::new(MemoryStorage::new(&info, Selection::all()).unwrap());
        let metainfo = Metainfo::from_magnet(info, &seeker.wanted.link).unwrap();
        seeker.channels.metainfo.set(metainfo).unwrap();
        let torrent = seeker.into_torrent(storage.into(), Vec::new()).unwrap();
        let mut tasks = JoinSet::new();
        tasks.spawn(torrent.run(true));
        handle.pause().await.unwrap();
        assert_eq!(handle.stats().addresses, 0);

        answer.notify_one();
        let mut stats = handle.stats.clone();
        let known = stats.wait_for(|stats| stats.addresses == 1);
        timeout(RESOLVE, known).await.unwrap().unwrap();
        handle.stop().await.unwrap();
        tasks.shutdown().await;
    }
}
