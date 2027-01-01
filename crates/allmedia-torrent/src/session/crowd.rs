//! The peers of one torrent and those who name more of them.
//!
//! This is the half of a torrent that is the same whether or not it is known
//! what is in it: whom to dial and let in, the connections, the trackers. It
//! belongs to the task that owns the torrent, which hands it all the
//! [`News`] and calls [`Crowd::settle`] after each batch.

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout};
use tracing::debug;

use super::Throttle;
use super::addresses::{Addresses, PeerSource, usable};
use super::bans::Bans;
use super::config::Timing;
use super::dht;
use super::disk::Places;
use super::exchange::{Exchange, Records};
use super::handle::{PeerInfo, TorrentStats};
use super::listener::{Arrival, Place, offered};
use super::swarm::{Counters, Gone, Link, Newcomer, Swarm, Why};
use super::trackers::{self, PeerFinder, Report, TrackerInfo, TrackerList, Wish};
#[cfg(feature = "webseed")]
use super::web;
use super::wire::{self, FromPeer, NoPeer};
use crate::dht::Dht;
use crate::peer::{Block, Handshake};
use crate::picker::PeerKey;
use crate::tracker::{Announcer, Progress};
use crate::{Info, InfoHash, PeerId, metainfo};

/// News from peers that wait to be read. Each has 32 KiB at most.
const EVENTS: usize = 64;

/// Packets that wait for one socket.
const PACKETS: usize = 8;

/// How many addresses are dialled at the same time.
const MOST_DIALS: usize = 20;

/// With fewer peers than this, and nobody left to dial, trackers are asked
/// for more as soon as they allow it.
const FEW_PEERS: usize = 10;

/// While it still needs peers to download from, a torrent keeps one of so
/// many places free of those that connect to us. They can be anybody.
const KEPT_FREE: usize = 4;

/// So many addresses from other peers wait to be dialled. There are more where
/// they came from, and with few at a time it shows early who lies.
const MOST_EXCHANGED: usize = 50;

/// A new address may take the place of a useless peer so often.
const EVICT_EVERY: Duration = Duration::from_secs(10);

/// What all torrents of a session share.
#[derive(Debug, Clone)]
pub(super) struct Shared {
    pub(super) peer_id: PeerId,
    pub(super) port: u16,
    pub(super) connections: Arc<Semaphore>,
    pub(super) bans: Arc<Bans>,
    pub(super) disk: Places,
    pub(super) max_peers: usize,
    pub(super) max_peers_per_ip: usize,
    pub(super) disk_queue: usize,
    pub(super) timing: Timing,
}

/// What a torrent brings along.
pub(super) struct Setup {
    pub(super) info_hash: InfoHash,
    /// Its peers come from its trackers and the caller only (BEP 27).
    pub(super) is_private: bool,
    pub(super) peers: Vec<SocketAddr>,
    pub(super) down: Option<Arc<dyn Throttle>>,
    pub(super) up: Option<Arc<dyn Throttle>>,
    pub(super) announcer: Option<Announcer>,
    /// The node of the session. A private torrent does not use it.
    pub(super) dht: Option<Dht>,
    #[cfg(feature = "webseed")]
    pub(super) web: Option<web::Setup>,
}

type Dialled = (
    SocketAddr,
    OwnedSemaphorePermit,
    Result<(TcpStream, Handshake), NoPeer>,
);

/// Something has happened out there.
pub(super) enum News {
    Peer(PeerKey, FromPeer),
    Arrived(Arrival),
    Dialled(Dialled),
    Trackers(Report),
    Dht(dht::Report),
    /// The addresses of a peer that the caller named by its host.
    Found(Vec<SocketAddr>),
    /// A task broke off, and there is nothing to be done about it.
    Nothing,
}

/// What the last news have led to, for the owner of the files.
#[derive(Default)]
pub(super) struct Work {
    pub(super) writes: Vec<(Block, Vec<u8>, bool)>,
    pub(super) reads: Vec<(PeerKey, Vec<Block>)>,
    /// What is in the torrent, or why it is of no use.
    pub(super) details: Option<Result<Box<Info>, metainfo::Error>>,
}

