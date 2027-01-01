//! Running torrents: peers, pieces, files and trackers put together.
//!
//! A [`Session`] listens for peers and holds any number of torrents. Each
//! [`TorrentRequest`] that is [added](Session::add) gives a
//! [`TorrentHandle`], through which the caller sees how it is going and says
//! what is wanted.
//!
//! ```no_run
//! use std::net::SocketAddr;
//!
//! use allmedia_net::{Net, NetConfig};
//! use allmedia_torrent::Metainfo;
//! use allmedia_torrent::session::{Session, SessionConfig, TorrentRequest};
//! use allmedia_torrent::storage::{DiskStorage, Selection};
//!
//! # async fn download(bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
//! let session = Session::start(SessionConfig::new(Net::new(&NetConfig::default())?)).await?;
//!
//! let metainfo = Metainfo::from_bytes(bytes)?;
//! let storage = DiskStorage::open("downloads", metainfo.info(), Selection::all())?;
//! let torrent = session.add(TorrentRequest::new(metainfo, storage))?;
//!
//! torrent.downloaded().await?;
//! println!("{} bytes came from peers", torrent.stats().downloaded);
//! // It seeds until it is stopped. This is for the next time.
//! let resume: Vec<u8> = torrent.stop().await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Magnet links
//!
//! A link names a torrent and says nothing about its contents. A request
//! [made from one](TorrentRequest::magnet) gives a torrent that asks peers
//! for the details first, in the state
//! [`GettingDetails`](TorrentState::GettingDetails). When they are here and
//! their SHA-1 is the name in the link, it waits: nothing is written before
//! the caller has seen what it is and has said
//! [where the files go](TorrentHandle::choose).
//!
//! ```no_run
//! use allmedia_torrent::picker::Priority;
//! use allmedia_torrent::session::{Session, TorrentRequest};
//! use allmedia_torrent::storage::{DiskStorage, Selection};
//!
//! # async fn add(session: &Session, link: &str) -> Result<(), Box<dyn std::error::Error>> {
//! let torrent = session.add(TorrentRequest::magnet(link.parse()?))?;
//! // However long it takes: the caller decides when to give up.
//! let metainfo = torrent.details().await?;
//! // With this the next run need not ask peers again.
//! std::fs::write("some.torrent", metainfo.to_bytes())?;
//!
//! let info = metainfo.info();
//! let storage = DiskStorage::open("downloads", info, Selection::all())?;
//! // The first file, and nothing else.
//! let mut files = vec![Priority::Skip; info.files().len()];
//! files[0] = Priority::Normal;
//! torrent.choose(storage, files).await?;
//! torrent.downloaded().await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`TorrentRequest::magnet_into`] is for a caller who has nothing to choose.
//!
//! # Who does what
//!
//! One task owns a torrent, with all that is known about it: the
//! [`Picker`](crate::picker::Picker), the [`Choker`](crate::picker::Choker)
//! and the state of every connection. No lock guards any of it. Two tasks for
//! each peer move bytes between its socket and the owner, through channels
//! that hold a few messages: if the owner falls behind, nothing more is read
//! from the sockets, and TCP makes the peers wait. Work with the files, and
//! the hashes of pieces, run on threads for blocking work, a limited number
//! at a time. While much waits for the disk no peer is asked for anything
//! new.
//!
//! # What a session does with peers
//!
//! Addresses come from the trackers, the DHT, other peers, the caller, and
//! peers that connect; [`PeerSource`] says which it was. All of them go into
//! one list, of which each origin that strangers can write to has a limited
//! share. An address that leads nowhere is tried again after a pause that
//! doubles each time.
//!
//! The session has one node of the DHT, on the UDP port beside its TCP port,
//! unless [`SessionConfig::dht`] says otherwise. A torrent looks there at its
//! start, every quarter of an hour, and as soon as it has nobody to talk to;
//! that also makes it known to others. The nodes to join by are the caller's
//! to name, and those that are known at the end to keep
//! ([`SessionState::dht`]).
//!
//! A private torrent uses its trackers and nothing else. It neither asks the
//! DHT nor tells peers of one another, and without a tracker it is refused.
//! Whether a magnet link leads to one is only known when its details are
//! here: until then it is looked for like any other, and afterwards all that
//! did not come from a tracker or the caller is forgotten.
//!
//! All peers are strangers. One that breaks the protocol, or that is found to
//! have sent a bad piece or false details, is cut off. The address where it
//! was found is neither dialled nor let in again as long as the session runs,
//! for no torrent and whoever names it. The same IP address with another port
//! is another client, since many people can share one; but if such peers keep
//! coming from there, it is kept out for a while. Connections
//! are limited [in all](SessionConfig::max_connections), [for each
//! torrent](SessionConfig::max_peers) and [for each IP
//! address](SessionConfig::max_peers_per_ip), and a peer that is of no use
//! has to make room when others wait. A connection that asks for a torrent
//! the session does not have is closed without an answer.
//!
//! # Web seeds
//!
//! Web servers that have the files are asked for whole pieces beside the
//! peers, a few at a time, unless `SessionConfig::web_seeds` switches that off
//! or the feature `webseed` is missing. What they send is checked like
//! everything else. A server that sends bad pieces, or does not have the files
//! as they should be, is not asked again. One on this machine or in a private
//! network is asked only if the torrent has a tracker at the same host, and both
//! links write that host as the same private address or local name. The README
//! has the rules.
//!
//! # Not here yet
//!
//! The DHT is used over IPv4 only. Connections are not encrypted, and only TCP
//! is spoken.

mod addresses;
mod bans;
mod config;
mod crowd;
mod details;
mod dht;
mod disk;
mod error;
mod exchange;
mod handle;
mod listener;
mod place;
mod saved;
mod swarm;
mod throttle;
mod torrent;
mod trackers;
#[cfg(feature = "webseed")]
mod web;
mod wire;

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use allmedia_net::Net;
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;

pub use self::addresses::PeerSource;
use self::bans::Bans;
#[cfg(feature = "webseed")]
pub use self::config::WebSeedSettings;
pub use self::config::{
    DhtSettings, Enough, SeedLimit, SessionConfig, Timing, TorrentRequest, TorrentSource, ratio,
};
use self::crowd::{Crowd, Setup, Shared};
use self::details::{Seeker, Wanted};
use self::disk::Places;
pub use self::error::Error;
pub use self::handle::{DetailsSearch, PeerInfo, TorrentHandle, TorrentState, TorrentStats};
use self::listener::Torrents;
pub use self::place::TorrentStorage;
pub use self::saved::storage_state;
pub use self::throttle::{Taken, Throttle};
use self::torrent::{Channels, Options, Torrent, What};
pub use self::trackers::{PeerFinder, TrackerInfo, TrackerState};
#[cfg(feature = "webseed")]
pub use self::web::{WebSeedInfo, WebSeedState};
use crate::dht::{Dht, DhtConfig, Stats};
use crate::tracker::{Announcer, Tiers};
use crate::{InfoHash, PeerId};

/// Requests of handles that wait for the owner of a torrent.
const COMMANDS: usize = 16;

/// Peers that have connected and wait to be looked at by a torrent.
const ARRIVALS: usize = 16;

/// Torrents that share a port, a name and the limits. See the
/// [module](self).
///
/// Dropping it breaks everything off at once: no tracker hears of it, and
/// what has not been written is lost. [`stop`](Self::stop) is the better
/// end.
#[derive(Debug)]
pub struct Session {
    shared: Shared,
    net: Net,
    #[cfg(feature = "webseed")]
    web_seeds: Option<WebSeedSettings>,
    local_addr: SocketAddr,
    torrents: Arc<Torrents>,
    runtime: Handle,
    /// `None` after the end.
    tasks: Mutex<Option<Tasks>>,
}

/// They end when this is dropped.
#[derive(Debug, Default)]
struct Tasks {
    listener: JoinSet<()>,
    torrents: JoinSet<()>,
    dht: Option<Dht>,
}

/// What to keep of a session for the next run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionState {
    /// The states of the torrents, in no order. Each of them goes into
    /// [`TorrentRequest::resume`].
    pub torrents: Vec<(InfoHash, Vec<u8>)>,
    /// The nodes of the DHT, for [`DhtSettings::saved`]. `None` if it is
    /// off.
    pub dht: Option<Vec<u8>>,
}

/// So many ports are tried if any will do, until one is free for TCP and for
/// UDP.
const PORTS: usize = 10;