/// See the [module](self).
pub(super) struct Crowd {
    info_hash: InfoHash,
    is_private: bool,
    shared: Shared,
    place: Place,
    arrivals: mpsc::Receiver<Arrival>,
    down: Option<Arc<dyn Throttle>>,
    up: Option<Arc<dyn Throttle>>,
    started: Instant,
    /// Peers are wanted.
    is_open: bool,
    /// They will be in a moment, so nobody is told that we have left.
    is_held: bool,

    /// None before the first check, and none after a failure. It is changed
    /// with [`set_swarm`](Self::set_swarm).
    pub(super) swarm: Option<Swarm>,
    /// What the word of peers was worth, while there is no swarm.
    records: Records,
    peers_made: u64,
    /// The tasks that read from peers and write to them.
    wires: JoinSet<()>,
    events: mpsc::Receiver<(PeerKey, FromPeer)>,
    to_events: mpsc::Sender<(PeerKey, FromPeer)>,
    addresses: Addresses,
    /// So many of the bans of the session are known to `addresses`.
    bans_noted: u64,
    /// Names of peers on their way to addresses.
    lookups: JoinSet<Vec<SocketAddr>>,
    dials: JoinSet<Dialled>,
    /// All attempts ever.
    dialled: u64,
    is_dial_due: bool,
    next_eviction: Duration,
    last_second: Duration,
    /// When there was last a peer that could help.
    met: Option<Instant>,

    trackers: TrackerList,
    /// The task that talks to them, if there are any.
    tracker_task: JoinSet<()>,
    reports: mpsc::Receiver<Report>,
    wish: watch::Sender<Wish>,

    /// The node of the session, unless it is off or the torrent private.
    dht: Option<Dht>,
    /// The task that looks there, and others that tell the node of nodes.
    dht_tasks: JoinSet<()>,
    dht_reports: mpsc::Receiver<dht::Report>,
    dht_line: dht::Line,

    /// The web seeds and what their requests need, unless there are none.
    #[cfg(feature = "webseed")]
    web: Option<(web::Loader, web::WebSeeds)>,

    /// Since the torrent was added.
    counters: Counters,
}

impl Crowd {
    /// Nobody is let in and nobody is asked before [`open`](Self::open).
    pub(super) fn new(
        setup: Setup,
        shared: Shared,
        place: Place,
        arrivals: mpsc::Receiver<Arrival>,
    ) -> Self {
        let (to_events, events) = mpsc::channel(EVENTS);
        let (wish, wishes) = watch::channel(Wish::default());
        let (to_reports, reports) = mpsc::channel(4);
        let mut trackers = TrackerList::default();
        let mut tracker_task = JoinSet::new();
        if let Some(announcer) = setup.announcer {
            trackers = TrackerList::new(announcer.tiers());
            let asking = trackers::run(announcer, wishes, to_reports, shared.timing);
            tracker_task.spawn(asking);
        }
        let dht = setup.dht.filter(|_| !setup.is_private);
        let (to_dht_reports, dht_reports) = mpsc::channel(64);
        let mut dht_tasks = JoinSet::new();
        if let Some(dht) = &dht
            && let Some(port) = NonZeroU16::new(shared.port)
        {
            let (dht, timing) = (dht.clone(), shared.timing);
            let wishes = wish.subscribe();
            let looker = dht::run(dht, setup.info_hash, port, wishes, to_dht_reports, timing);
            dht_tasks.spawn(looker);
        }
        place.show_dht(dht.is_some());
        #[cfg(feature = "webseed")]
        let web = setup.web.map(|web| {
            let (limit, owner) = (setup.down.clone(), to_events.clone());
            web::Loader::new(web, limit, shared.timing, owner)
        });
        let mut crowd = Self {
            info_hash: setup.info_hash,
            is_private: setup.is_private,
            place,
            arrivals,
            down: setup.down,
            up: setup.up,
            started: Instant::now(),
            is_open: false,
            is_held: false,
            swarm: None,
            records: Records::default(),
            peers_made: 0,
            wires: JoinSet::new(),
            events,
            to_events,
            addresses: Addresses::new(shared.timing.redial),
            bans_noted: 0,
            lookups: JoinSet::new(),
            dials: JoinSet::new(),
            dialled: 0,
            is_dial_due: false,
            next_eviction: Duration::ZERO,
            last_second: Duration::ZERO,
            met: None,
            trackers,
            tracker_task,
            reports,
            wish,
            dht,
            dht_tasks,
            dht_reports,
            dht_line: dht::Line::default(),
            #[cfg(feature = "webseed")]
            web,
            counters: Counters::default(),
            shared,
        };
        crowd.add_peers(PeerSource::Caller, setup.peers);
        crowd
    }

    /// The time since the torrent was added.
    pub(super) fn now(&self) -> Duration {
        self.started.elapsed()
    }

    /// The port of our DHT node, if this torrent may name it.
    pub(super) fn node_port(&self) -> Option<u16> {
        self.dht.as_ref().map(|dht| dht.local_addr().port())
    }

    pub(super) fn shared(&self) -> &Shared {
        &self.shared
    }

    /// What came and went since the torrent was added.
    pub(super) fn counters(&self) -> Counters {
        self.counters
    }

    // Open and closed.

    /// Lets peers in and looks for others.
    pub(super) fn open(&mut self) {
        self.is_open = true;
        self.place.open(true);
        self.is_dial_due = true;
    }

    /// Closes all connections and lets nobody in.
    pub(super) fn close(&mut self) -> Work {
        (self.is_open, self.is_held) = (false, false);
        self.place.open(false);
        // With the attempts go the connections that have come about and that
        // nobody has looked at yet.
        self.dials = JoinSet::new();
        self.addresses.release_dialled(self.now());
        while let Ok(arrival) = self.arrivals.try_recv() {
            drop(arrival);
        }
        if let Some(swarm) = &mut self.swarm {
            #[cfg(feature = "webseed")]
            if let Some((_, seeds)) = &mut self.web {
                seeds.close(swarm);
            }
            swarm.close_all(Why::Leaving);
        }
        self.settle(false)
    }

    /// Puts another swarm in the place of the last one, or none. Whoever has
    /// named addresses without anybody there is not forgiven by that.
    pub(super) fn set_swarm(&mut self, swarm: Option<Swarm>) {
        if let Some(exchange) = self.exchange() {
            self.records = std::mem::take(&mut exchange.records);
        }
        // What they are known as means nothing to the next one.
        #[cfg(feature = "webseed")]
        if let (Some((_, seeds)), Some(last)) = (&mut self.web, &mut self.swarm) {
            seeds.close(last);
        }
        self.swarm = swarm;
        let records = std::mem::take(&mut self.records);
        match self.exchange() {
            Some(exchange) => exchange.records = records,
            None => self.records = records,
        }
    }

    /// To be called after [`close`](Self::close) if it will be open again in
    /// a moment. Those who look for peers go on.
    pub(super) fn hold(&mut self) {
        self.is_held = true;
    }

    /// The torrent has turned out to be private. Whatever strangers have said
    /// is forgotten, where they are themselves as well, and none of them is
    /// asked again.
    pub(super) fn make_private(&mut self) {
        self.is_private = true;
        self.dht = None;
        self.dht_tasks = JoinSet::new();
        self.place.show_dht(false);
        self.addresses.keep(PeerSource::is_beyond_doubt);
    }

    // News.

    /// Waits for the next thing that happens. Nothing is lost if this is
    /// dropped before it ends. While `may_read` is false peers have to wait.
    pub(super) async fn next(&mut self, may_read: bool) -> News {
        tokio::select! {
            Some((key, event)) = self.events.recv(), if may_read => News::Peer(key, event),
            Some(arrival) = self.arrivals.recv() => News::Arrived(arrival),
            Some(dialled) = self.dials.join_next() => {
                dialled.map_or(News::Nothing, News::Dialled)
            }
            Some(found) = self.lookups.join_next() => News::Found(found.unwrap_or_default()),
            Some(report) = self.reports.recv() => News::Trackers(report),
            Some(report) = self.dht_reports.recv() => News::Dht(report),
            // The owner looks at the time now and then, and asks again.
            else => std::future::pending().await,
        }
    }