/// Opens the port for peers, and the same one for the DHT if it is on.
async fn open(
    listen: SocketAddr,
    dht: Option<DhtSettings>,
) -> io::Result<(TcpListener, Option<Dht>)> {
    let ip = match listen.ip().to_canonical() {
        IpAddr::V4(ip) => Some(ip),
        // Every address there is.
        IpAddr::V6(ip) if ip.is_unspecified() => Some(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => None,
    };
    let (Some(ip), Some(dht)) = (ip, dht) else {
        return Ok((TcpListener::bind(listen).await?, None));
    };
    let node = |port| DhtConfig {
        bind: SocketAddrV4::new(ip, port),
        bootstrap: dht.bootstrap.clone(),
        saved: dht.saved.clone(),
        rules: dht.rules,
    };
    let mut tries = 1;
    loop {
        let listener = TcpListener::bind(listen).await?;
        match Dht::start(node(listener.local_addr()?.port())).await {
            Ok(dht) => return Ok((listener, Some(dht))),
            Err(error) if error.kind() != io::ErrorKind::AddrInUse => return Err(error),
            Err(_) if listen.port() == 0 && tries < PORTS => tries += 1,
            // Somebody else has it. The node does well with another one,
            // which peers and other nodes are told.
            Err(_) => return Ok((listener, Some(Dht::start(node(0)).await?))),
        }
    }
}

impl Session {
    /// Opens the port and waits for torrents. An error says that the port
    /// could not be opened, or that the system gave no random bytes.
    pub async fn start(config: SessionConfig) -> io::Result<Self> {
        let (listener, dht) = open(config.listen, config.dht).await?;
        let local_addr = listener.local_addr()?;
        let peer_id = match config.peer_id {
            Some(peer_id) => peer_id,
            None => PeerId::random().map_err(io::Error::other)?,
        };
        let shared = Shared {
            peer_id,
            port: local_addr.port(),
            // At least one, or nothing would ever happen.
            connections: Arc::new(Semaphore::new(
                config.max_connections.clamp(1, Semaphore::MAX_PERMITS),
            )),
            bans: Arc::new(Bans::new()),
            disk: Places::new(config.disk_jobs),
            max_peers: config.max_peers.max(1),
            max_peers_per_ip: config.max_peers_per_ip.max(1),
            disk_queue: config.disk_queue.max(1),
            timing: config.timing,
        };
        let torrents = Arc::new(Torrents::default());
        let mut tasks = Tasks {
            dht,
            ..Tasks::default()
        };
        tasks.listener.spawn(listener::listen(
            listener,
            torrents.clone(),
            peer_id,
            shared.connections.clone(),
            config.timing.connect,
        ));
        Ok(Self {
            shared,
            net: config.net,
            #[cfg(feature = "webseed")]
            web_seeds: config.web_seeds,
            local_addr,
            torrents,
            runtime: Handle::current(),
            tasks: Mutex::new(Some(tasks)),
        })
    }

    /// The address peers connect to. With the port the system has chosen, if
    /// it was left to it.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The name this client goes by.
    pub fn peer_id(&self) -> PeerId {
        self.shared.peer_id
    }

    /// Adds a torrent. It looks at first which pieces are on the disk, and
    /// goes on by itself from there, unless the request says that it is
    /// paused.
    ///
    /// The same torrent can only be there once. It may come back after its
    /// [`stop`](TorrentHandle::stop) is done.
    pub fn add(&self, request: TorrentRequest) -> Result<TorrentHandle, Error> {
        let (info_hash, tiers, pieces, is_private) = match &request.source {
            TorrentSource::Known { metainfo, storage } => {
                torrent::check(metainfo, storage, &request.files)?;
                let info = metainfo.info();
                let tiers = Tiers::shuffled(metainfo.tracker_tiers());
                let pieces = torrent::pieces(info)?;
                (info.info_hash(), tiers, pieces, info.is_private())
            }
            TorrentSource::Magnet { link, .. } => {
                // As in the metainfo that will come of it.
                let tiers = Tiers::shuffled(link.trackers().iter().map(|tracker| [tracker]));
                (link.info_hash(), tiers, 0, false)
            }
        };

        let mut tasks = self.tasks();
        let Some(tasks) = tasks.as_mut() else {
            return Err(Error::Stopped);
        };
        // Those that have ended are still in there.
        while tasks.torrents.try_join_next().is_some() {}
        let (to_commands, commands) = mpsc::channel(COMMANDS);
        let (to_arrivals, arrivals) = mpsc::channel(ARRIVALS);
        let stats = watch::Sender::new(TorrentStats::new(TorrentState::Paused, pieces));
        let last_state = Arc::new(OnceLock::new());
        let known = Arc::new(OnceLock::new());
        let discards = watch::Sender::new(false);
        let handle = TorrentHandle {
            info_hash,
            commands: to_commands,
            stats: stats.subscribe(),
            last_state: last_state.clone(),
            metainfo: known.clone(),
            discards: discards.clone(),
        };
        let place = self
            .torrents
            .enter(info_hash, handle.clone(), to_arrivals)
            .ok_or(Error::AlreadyAdded(info_hash))?;
        let channels = Channels {
            commands,
            stats,
            last_state,
            metainfo: known,
            discards: discards.subscribe(),
        };
        let setup = Setup {
            info_hash,
            is_private,
            peers: request.peers,
            down: request.down,
            up: request.up,
            announcer: self.announcer(tiers, info_hash)?,
            dht: tasks.dht.clone(),
            #[cfg(feature = "webseed")]
            web: self.web(&request.source),
        };
        let options = Options {
            is_sequential: request.sequential,
            seed_limit: request.seeding,
            upload_slots: request.upload_slots,
        };
        let is_paused = request.paused;
        // The caller may be on a thread of its own.
        let _runtime = self.runtime.enter();
        let crowd = Crowd::new(setup, self.shared.clone(), place, arrivals);
        match request.source {
            TorrentSource::Known { metainfo, storage } => {
                let what = What {
                    info: metainfo.info().clone(),
                    storage,
                    files: request.files,
                    resume: request.resume,
                    options,
                };
                let _ = channels.metainfo.set(metainfo);
                let torrent = Torrent::new(what, crowd, channels);
                tasks.torrents.spawn(torrent.run(is_paused));
            }
            TorrentSource::Magnet { link, folder } => {
                let wanted = Wanted {
                    link,
                    folder,
                    files: request.files,
                    resume: request.resume,
                    options,
                };
                let seeker = Seeker::new(wanted, crowd, channels);
                tasks.torrents.spawn(seeker.run(is_paused));
            }
        }
        Ok(handle)
    }

    /// What the web seeds of a torrent need, if it has any.
    #[cfg(feature = "webseed")]
    fn web(&self, source: &TorrentSource) -> Option<web::Setup> {
        let settings = self.web_seeds?;
        let allow_local = settings.allow_local;
        let (links, rule) = match source {
            TorrentSource::Known { metainfo, .. } => {
                let tiers = metainfo.tracker_tiers();
                let trackers = tiers.iter().flatten();
                (metainfo.web_seeds(), web::Rule::new(allow_local, trackers))
            }
            TorrentSource::Magnet { link, .. } => {
                let trackers = link.trackers();
                (link.web_seeds(), web::Rule::new(allow_local, trackers))
            }
        };
        (!links.is_empty()).then(|| web::Setup {
            net: self.net.clone(),
            links: links.to_vec(),
            rule,
        })
    }

    /// The client for the trackers of a torrent, if it has any.
    fn announcer(&self, tiers: Tiers, info_hash: InfoHash) -> Result<Option<Announcer>, Error> {
        if tiers.is_empty() {
            return Ok(None);
        }
        let Shared { peer_id, port, .. } = self.shared;
        let announcer = Announcer::new(self.net.clone(), info_hash, peer_id, port, tiers)
            // Its key is the one thing that can go wrong.
            .map_err(|_| Error::NoRandomBytes)?;
        Ok(Some(announcer))
    }

    /// A torrent that is there.
    pub fn get(&self, info_hash: InfoHash) -> Option<TorrentHandle> {
        self.torrents.get(info_hash)
    }

    /// All torrents, in no order.
    pub fn torrents(&self) -> Vec<TorrentHandle> {
        self.torrents.all()
    }

    /// [Stops](TorrentHandle::stop) all torrents at the same time and closes
    /// the port. Afterwards no task and no connection is left, and nothing
    /// can be added any more.
    ///
    /// Gives what to keep for the next run.
    pub async fn stop(&self) -> SessionState {
        // If the caller gives up waiting, this drops them all.
        let Some(mut tasks) = self.tasks().take() else {
            return SessionState::default();
        };
        tasks.listener.shutdown().await;
        let mut stops = JoinSet::new();
        for torrent in self.torrents() {
            stops.spawn(async move { (torrent.info_hash(), torrent.stop().await) });
        }
        let mut state = SessionState::default();
        while let Some(stopped) = stops.join_next().await {
            if let Ok((info_hash, Ok(last))) = stopped {
                state.torrents.push((info_hash, last));
            }
        }
        while tasks.torrents.join_next().await.is_some() {}
        if let Some(dht) = &tasks.dht {
            state.dht = dht.stop().await.ok();
        }
        state
    }

    /// The nodes of the DHT that are known, for [`DhtSettings::saved`] of
    /// the next run. Take them now and then, in case there is no
    /// [`stop`](Self::stop). `None` if the DHT is off or the session has
    /// ended.
    pub async fn dht_state(&self) -> Option<Vec<u8>> {
        let dht = self.dht()?;
        dht.state().await.ok()
    }

    /// Counts and sizes of the node of the DHT. `None` as with
    /// [`dht_state`](Self::dht_state).
    pub async fn dht_stats(&self) -> Option<Stats> {
        let dht = self.dht()?;
        dht.stats().await.ok()
    }

    fn dht(&self) -> Option<Dht> {
        self.tasks().as_ref()?.dht.clone()
    }

    fn tasks(&self) -> MutexGuard<'_, Option<Tasks>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