    pub(super) fn take(&mut self, news: News) {
        match news {
            News::Peer(key, event) => {
                self.event(key, event);
                // Those that are there as well, so that what they lead to is
                // worked out once.
                for _ in 1..EVENTS {
                    match self.events.try_recv() {
                        Ok((key, event)) => self.event(key, event),
                        Err(_) => break,
                    }
                }
            }
            News::Arrived(arrival) => self.arrived(arrival),
            News::Dialled((address, permit, result)) => self.dialled(address, permit, result),
            News::Trackers(report) => {
                self.trackers.note(&report);
                if let Ok(announced) = report.result {
                    let peers = announced.reply.peers.iter().map(|peer| peer.address);
                    self.add_peers(PeerSource::Tracker, peers);
                }
            }
            News::Dht(report) => {
                self.dht_line.note(&report);
                if let dht::Report::Peer(peer) = report {
                    self.add_peer(PeerSource::Dht, peer);
                }
            }
            News::Found(peers) => self.add_peers(PeerSource::Caller, peers),
            News::Nothing => {}
        }
    }

    fn event(&mut self, key: PeerKey, event: FromPeer) {
        let now = self.now();
        let Some(swarm) = &mut self.swarm else {
            return;
        };
        match event {
            FromPeer::Bytes(bytes) => swarm.bytes(key, &bytes, now),
            FromPeer::Sent(bytes) => swarm.sent(key, bytes, now),
            FromPeer::Ended(error) => {
                debug!(%error, "a connection has ended");
                swarm.close(key, Why::Ended);
            }
            #[cfg(feature = "webseed")]
            FromPeer::Web(news) => {
                if let Some((_, seeds)) = &mut self.web {
                    seeds.take(news, swarm, now);
                }
            }
        }
    }

    /// To be called a few times a second.
    pub(super) fn tick(&mut self) {
        // Those that have ended are still in there.
        while self.wires.try_join_next().is_some() {}
        while self.dht_tasks.try_join_next().is_some() {}
        self.is_dial_due = true;
        self.note_bans();
        let now = self.now();
        if self.is_open
            && let Some(swarm) = &mut self.swarm
            && now - self.last_second >= Duration::from_secs(1)
        {
            self.last_second = now;
            swarm.tick(now);
        }
    }

    /// Does what the last news have led to. While the disk is busy nothing
    /// new is asked for.
    pub(super) fn settle(&mut self, is_disk_busy: bool) -> Work {
        let now = self.now();
        let mut work = Work::default();
        #[cfg(feature = "webseed")]
        self.settle_web(is_disk_busy, now);
        if let Some(swarm) = &mut self.swarm {
            swarm.set_disk_busy(is_disk_busy);
            swarm.settle(now);
            if !swarm.needs_peers() {
                self.met = Some(Instant::now());
            }
            let output = std::mem::take(&mut swarm.output);
            let counters = swarm.take_counters();
            self.counters.uploaded += counters.uploaded;
            self.counters.downloaded += counters.downloaded;
            self.counters.wasted += counters.wasted;
            work.writes = output.writes;
            work.reads = output.reads;
            work.details = output.details;
            for (key, address, id) in output.listening {
                self.listens(key, address, id);
            }
            for gone in output.gone {
                self.gone(gone, now);
            }
            for node in output.nodes {
                if let Some(dht) = self.dht.clone() {
                    self.dht_tasks.spawn(async move {
                        let _ = dht.add_node(node).await;
                    });
                }
            }
        }
        self.take_exchanged();
        if std::mem::take(&mut self.is_dial_due) {
            self.dial();
        }
        work
    }

    /// Asks web seeds. What that means for peers they hear right after.
    #[cfg(feature = "webseed")]
    fn settle_web(&mut self, is_disk_busy: bool, now: Duration) {
        let (Some((loader, seeds)), Some(swarm)) = (&mut self.web, &mut self.swarm) else {
            return;
        };
        let may_ask = self.is_open && !is_disk_busy && swarm.search().is_none();
        let new_key = || {
            self.peers_made += 1;
            PeerKey(self.peers_made)
        };
        for order in seeds.settle(swarm, may_ask, new_key, now) {
            let number = order.number;
            let task = self.wires.spawn(web::load(loader.clone(), order));
            seeds.started(number, task);
        }
    }

    #[cfg(feature = "webseed")]
    pub(super) fn web_seeds(&self) -> Vec<web::WebSeedInfo> {
        let seeds = self.web.as_ref();
        seeds.map_or_else(Vec::new, |(_, seeds)| seeds.infos(self.now()))
    }

    // Peers come.

    /// The only way in for addresses.
    pub(super) fn add_peers(
        &mut self,
        source: PeerSource,
        peers: impl IntoIterator<Item = SocketAddr>,
    ) {
        for peer in peers {
            self.add_peer(source, peer);
        }
    }

    /// Takes the peers that `lookup` gives, whenever that is, as named by the
    /// caller.
    pub(super) fn look_up(
        &mut self,
        lookup: impl Future<Output = Vec<SocketAddr>> + Send + 'static,
    ) {
        self.lookups.spawn(lookup);
    }

    /// True if it is a new one that can be dialled.
    fn add_peer(&mut self, source: PeerSource, peer: SocketAddr) -> bool {
        let is_new = (source.is_for_private() || !self.is_private)
            && usable(peer).is_some_and(|peer| !self.shared.bans.is_banned(peer))
            && self.addresses.add(peer, source);
        self.is_dial_due |= is_new;
        is_new
    }

    /// Takes some of what other peers have told, if peers are wanted.
    fn take_exchanged(&mut self) {
        let waiting = self.addresses.waiting(PeerSource::PeerExchange);
        let room = MOST_EXCHANGED.saturating_sub(waiting);
        if !self.is_open || self.is_complete() || room == 0 {
            return;
        }
        let Some(exchange) = self.exchange() else {
            return;
        };
        for (address, witness) in exchange.candidates(room) {
            if self.add_peer(PeerSource::PeerExchange, address) {
                self.addresses.set_witness(address, witness);
            }
        }
    }

    fn exchange(&mut self) -> Option<&mut Exchange> {
        self.swarm.as_mut()?.exchange.as_mut()
    }

    /// Another torrent may have found out that somebody here is a bad one. As
    /// long as such an address counts as one that could be dialled, nobody
    /// looks for better ones.
    fn note_bans(&mut self) {
        let bans = &self.shared.bans;
        let count = bans.count();
        if self.bans_noted != count {
            self.bans_noted = count;
            self.addresses.ban_where(|address| bans.is_banned(address));
        }
    }

    fn dial(&mut self) {
        self.note_bans();
        let now = self.now();
        let (true, Some(swarm)) = (self.is_open, &mut self.swarm) else {
            return;
        };
        let max = self.shared.max_peers;
        let per_ip = self.shared.max_peers_per_ip;
        // Those that are under way count as well, or each call would add as
        // many again.
        let mut dials = self.addresses.dials_per_ip();
        let is_full = swarm.count() + self.dials.len() >= max
            || self.shared.connections.available_permits() == 0;
        // A seed that nobody uses has to make room for the other torrents.
        let is_needed = match swarm.is_complete() {
            true => self.shared.connections.available_permits() == 0,
            false => {
                is_full
                    && self.addresses.has_ready(now, |address, id, is_seed| {
                        let others = dials.get(&address.ip()).copied().unwrap_or(0);
                        swarm.may_dial(address, id, is_seed, others, per_ip)
                    })
            }
        };
        if now >= self.next_eviction {
            // Somebody worth dialling can be kept out by the limit for one IP
            // address alone. Then one that we dialled there makes room.
            let mut crowded = None;
            if !is_needed && !swarm.is_complete() {
                self.addresses.has_ready(now, |address, id, is_seed| {
                    let ip = address.ip();
                    let others = dials.get(&ip).copied().unwrap_or(0);
                    let is_kept_out = swarm.may_dial(address, id, is_seed, 0, usize::MAX)
                        && !swarm.may_dial(address, id, is_seed, others, per_ip)
                        && swarm.useless(Some((ip, false)), now).is_some();
                    crowded = is_kept_out.then_some((ip, false));
                    is_kept_out
                });
            }
            if is_needed || crowded.is_some() {
                self.next_eviction = now + EVICT_EVERY;
                swarm.evict(crowded, now);
            }
        }
        let room = max.saturating_sub(swarm.count() + self.dials.len());
        let room = room
            .min(MOST_DIALS.saturating_sub(self.dials.len()))
            .min(self.shared.connections.available_permits());
        let next = self.addresses.next(room, now, |address, id, is_seed| {
            let others = dials.entry(address.ip()).or_default();
            let may = swarm.may_dial(address, id, is_seed, *others, per_ip);
            *others += usize::from(may);
            may
        });
        for address in next {
            let Ok(permit) = self.shared.connections.clone().try_acquire_owned() else {
                self.addresses.released(address, now);
                continue;
            };
            let limit = self.shared.timing.connect;
            let ours = Handshake {
                reserved: offered(self.dht.is_some()),
                info_hash: self.info_hash,
                peer_id: self.shared.peer_id,
            };
            self.dialled += 1;
            self.dials.spawn(async move {
                let result = wire::dial(address, ours, limit).await;
                (address, permit, result)
            });
        }
    }

    fn dialled(
        &mut self,
        address: SocketAddr,
        permit: OwnedSemaphorePermit,
        result: Result<(TcpStream, Handshake), NoPeer>,
    ) {
        let now = self.now();
        self.is_dial_due = true;
        if self.is_open
            && let Some(witness) = self.addresses.take_witness(address)
            && let Some(exchange) = self.exchange()
            && !exchange.tried(witness, result.is_ok())
        {
            self.addresses.disown(witness);
        }
        let (socket, handshake) = match result {
            _ if !self.is_open => {
                self.addresses.released(address, now);
                return;
            }
            Ok(connected) => connected,
            Err(error) => {
                debug!(%address, %error, "no peer there");
                self.addresses.ended(address, now, false);
                return;
            }
        };
        let id = handshake.peer_id;
        let source = self.addresses.source(address);
        self.addresses.connected(address, id);
        let bans = &self.shared.bans;
        if id == self.shared.peer_id || bans.is_known(address.ip(), id) || bans.is_banned(address) {
            // That was us, or somebody who has connected to us before and
            // broke the rules, or was found out while we dialled.
            self.addresses.ban(address);
            return;
        }
        // Others can have connected to us in the meantime. An attempt keeps
        // none of them out, because most lead nowhere. If it is to the same
        // peer as another connection, one of the two goes anyway.
        let is_full = self.swarm.as_mut().is_some_and(|swarm| {
            swarm.count() >= self.shared.max_peers
                && !swarm.is_connected_to(id)
                && !swarm.evict(None, now)
        });
        if is_full {
            self.addresses.released(address, now);
            return;
        }
        let arrival = Arrival {
            socket,
            address,
            handshake,
            permit,
        };
        let source = source.unwrap_or(PeerSource::Caller);
        if !self.admit(arrival, source, false) {
            self.addresses.ended(address, now, false);
        }
    }

    /// Somebody has connected to us.
    fn arrived(&mut self, arrival: Arrival) {
        let now = self.now();
        let ip = arrival.address.ip();
        let bans = &self.shared.bans;
        if bans.is_out(ip) || bans.is_known(ip, arrival.handshake.peer_id) {
            return;
        }
        let (true, Some(swarm)) = (self.is_open, &mut self.swarm) else {
            return;
        };
        // The second connection to a peer takes the place of the first one or
        // none, so there is no need for more places. The other side thinks
        // the same of the two, and closes the one that has lost.
        let us = self.shared.peer_id;
        let old = swarm.double(arrival.handshake.peer_id);
        if old.is_some_and(|old| !swarm.wins_over(old, us, arrival.address, true, now)) {
            return;
        }
        // Nor does it add to those at its IP address, for the one it replaces
        // is there too. But that one was dialled, and we would dial somebody
        // else instead: without a limit, an address could turn all those we
        // dial into incoming ones, over and over.
        let most = match old {
            Some(_) => self.shared.max_peers_per_ip.saturating_mul(2),
            None => self.shared.max_peers_per_ip,
        };
        if swarm.count_from(ip, true) >= most && !swarm.evict(Some((ip, true)), now) {
            return;
        }
        let max = self.shared.max_peers;
        let is_full = swarm.count() >= max
            || !swarm.is_complete() && swarm.incoming() >= max - max / KEPT_FREE;
        if old.is_none() && is_full && !swarm.evict(None, now) {
            return;
        }
        self.admit(arrival, PeerSource::Incoming, true);
    }

    /// Starts to talk to somebody who shook hands with us. False if there is
    /// a connection to that peer already.
    fn admit(&mut self, arrival: Arrival, source: PeerSource, is_incoming: bool) -> bool {
        let now = self.now();
        let us = self.shared.peer_id;
        let Some(swarm) = &mut self.swarm else {
            return false;
        };
        let Arrival {
            socket,
            address,
            handshake,
            permit,
        } = arrival;
        if !swarm.settle_double(us, handshake.peer_id, address, is_incoming, now) {
            return false;
        }
        self.peers_made += 1;
        let key = PeerKey(self.peers_made);
        let (from, to) = socket.into_split();
        let (packets, to_send) = mpsc::channel(PACKETS);
        let held = Arc::new(AtomicBool::new(false));
        let patience = self.shared.timing.idle;
        let (reader, writer) = (self.to_events.clone(), self.to_events.clone());
        let read = wire::read(key, from, reader, self.down.clone(), held.clone());
        let write = wire::write(key, to, to_send, writer, self.up.clone(), patience);
        let link = Link {
            packets,
            tasks: [self.wires.spawn(read), self.wires.spawn(write)],
            held,
            _permit: permit,
        };
        let newcomer = Newcomer {
            address,
            source,
            is_incoming,
            handshake,
            link,
        };
        swarm.join(key, newcomer, now);
        true
    }

    /// A peer that connected to us says that it accepts connections at
    /// `address`.
    fn listens(&mut self, key: PeerKey, address: SocketAddr, id: PeerId) {
        let Some(swarm) = &mut self.swarm else {
            return;
        };
        if self.shared.bans.is_banned(address) {
            // A bad one is back, with another name.
            swarm.close(key, Why::Banned);
            return;
        }
        // Only if nobody else has named it: a peer can claim to be at any
        // port, and must not be able to speak for another one. If somebody
        // names it later, the claim is forgotten. Until then, what counts as
        // connected here has to be what the swarm names when the peer goes, or
        // it would never be free again.
        if self.addresses.add(address, PeerSource::Incoming)
            && let Some(address) = usable(address)
            && swarm.set_dial(key, address)
        {
            self.addresses.claimed(address, id);
        }
    }

    fn gone(&mut self, gone: Gone, now: Duration) {
        self.is_dial_due = true;
        if gone.why.is_offence() {
            self.shared.bans.offence(gone.ip, gone.id);
            self.addresses.ban_peer(gone.ip, gone.id);
            if let Some(swarm) = &mut self.swarm {
                swarm.close_banned(&gone);
            }
        }
        let Some(address) = gone.dial else {
            return;
        };
        if gone.is_incoming && !self.addresses.is_claim(address) {
            // Somebody better has named the address since, or it was dialled.
            // What this peer did says nothing about it.
            return;
        }
        self.addresses.set_seed(address, gone.is_seed);
        if gone.why.is_offence() && !gone.is_incoming {
            self.shared.bans.ban(address);
        }
        match gone.why {
            Why::Broke | Why::BadPiece => self.addresses.ban(address),
            Why::Leaving => self.addresses.released(address, now),
            // It has all we have. When more is wanted it is welcome again.
            Why::Useless if gone.is_seed && self.is_complete() => {
                self.addresses.released(address, now);
            }
            _ => self.addresses.ended(address, now, gone.was_good),
        }
    }

    // What others want to know.

    pub(super) fn is_complete(&self) -> bool {
        self.swarm.as_ref().is_some_and(Swarm::is_complete)
    }

    /// True if there are few peers that are of use, and nobody that is worth
    /// dialling now.
    fn is_hungry(&self) -> bool {
        self.swarm.as_ref().is_some_and(|swarm| {
            let few = FEW_PEERS.min(self.shared.max_peers);
            !swarm.is_complete()
                && (swarm.count() + self.dials.len() < few || swarm.needs_peers())
                && !self.has_candidate(swarm)
        })
    }

    /// True if there is nobody at all who can help, now or soon.
    fn is_lonely(&self) -> bool {
        self.dials.is_empty()
            && self.is_hungry()
            && self.swarm.as_ref().is_some_and(Swarm::needs_peers)
    }

    /// True if there is an address that is worth dialling now.
    fn has_candidate(&self, swarm: &Swarm) -> bool {
        let per_ip = self.shared.max_peers_per_ip;
        let dials = self.addresses.dials_per_ip();
        self.addresses
            .has_ready(self.now(), |address, id, is_seed| {
                let others = dials.get(&address.ip()).copied().unwrap_or(0);
                swarm.may_dial(address, id, is_seed, others, per_ip)
            })
    }

    /// Lets those who look for peers know how it is going. `left` is what is
    /// missing of the torrent, in bytes.
    pub(super) fn tell(&self, left: u64) {
        let wish = Wish {
            active: self.is_open || self.is_held,
            hungry: self.is_hungry(),
            lonely: self.is_lonely(),
            is_private: self.is_private,
            met: self.met,
            progress: Progress {
                uploaded: self.counters.uploaded,
                downloaded: self.counters.downloaded,
                left,
            },
        };
        self.wish.send_if_modified(|old| {
            let is_news = old.is_news(&wish);
            *old = wish;
            is_news
        });
    }

    /// Fills in what is about peers.
    pub(super) fn fill(&self, stats: &mut TorrentStats) {
        let now = self.now();
        if let Some(swarm) = &self.swarm {
            stats.peers = swarm.count();
            stats.seeds = swarm.seeds();
            (stats.down_speed, stats.up_speed) = swarm.speeds(now);
            stats.buffered += swarm.memory();
        }
        stats.downloaded = self.counters.downloaded;
        stats.uploaded = self.counters.uploaded;
        stats.wasted = self.counters.wasted;
        stats.addresses = self.addresses.count();
        stats.dials = self.dialled;
    }

    pub(super) fn peers(&self) -> Vec<PeerInfo> {
        let swarm = self.swarm.as_ref();
        swarm.map_or_else(Vec::new, |swarm| swarm.infos(self.now()))
    }

    pub(super) fn trackers(&self) -> Vec<TrackerInfo> {
        let mut all = self.trackers.list();
        all.extend(self.dht.iter().map(|_| TrackerInfo {
            name: PeerFinder::Dht,
            state: self.dht_line.state(),
        }));
        all
    }

    // The end.

    /// Ends the tasks that move bytes, and those that look for the addresses
    /// of names. The crowd is closed already.
    pub(super) async fn hang_up(&mut self) {
        self.lookups.shutdown().await;
        self.wires.shutdown().await;
    }

    /// Ends those who look for peers. The DHT forgets us by itself. Trackers
    /// get a moment to hear that we have left, for as long as the result is
    /// waited for.
    pub(super) fn say_goodbye(&mut self) -> impl Future<Output = ()> + 'static {
        // The task ends when there is nobody left to make a wish. It has a
        // time limit for the trackers; the second is for itself.
        let mut trackers = std::mem::take(&mut self.tracker_task);
        let limit = self.shared.timing.goodbye + Duration::from_secs(1);
        (self.wish, _) = watch::channel(Wish::default());
        self.reports.close();
        self.dht_reports.close();
        let mut dht_tasks = std::mem::take(&mut self.dht_tasks);
        async move {
            let _ = timeout(limit, trackers.join_next()).await;
            trackers.shutdown().await;
            dht_tasks.shutdown().await;
        }
    }
}
