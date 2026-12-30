//! The peers of one torrent and what is said to them.
//!
//! This joins [`Picker`], [`Choker`] and [`Connection`]. It opens no socket
//! and no file: bytes come in through [`Swarm::bytes`], and what is to be
//! written, read and noted elsewhere is gathered in [`Output`] for the owner
//! of the torrent, which calls [`Swarm::settle`] after each batch of news.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::task::AbortHandle;
use tracing::debug;

use super::addresses::PeerSource;
use super::config::Timing;
use super::exchange::Exchange;
use super::handle::PeerInfo;
use super::listener::offered;
use super::wire::Packet;
use crate::metadata::{Action, Fetch, Serve};
use crate::metainfo;
use crate::peer::{
    ALLOWED_FAST_COUNT, Bitfield, Block, Connection, Decoder, Event, ExtendedHandshake, Extensions,
    Handshake, Message, MetadataMessage, allowed_fast_set,
};
use crate::pex::{self, PexMessage};
use crate::picker::rate::Rate;
use crate::picker::{Choker, PeerKey, Picker, PickerError, Priority, Received};
use crate::{Info, InfoHash, PeerId};

/// The longest extension message we take. Those we know of have 16 KiB and a
/// little more.
const EXTENDED_LIMIT: u32 = 64 * 1024;

/// How many bytes of blocks may be between the disk and the socket of a peer
/// that is served.
const SERVED_AT_ONCE: u32 = 256 * 1024;

/// How many bytes that are not of blocks may wait for a peer. One that does
/// not even take those is of no use.
const MOST_CONTROL: usize = 256 * 1024;

/// The numbers under which peers send us the messages of these extensions.
const OUR_METADATA: u8 = 1;
const OUR_PEX: u8 = 2;

/// What stands for the info dictionary as long as nobody knows it: a torrent
/// of one empty file.
const NO_DETAILS: &[u8] = b"d6:lengthi0e4:name1:-12:piece lengthi16384e6:pieces0:e";

/// How many bytes of details may wait for a peer. What else it has asked for
/// is answered when those are on their way.
const DETAILS_AT_ONCE: usize = 32 * 1024;

/// How many requests for details a peer may have waiting. What goes beyond is
/// refused at once.
const MOST_DETAILS: usize = 64;

/// How many requests of a peer we say that we keep.
const REQUEST_QUEUE: u32 = 250;

/// A peer that sent nothing in so many time limits in a row has to go.
const MOST_TIMEOUTS: u32 = 3;

/// A block is asked for elsewhere after so many time limits, however much
/// else its peer sends.
const LAST_LIMIT: u32 = 10;

/// So many requests of ours a peer may leave open, with those taken back. It
/// has to answer them all if it knows the fast extension.
const MOST_UNANSWERED: usize = 4096;

/// How many peers that have left are remembered. One of them can turn out to
/// have sent a bad piece.
const MOST_DEPARTED: usize = 512;

/// The seconds over which speeds are shown.
const SPEED_WINDOW: usize = 5;

/// What the tasks of a peer are held by. They end when this is dropped.
#[derive(Debug)]
pub(super) struct Link {
    pub(super) packets: mpsc::Sender<Packet>,
    pub(super) tasks: [AbortHandle; 2],
    /// Our own limit keeps us from reading what the peer has sent.
    pub(super) held: Arc<AtomicBool>,
    /// The place among the connections of the session.
    pub(super) _permit: OwnedSemaphorePermit,
}

impl Drop for Link {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Somebody who shook hands with us.
#[derive(Debug)]
pub(super) struct Newcomer {
    pub(super) address: SocketAddr,
    pub(super) source: PeerSource,
    /// It connected to us, so its port says nothing.
    pub(super) is_incoming: bool,
    pub(super) handshake: Handshake,
    pub(super) link: Link,
}

/// Why a connection was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// The other side closed it, or the network did.
    Ended,
    /// The peer broke the rules of the protocol.
    Broke,
    /// The peer sent a bad piece.
    BadPiece,
    /// The peer does not answer, or takes nothing.
    Silent,
    /// Neither side has anything for the other.
    Useless,
    /// The torrent does not want peers any more.
    Leaving,
    /// There is another connection to the same peer.
    Double,
    /// It listens where a bad peer was found before.
    Banned,
}

impl Why {
    /// True if the peer is to blame, and never to be seen again.
    pub(super) fn is_offence(self) -> bool {
        matches!(self, Self::Broke | Self::BadPiece)
    }
}

/// A connection that has ended.
#[derive(Debug, Clone, Copy)]
pub(super) struct Gone {
    pub(super) ip: IpAddr,
    /// The name it gave itself.
    pub(super) id: PeerId,
    /// It connected to us. So it has only claimed that it is at `dial`.
    pub(super) is_incoming: bool,
    /// Where the peer can be dialled, if we know.
    pub(super) dial: Option<SocketAddr>,
    pub(super) why: Why,
    /// It gave us something, or took something.
    pub(super) was_good: bool,
    pub(super) is_seed: bool,
}

/// What others have to do.
#[derive(Debug, Default)]
pub(super) struct Output {
    /// Blocks to write, and whether each completes its piece.
    pub(super) writes: Vec<(Block, Vec<u8>, bool)>,
    /// Blocks to read for a peer.
    pub(super) reads: Vec<(PeerKey, Vec<Block>)>,
    pub(super) gone: Vec<Gone>,
    /// Peers that connected to us, are still there, and say at which address
    /// they listen. Each is in here once in its life.
    pub(super) listening: Vec<(PeerKey, SocketAddr, PeerId)>,
    /// Nodes of the DHT that peers run. Each peer names one in its life.
    pub(super) nodes: Vec<SocketAddrV4>,
    /// The details of the torrent, if they were looked for. They come once.
    pub(super) details: Option<Result<Box<Info>, metainfo::Error>>,
    /// Pieces that were checked, and whether they are good.
    #[cfg(feature = "webseed")]
    pub(super) checked: Vec<(u32, bool)>,
    /// Who has sent a bad piece and is not a peer.
    #[cfg(feature = "webseed")]
    pub(super) accused: Vec<PeerKey>,
}

/// Bytes of blocks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Counters {
    pub(super) uploaded: u64,
    pub(super) downloaded: u64,
    /// Received for nothing: twice, or as a part of a bad piece.
    pub(super) wasted: u64,
}

/// What every torrent of a session shares.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rules {
    pub(super) timing: Timing,
    pub(super) upload_slots: usize,
    /// The port that peers are told.
    pub(super) port: u16,
    /// The port of our DHT node, if there is one and the torrent may use it.
    pub(super) node_port: Option<u16>,
}

struct Peer {
    address: SocketAddr,
    /// Where it can be dialled.
    dial: Option<SocketAddr>,
    /// It connected to us and has said where it listens. That counts once.
    has_said_port: bool,
    source: PeerSource,
    is_incoming: bool,
    id: PeerId,
    client: Option<String>,
    link: Link,
    connection: Connection,
    /// Taken out while a message borrows from it.
    decoder: Option<Decoder>,
    /// What is to be sent and does not fit into the channel yet.
    queue: VecDeque<Packet>,
    /// How many bytes in `queue` are not of blocks.
    control: usize,
    /// When each open request was made.
    asked: HashMap<Block, Duration>,
    /// Requests we have taken back and that a peer with the fast extension
    /// still answers, one way or the other. A block can be in here more than
    /// once.
    taken_back: Vec<Block>,
    /// Of the requests that were answered, when the latest was made.
    latest_answered: Duration,
    /// Time limits in a row in which nothing came.
    timeouts: u32,
    /// Pieces of the details it wants.
    details: VecDeque<u32>,
    /// It has named its DHT node. That counts once.
    has_said_node: bool,
    /// It says that it has the details.
    has_details: bool,
    /// So many pieces of them it was asked for and has not answered.
    details_owed: u32,
    /// It gave us details, or took some.
    has_shared_details: bool,
    /// Blocks it wants and that nobody has begun to read.
    uploads: VecDeque<Block>,
    /// Bytes of blocks that are being read or sent.
    in_flight: u32,
    joined: Duration,
    last_received: Duration,
    last_sent: Duration,
    /// When the last block came, or our limit last held us up.
    last_block: Duration,
    /// When the last block came or went.
    last_use: Duration,
    down: Rate<SPEED_WINDOW>,
    up: Rate<SPEED_WINDOW>,
    downloaded: u64,
    uploaded: u64,
}

impl Peer {
    fn is_seed(&self) -> bool {
        self.connection.peer_pieces().is_some_and(Bitfield::is_all)
    }

    /// True if this answer is to a request that was taken back. Answers come
    /// in the order of the requests.
    fn is_taken_back(&mut self, block: Block) -> bool {
        let found = self.taken_back.iter().position(|taken| *taken == block);
        found.is_some_and(|at| {
            self.taken_back.swap_remove(at);
            true
        })
    }

    /// Bytes it keeps in memory here.
    fn memory(&self) -> usize {
        let queued: usize = self.queue.iter().map(|packet| packet.bytes.len()).sum();
        let decoder = self.decoder.as_ref().map_or(0, Decoder::memory);
        queued + decoder + self.connection.memory() + self.in_flight as usize
    }
}

/// How a search for the details of a torrent is going.
#[derive(Debug, Clone, Copy)]
pub(super) struct Search {
    /// How many peers say that they have them.
    pub(super) sources: usize,
    /// Nobody is left who can be asked.
    pub(super) needs_peers: bool,
    /// How much has arrived.
    pub(super) percent: u8,
}

/// See the [module](self).
///
/// As long as nobody knows what is in the torrent, this is one without pieces
/// that asks its peers for the details and for nothing else. No peer can tell
/// it from one that has just begun.
pub(super) struct Swarm {
    info: Info,
    rules: Rules,
    picker: Picker,
    choker: Choker,
    /// Gets the details of the torrent from peers, if they are not known.
    fetch: Option<Fetch<PeerKey>>,
    /// Hands them to those who have only a magnet link.
    serve: Serve<PeerKey>,
    /// `None` for a private torrent.
    pub(super) exchange: Option<Exchange>,
    /// Other files are about to be wanted. Until then the picker may want
    /// nothing at all, and that does not make the torrent complete.
    is_changing: bool,
    is_seeding: bool,
    peers: BTreeMap<PeerKey, Peer>,
    /// Peers that have left.
    departed: BTreeMap<PeerKey, Gone>,
    /// Too much waits for the disk, so nothing new is asked for.
    is_disk_busy: bool,
    /// Whom to ask for blocks in the next [`settle`](Self::settle).
    to_ask: BTreeSet<PeerKey>,
    ask_all: bool,
    /// Who has something in the queue.
    to_flush: BTreeSet<PeerKey>,
    counters: Counters,
    down: Rate<SPEED_WINDOW>,
    up: Rate<SPEED_WINDOW>,
    pub(super) output: Output,
}

impl Swarm {
    /// A swarm without peers, for a torrent of which `have` is there.
    pub(super) fn new(
        info: Info,
        have: &Bitfield,
        files: &[Priority],
        rules: Rules,
        seed: u64,
    ) -> Result<Self, PickerError> {
        let mut picker = Picker::new(&info, have, seed)?;
        picker.set_files(files)?;
        let mut choker = Choker::new(seed.rotate_left(32));
        choker.set_slots(rules.upload_slots);
        let is_seeding = picker.is_complete();
        choker.set_seeding(is_seeding);
        Ok(Self {
            fetch: None,
            serve: Serve::new(info.as_bytes()),
            exchange: pex::is_allowed(&info).then(Exchange::default),
            info,
            rules,
            picker,
            choker,
            is_changing: false,
            is_seeding,
            peers: BTreeMap::new(),
            departed: BTreeMap::new(),
            is_disk_busy: false,
            to_ask: BTreeSet::new(),
            ask_all: false,
            to_flush: BTreeSet::new(),
            counters: Counters::default(),
            down: Rate::new(),
            up: Rate::new(),
            output: Output::default(),
        })
    }

    /// A swarm for a torrent of which only the name is known.
    pub(super) fn searching(info_hash: InfoHash, rules: Rules, seed: u64) -> Self {
        let info = Info::from_bytes(NO_DETAILS).expect("a torrent without a byte is one");
        let mut swarm = Self::new(info, &Bitfield::none(0), &[Priority::Normal], rules, seed)
            .expect("it is small enough and has one file");
        swarm.fetch = Some(Fetch::new(info_hash));
        swarm.serve = Serve::nothing();
        swarm.is_seeding = false;
        swarm.choker.set_seeding(false);
        swarm
    }

    // What the owner wants to know.

    /// True if every wanted piece is there.
    pub(super) fn is_complete(&self) -> bool {
        self.fetch.is_none() && !self.is_changing && self.picker.is_complete()
    }

    /// How the search for the details is going, if this is one.
    pub(super) fn search(&self) -> Option<Search> {
        let fetch = self.fetch.as_ref()?;
        let percent = fetch.progress().map_or(0, |(bytes, size)| {
            // It is there when it is found to be the right one.
            (bytes as u64 * 100 / u64::from(size.max(1))).min(99) as u8
        });
        Some(Search {
            sources: self.peers.values().filter(|peer| peer.has_details).count(),
            needs_peers: fetch.needs_peers(),
            percent,
        })
    }

    /// True if none of the peers can help.
    pub(super) fn needs_peers(&self) -> bool {
        self.peers.is_empty() || self.fetch.as_ref().is_some_and(Fetch::needs_peers)
    }

    pub(super) fn pieces(&self) -> &Bitfield {
        self.picker.pieces()
    }

    /// What came and went since the last call.
    pub(super) fn take_counters(&mut self) -> Counters {
        std::mem::take(&mut self.counters)
    }

    pub(super) fn count(&self) -> usize {
        self.peers.len()
    }

    pub(super) fn seeds(&self) -> usize {
        self.peers.values().filter(|peer| peer.is_seed()).count()
    }

    /// Bytes per second from peers and to them.
    pub(super) fn speeds(&self, now: Duration) -> (u64, u64) {
        (self.down.per_second(now), self.up.per_second(now))
    }

    pub(super) fn memory(&self) -> usize {
        let peers: usize = self.peers.values().map(Peer::memory).sum();
        peers + self.fetch.as_ref().map_or(0, Fetch::memory)
    }

    pub(super) fn is_connected_to(&self, id: PeerId) -> bool {
        self.peers.values().any(|peer| peer.id == id)
    }

    pub(super) fn incoming(&self) -> usize {
        self.peers.values().filter(|peer| peer.is_incoming).count()
    }

    /// Connections with an IP address that began on the given side.
    pub(super) fn count_from(&self, ip: IpAddr, is_incoming: bool) -> usize {
        let same = |peer: &&Peer| peer.address.ip() == ip && peer.is_incoming == is_incoming;
        self.peers.values().filter(same).count()
    }

    /// True if it is of use to dial an address: `id` was there the last time,
    /// and `is_seed` if it had every piece. `others` are being dialled at the
    /// same IP address; with those we have dialled before there may be
    /// `per_ip`.
    pub(super) fn may_dial(
        &self,
        address: SocketAddr,
        id: Option<PeerId>,
        is_seed: bool,
        others: usize,
        per_ip: usize,
    ) -> bool {
        !(is_seed && self.is_complete())
            && id.is_none_or(|id| !self.is_connected_to(id))
            && others + self.count_from(address.ip(), false) < per_ip
    }

    pub(super) fn infos(&self, now: Duration) -> Vec<PeerInfo> {
        let info = |(key, peer): (&PeerKey, &Peer)| PeerInfo {
            address: peer.address,
            source: peer.source,
            is_incoming: peer.is_incoming,
            client: peer.client.clone(),
            pieces: peer.connection.peer_pieces().map_or(0, Bitfield::count),
            is_seed: peer.is_seed(),
            downloaded: peer.downloaded,
            uploaded: peer.uploaded,
            down_speed: peer.down.per_second(now),
            up_speed: peer.up.per_second(now),
            is_serving_us: !peer.connection.is_choked_by_peer(),
            is_served: !peer.connection.is_choking_peer(),
            is_interesting: peer.connection.is_interested(),
            is_interested: peer.connection.is_peer_interested(),
            is_snubbed: self.choker.is_snubbed(*key, now),
        };
        self.peers.iter().map(info).collect()
    }

    // Peers come and go.

    /// Takes somebody in. The caller has seen to the limits.
    pub(super) fn join(&mut self, key: PeerKey, newcomer: Newcomer, now: Duration) {
        let Newcomer {
            address,
            source,
            is_incoming,
            handshake,
            link,
        } = newcomer;
        let pieces = self.picker.pieces().pieces();
        // Peers may name any piece while nobody knows how many there are.
        let known = self.fetch.is_none().then_some(pieces);
        let peer = Peer {
            address,
            dial: (!is_incoming).then_some(address),
            has_said_port: false,
            source,
            is_incoming,
            id: handshake.peer_id,
            client: None,
            link,
            connection: Connection::new(
                offered(self.rules.node_port.is_some()),
                handshake.reserved,
                known,
            ),
            decoder: Some(Decoder::new(known).with_extended_limit(EXTENDED_LIMIT)),
            queue: VecDeque::new(),
            control: 0,
            asked: HashMap::new(),
            taken_back: Vec::new(),
            latest_answered: Duration::ZERO,
            timeouts: 0,
            details: VecDeque::new(),
            has_said_node: false,
            has_details: false,
            details_owed: 0,
            has_shared_details: false,
            uploads: VecDeque::new(),
            in_flight: 0,
            joined: now,
            last_received: now,
            last_sent: now,
            last_block: now,
            last_use: now,
            down: Rate::new(),
            up: Rate::new(),
            downloaded: 0,
            uploaded: 0,
        };
        let is_fast = peer.connection.is_fast();
        let is_extended = peer.connection.has_extension_protocol();
        let has_node = handshake.reserved.has_dht();
        if let Some(exchange) = &mut self.exchange {
            exchange.joined(key, address.ip(), (!is_incoming).then(|| address.port()));
        }
        self.peers.insert(key, peer);
        self.picker.join(key, Bitfield::none(pieces));
        self.choker.join(key, now);

        let ours = self.picker.pieces().clone();
        if is_fast && self.fetch.is_none() && ours.is_all() {
            self.say(key, &Message::HaveAll);
        } else if is_fast && ours.is_none() {
            self.say(key, &Message::HaveNone);
        } else if !ours.is_none() {
            self.say(key, &Message::Bitfield(ours.as_bytes()));
        }
        if is_extended {
            let mut extensions = Extensions::from_iter([(MetadataMessage::NAME, OUR_METADATA)]);
            if self.exchange.is_some() {
                extensions.insert(PexMessage::NAME, OUR_PEX);
            }
            let hello = ExtendedHandshake {
                extensions,
                metadata_size: self.serve.size(),
                port: Some(self.rules.port),
                client: Some(concat!("All Media Downloader ", env!("CARGO_PKG_VERSION")).into()),
                your_ip: Some(address.ip()),
                request_queue: Some(REQUEST_QUEUE),
            };
            let payload = hello.to_bytes();
            self.say(
                key,
                &Message::Extended {
                    id: 0,
                    payload: &payload,
                },
            );
        }
        if has_node && let Some(port) = self.rules.node_port {
            self.say(key, &Message::Port(port));
        }
        if is_fast
            && self.fetch.is_none()
            && self.rules.upload_slots > 0
            && let IpAddr::V4(ip) = address.ip()
        {
            let set = allowed_fast_set(ip, self.info.info_hash(), pieces, ALLOWED_FAST_COUNT);
            for piece in set.into_iter().filter(|piece| ours.get(*piece)) {
                self.say(key, &Message::AllowedFast(piece));
            }
        }
    }

    /// Says where a peer that connected to us can be dialled. False if it has
    /// gone, or can be dialled elsewhere.
    pub(super) fn set_dial(&mut self, key: PeerKey, address: SocketAddr) -> bool {
        match self.peers.get_mut(&key) {
            Some(peer) if peer.dial.is_none() => {
                peer.dial = Some(address);
                true
            }
            _ => false,
        }
    }

    /// Ends a connection.
    pub(super) fn close(&mut self, key: PeerKey, why: Why) {
        let Some(peer) = self.peers.remove(&key) else {
            return;
        };
        debug!(address = %peer.address, ?why, "a peer is gone");
        self.picker.leave(key);
        self.choker.leave(key);
        self.serve.left(key);
        if let Some(fetch) = &mut self.fetch {
            fetch.left(key);
        }
        if let Some(exchange) = &mut self.exchange {
            exchange.left(key);
        }
        self.to_ask.remove(&key);
        self.to_flush.remove(&key);
        self.output.listening.retain(|(peer, ..)| *peer != key);
        self.ask_all = true;
        let gone = Gone {
            ip: peer.address.ip(),
            id: peer.id,
            is_incoming: peer.is_incoming,
            dial: peer.dial,
            why,
            was_good: peer.downloaded + peer.uploaded > 0 || peer.has_shared_details,
            is_seed: peer.is_seed(),
        };
        self.departed.insert(key, gone);
        if self.departed.len() > MOST_DEPARTED {
            self.departed.pop_first();
        }
        self.output.gone.push(gone);
    }

    pub(super) fn close_all(&mut self, why: Why) {
        for key in self.keys() {
            self.close(key, why);
        }
    }

    /// Closes what else there is to a peer that has turned out to be a bad
    /// one: it may have come back before that was known.
    pub(super) fn close_banned(&mut self, gone: &Gone) {
        let is_same = |peer: &Peer| {
            let ip = peer.address.ip();
            let is_there = !gone.is_incoming && gone.dial.is_some() && peer.dial == gone.dial;
            is_there || (ip == gone.ip && peer.id == gone.id)
        };
        let same = self.peers.iter().filter(|(_, peer)| is_same(peer));
        let same: Vec<PeerKey> = same.map(|(key, _)| *key).collect();
        for key in same {
            self.close(key, Why::Banned);
        }
    }

    /// Decides between a connection that has just come about and one we have
    /// to the same peer. True if there is a place for the new one, because
    /// there was none or the old one is closed.
    pub(super) fn settle_double(
        &mut self,
        us: PeerId,
        them: PeerId,
        address: SocketAddr,
        is_incoming: bool,
        now: Duration,
    ) -> bool {
        let Some(old) = self.double(them) else {
            return true;
        };
        let has_won = self.wins_over(old, us, address, is_incoming, now);
        if has_won {
            self.close(old, Why::Double);
        }
        has_won
    }

    /// The connection we have to this peer.
    pub(super) fn double(&self, them: PeerId) -> Option<PeerKey> {
        let is_same = |(_, peer): &(&PeerKey, &Peer)| peer.id == them;
        self.peers.iter().find(is_same).map(|(key, _)| *key)
    }

    /// True if a new connection to the peer `old` takes the place of that one.
    ///
    /// When two peers dial each other at the same moment, both have to close
    /// the same one of the two connections. The one stays that was opened by
    /// the side with the greater id. Later, or from elsewhere, somebody may
    /// only pretend to be that peer, and the old connection stays.
    pub(super) fn wins_over(
        &self,
        old: PeerKey,
        us: PeerId,
        address: SocketAddr,
        is_incoming: bool,
        now: Duration,
    ) -> bool {
        self.peers.get(&old).is_some_and(|old| {
            let opened_by_greater = is_incoming == (old.id.as_bytes() > us.as_bytes());
            let is_same_moment = old.is_incoming != is_incoming
                && old.address.ip() == address.ip()
                && now.saturating_sub(old.joined) < self.rules.timing.connect;
            is_same_moment && opened_by_greater
        })
    }

    /// Closes the connection that was of no use for longest, if there is one
    /// that had its chance: any, or one of `those`, which are at an IP address
    /// and incoming or not. True if that made room.
    pub(super) fn evict(&mut self, those: Option<(IpAddr, bool)>, now: Duration) -> bool {
        let first = self.useless(those, now);
        if let Some(key) = first {
            self.close(key, Why::Useless);
        }
        first.is_some()
    }

    /// The connection that [`evict`](Self::evict) would close.
    pub(super) fn useless(&self, those: Option<(IpAddr, bool)>, now: Duration) -> Option<PeerKey> {
        let useless = self.peers.iter().filter(|(_, peer)| {
            those.is_none_or(|those| those == (peer.address.ip(), peer.is_incoming))
                && now.saturating_sub(peer.last_use) >= self.rules.timing.useless
        });
        let first = useless.min_by_key(|(_, peer)| peer.last_use);
        first.map(|(key, _)| *key)
    }

    fn keys(&self) -> Vec<PeerKey> {
        self.peers.keys().copied().collect()
    }

    // What peers say.

    /// Bytes have come from a peer.
    pub(super) fn bytes(&mut self, key: PeerKey, bytes: &[u8], now: Duration) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        peer.last_received = now;
        // It is there except in this function.
        let Some(mut decoder) = peer.decoder.take() else {
            return;
        };
        let mut input = bytes;
        loop {
            let message = match decoder.decode(&mut input) {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(error) => {
                    debug!(%error, "a peer broke the rules");
                    self.close(key, Why::Broke);
                    return;
                }
            };
            // An event can end the connection.
            let Some(peer) = self.peers.get_mut(&key) else {
                return;
            };
            match peer.connection.receive(message) {
                Ok(event) => self.event(key, event, now),
                Err(violation) => {
                    debug!(%violation, "a peer broke the rules");
                    self.close(key, Why::Broke);
                    return;
                }
            }
        }
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.decoder = Some(decoder);
            self.to_ask.insert(key);
        }
    }

    fn event(&mut self, key: PeerKey, event: Event<'_>, now: Duration) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        match event {
            Event::Pieces
            | Event::Have(_)
            | Event::Choked { .. }
            | Event::Unchoked
            | Event::AllowedFast(_)
            | Event::Suggested(_)
            | Event::Interested
            | Event::NotInterested
                if self.fetch.is_some() =>
            {
                // Nothing can be done with that before the details are here.
                // Then the peer says it again, on a new connection.
            }
            Event::Pieces => {
                if let Some(pieces) = peer.connection.peer_pieces() {
                    self.picker.set_pieces(key, pieces.clone());
                }
                self.note_seed(key);
            }
            Event::Have(piece) => {
                self.picker.have(key, piece);
                self.note_seed(key);
            }
            Event::Choked { dropped } => {
                self.picker.choked(key, &dropped);
                // Others can be asked for those.
                self.ask_all |= !dropped.is_empty();
            }
            Event::Unchoked => self.picker.unchoked(key),
            Event::AllowedFast(piece) => self.picker.allowed_fast(key, piece),
            Event::Suggested(piece) => self.picker.suggested(key, piece),
            Event::Rejected(block) => {
                // The answer to our cancel says nothing about a request for
                // the same block that was made since.
                if !peer.is_taken_back(block) {
                    peer.asked.remove(&block);
                    self.picker.rejected(key, block, now);
                    self.ask_all = true;
                }
            }
            Event::Interested => self.choker.interested(key, true),
            Event::NotInterested => self.choker.interested(key, false),
            Event::Requested(block) => self.requested(key, block),
            Event::RequestedWhileChoked(block) => {
                self.say(key, &Message::Reject(block));
            }
            Event::Cancelled(block) => {
                let waiting = peer.uploads.iter().position(|upload| *upload == block);
                if let Some(at) = waiting {
                    peer.uploads.remove(at);
                    if peer.connection.is_fast() {
                        self.say(key, &Message::Reject(block));
                    }
                }
                // Otherwise it is on its way already, which is an answer as
                // well.
            }
            Event::Block { block, data } => {
                self.block(key, block, data, now);
            }
            Event::ExtendedHandshake(hello) => {
                if hello.client.is_some() {
                    peer.client = hello.client;
                }
                let speaks = peer.connection.peer_extensions().id(PexMessage::NAME);
                if let Some(exchange) = &mut self.exchange {
                    exchange.speaks(key, speaks.is_some());
                }
                let has_details = peer.connection.peer_extensions();
                let has_details = has_details.id(MetadataMessage::NAME).is_some();
                // Some say 0 when they do not have them either.
                if let Some(size) = hello.metadata_size.filter(|size| *size > 0)
                    && let Some(fetch) = &mut self.fetch
                    && has_details
                {
                    peer.has_details = true;
                    fetch.arrived(key, size);
                }
                if let Some(port) = hello.port
                    && peer.is_incoming
                    && !std::mem::replace(&mut peer.has_said_port, true)
                {
                    let address = SocketAddr::new(peer.address.ip(), port);
                    self.output.listening.push((key, address, peer.id));
                    if let Some(exchange) = &mut self.exchange {
                        exchange.listens(key, port);
                    }
                }
                if let Some(requests) = hello.request_queue {
                    self.picker.set_queue_limit(key, requests);
                }
            }
            Event::Extended { id, payload } => match id {
                OUR_METADATA => self.metadata(key, payload, now),
                OUR_PEX => {
                    if let Some(exchange) = &mut self.exchange {
                        exchange.received(key, payload, now);
                    }
                }
                // Extensions we did not offer.
                _ => {}
            },
            Event::Port(port) => {
                if self.rules.node_port.is_some()
                    && let IpAddr::V4(ip) = peer.address.ip()
                    && !std::mem::replace(&mut peer.has_said_node, true)
                {
                    self.output.nodes.push(SocketAddrV4::new(ip, port));
                }
            }
            _ => {}
        }
    }

    /// A message about the details of the torrent. What makes no sense is
    /// passed over.
    fn metadata(&mut self, key: PeerKey, payload: &[u8], now: Duration) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        match MetadataMessage::from_bytes(payload) {
            Ok(Some(MetadataMessage::Request { piece })) => {
                if peer.details.len() < MOST_DETAILS {
                    peer.details.push_back(piece);
                    self.give_details(key, now);
                } else {
                    self.say_details(key, MetadataMessage::Reject { piece }.to_bytes());
                }
            }
            Ok(Some(answer)) => {
                let Some(fetch) = &mut self.fetch else {
                    return;
                };
                let is_owed = peer.details_owed > 0;
                peer.details_owed = peer.details_owed.saturating_sub(1);
                match answer {
                    MetadataMessage::Data {
                        piece,
                        total_size,
                        data,
                    } => {
                        if is_owed {
                            peer.last_use = now;
                            peer.has_shared_details = true;
                        }
                        fetch.piece(key, piece, total_size, data, now);
                    }
                    MetadataMessage::Reject { piece } => fetch.rejected(key, piece, now),
                    MetadataMessage::Request { .. } => {}
                }
            }
            Ok(None) => {}
            Err(error) => debug!(%error, "a message about details without sense"),
        }
    }

    /// Answers the requests for details, as many as may wait at a time.
    fn give_details(&mut self, key: PeerKey, now: Duration) {
        while let Some(peer) = self.peers.get_mut(&key)
            && peer.control < DETAILS_AT_ONCE
            && let Some(piece) = peer.details.pop_front()
        {
            let answer = self.serve.answer(key, piece);
            if matches!(answer, MetadataMessage::Data { .. }) {
                peer.last_use = now;
                peer.has_shared_details = true;
            }
            let answer = answer.to_bytes();
            self.say_details(key, answer);
        }
    }

    fn say_details(&mut self, key: PeerKey, payload: Vec<u8>) -> bool {
        self.say_extended(key, MetadataMessage::NAME, &payload)
    }

    /// Sends the message of an extension. False if the peer does not speak
    /// it.
    fn say_extended(&mut self, key: PeerKey, name: &str, payload: &[u8]) -> bool {
        let peer = self.peers.get(&key);
        let id = peer.and_then(|peer| peer.connection.peer_extensions().id(name));
        id.is_some_and(|id| self.say(key, &Message::Extended { id, payload }))
    }

    /// The pieces of a peer have changed.
    fn note_seed(&mut self, key: PeerKey) {
        if let Some(exchange) = &mut self.exchange
            && self.peers.get(&key).is_some_and(Peer::is_seed)
        {
            exchange.is_seed(key);
        }
        self.close_if_useless(key);
    }

    /// Two that both have everything they want have nothing to say to each
    /// other.
    fn close_if_useless(&mut self, key: PeerKey) {
        if self.is_seeding && self.peers.get(&key).is_some_and(Peer::is_seed) {
            self.close(key, Why::Useless);
        }
    }

    /// True if this was the last block of a piece.
    fn block(&mut self, key: PeerKey, block: Block, data: &[u8], now: Duration) -> bool {
        let bytes = u64::from(block.length);
        self.counters.downloaded += bytes;
        self.down.add(bytes, now);
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.downloaded += bytes;
            peer.down.add(bytes, now);
            peer.last_block = now;
            peer.last_use = now;
            peer.timeouts = 0;
            peer.is_taken_back(block);
            if let Some(since) = peer.asked.remove(&block) {
                peer.latest_answered = peer.latest_answered.max(since);
            }
        }
        self.choker.received(key, block.length, now);
        match self.picker.received(key, block, now) {
            Received::Unwanted => {
                self.counters.wasted += bytes;
                false
            }
            Received::New { complete, cancel } => {
                for other in cancel {
                    self.cancel(other, block, now);
                }
                self.output.writes.push((block, data.to_vec(), complete));
                complete
            }
        }
    }

    fn requested(&mut self, key: PeerKey, block: Block) {
        // Without a slot everybody is choked. What still comes is for the
        // pieces that a peer was allowed at its start, when there were some.
        let size = self.info.piece_size(block.index as usize).unwrap_or(0);
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        if u64::from(block.begin) + u64::from(block.length) > size {
            self.close(key, Why::Broke);
        } else if self.picker.pieces().get(block.index) && self.rules.upload_slots > 0 {
            peer.uploads.push_back(block);
            self.serve(key);
        } else if peer.connection.is_fast() {
            self.say(key, &Message::Reject(block));
        }
    }

    // What the disk says.

    /// A piece is there and good.
    pub(super) fn verified(&mut self, piece: u32, now: Duration) {
        for (key, block) in self.picker.verified(piece) {
            self.cancel(key, block, now);
        }
        #[cfg(feature = "webseed")]
        self.output.checked.push((piece, true));
        for key in self.keys() {
            self.say(key, &Message::Have(piece));
        }
        self.ask_all = true;
        self.check_complete();
    }

    /// A piece is bad.
    pub(super) fn failed(&mut self, piece: u32) {
        self.counters.wasted += self.info.piece_size(piece as usize).unwrap_or(0);
        self.ask_all = true;
        #[cfg(feature = "webseed")]
        self.output.checked.push((piece, false));
        let failed = self.picker.failed(piece);
        debug!(piece, suspects = failed.suspects.len(), "a piece is bad");
        if let Some(bad) = failed.bad {
            self.accuse(bad);
        }
    }

    /// Sends a peer away that gave us something false, or says so if it has
    /// left already.
    fn accuse(&mut self, bad: PeerKey) {
        if self.peers.contains_key(&bad) {
            self.close(bad, Why::BadPiece);
        } else if let Some(gone) = self.departed.get(&bad) {
            self.output.gone.push(Gone {
                why: Why::BadPiece,
                was_good: false,
                is_seed: false,
                ..*gone
            });
        } else {
            #[cfg(feature = "webseed")]
            self.output.accused.push(bad);
        }
    }

    /// Blocks for a peer have been read.
    pub(super) fn filled(&mut self, key: PeerKey, blocks: Vec<(Block, Vec<u8>)>) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        for (block, data) in blocks {
            let message = Message::Piece {
                index: block.index,
                begin: block.begin,
                data: &data,
            };
            if peer.connection.send(&message).is_err() {
                // It was taken back or refused meanwhile.
                peer.in_flight -= block.length;
                continue;
            }
            let mut bytes = Vec::with_capacity(message.encoded_len());
            message.encode_into(&mut bytes);
            peer.queue.push_back(Packet {
                bytes,
                payload: block.length,
            });
        }
        self.to_flush.insert(key);
        self.serve(key);
    }

    /// So many bytes of a block have gone to a peer.
    pub(super) fn sent(&mut self, key: PeerKey, bytes: u32, now: Duration) {
        self.counters.uploaded += u64::from(bytes);
        self.up.add(u64::from(bytes), now);
        self.choker.sent(key, bytes, now);
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.uploaded += u64::from(bytes);
            peer.up.add(u64::from(bytes), now);
            peer.in_flight -= bytes;
            peer.last_use = now;
            self.to_flush.insert(key);
            self.serve(key);
        }
    }

    // What we want.

    /// `is_changing` if these are not the last word.
    pub(super) fn set_files(
        &mut self,
        files: &[Priority],
        is_changing: bool,
        now: Duration,
    ) -> Result<(), PickerError> {
        for (key, block) in self.picker.set_files(files)? {
            self.cancel(key, block, now);
        }
        self.is_changing = is_changing;
        self.ask_all = true;
        self.check_complete();
        Ok(())
    }

    pub(super) fn set_sequential(&mut self, is_sequential: bool) {
        self.picker.set_sequential(is_sequential);
    }

    /// How many peers are served from now on. If they are fewer, the next
    /// [`settle`](Self::settle) takes slots back.
    pub(super) fn set_upload_slots(&mut self, slots: usize) {
        self.rules.upload_slots = slots;
        self.choker.set_slots(slots);
    }

    /// Says whether so much waits for the disk that nothing new may come.
    pub(super) fn set_disk_busy(&mut self, is_busy: bool) {
        self.ask_all |= self.is_disk_busy && !is_busy;
        self.is_disk_busy = is_busy;
    }

    fn check_complete(&mut self) {
        let is_complete = self.is_complete();
        if is_complete == self.is_seeding {
            return;
        }
        self.is_seeding = is_complete;
        self.choker.set_seeding(is_complete);
        for key in self.keys() {
            self.close_if_useless(key);
        }
    }

    // Time passes.

    /// To be called once a second or so.
    pub(super) fn tick(&mut self, now: Duration) {
        let timing = self.rules.timing;
        for key in self.keys() {
            self.time_out(key, now);
            let Some(peer) = self.peers.get_mut(&key) else {
                continue;
            };
            if peer.link.held.load(Ordering::Relaxed) {
                peer.last_received = now;
            }
            if now.saturating_sub(peer.last_received) >= timing.idle {
                self.close(key, Why::Silent);
            } else if now.saturating_sub(peer.last_sent) >= timing.keep_alive {
                // Not again before this one has gone out.
                peer.last_sent = now;
                self.say(key, &Message::KeepAlive);
            }
        }
        while let Some((key, message)) = self.exchange.as_mut().and_then(|all| all.next(now)) {
            self.say_extended(key, PexMessage::NAME, &message.to_bytes());
        }
        self.to_flush.extend(self.peers.keys());
        self.ask_all = true;
    }

    /// Gives up the requests a peer did not answer in time.
    fn time_out(&mut self, key: PeerKey, now: Duration) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        if peer.connection.requested().len() > MOST_UNANSWERED {
            self.close(key, Why::Silent);
            return;
        }
        let limit = self.rules.timing.request;
        if peer.link.held.load(Ordering::Relaxed) {
            peer.last_block = now;
        }
        let open: BTreeSet<Block> = self.picker.requested(key).collect();
        peer.asked.retain(|block, _| open.contains(block));
        let mut is_silent = false;
        let late: Vec<Block> = peer
            .asked
            .iter()
            .filter(|(_, since)| {
                // Nothing has come since,
                let nothing = now.saturating_sub(**since.max(&&peer.last_block)) >= limit;
                is_silent |= nothing;
                // or what was asked for much later has come,
                nothing
                    || peer.latest_answered >= **since + limit
                    // or it has simply been too long.
                    || now.saturating_sub(**since) >= limit * LAST_LIMIT
            })
            .map(|(block, _)| *block)
            .collect();
        if late.is_empty() {
            return;
        }
        if is_silent {
            peer.timeouts += 1;
            // The next ones have their own time.
            if peer.timeouts >= MOST_TIMEOUTS {
                self.close(key, Why::Silent);
                return;
            }
        }
        for block in late {
            if self.picker.timed_out(key, block, now) {
                self.cancel(key, block, now);
            }
        }
        self.ask_all = true;
    }

    /// Does what the news since the last call have led to: asks peers for
    /// blocks, serves others, and sends all of it.
    pub(super) fn settle(&mut self, now: Duration) {
        if self.fetch.is_some() {
            self.seek(now);
            for key in std::mem::take(&mut self.to_flush) {
                self.flush(key, now);
            }
            return;
        }
        self.unchoke(now);
        let keys = if std::mem::take(&mut self.ask_all) {
            self.to_ask.clear();
            self.keys()
        } else {
            std::mem::take(&mut self.to_ask).into_iter().collect()
        };
        for key in keys {
            self.ask(key, now);
        }
        for key in std::mem::take(&mut self.to_flush) {
            self.flush(key, now);
        }
    }

    /// Asks for the details, and takes them when they are complete.
    fn seek(&mut self, now: Duration) {
        while let Some(action) = self.fetch.as_mut().and_then(|fetch| fetch.poll(now)) {
            match action {
                Action::Ask { peer: key, piece } => {
                    let request = MetadataMessage::Request { piece };
                    if self.say_details(key, request.to_bytes()) {
                        if let Some(peer) = self.peers.get_mut(&key) {
                            peer.details_owed += 1;
                        }
                    } else if let Some(fetch) = &mut self.fetch {
                        fetch.rejected(key, piece, now);
                    }
                }
                Action::Fault { peer, fault } => {
                    debug!(%fault, "a peer gave false details");
                    self.accuse(peer);
                }
                Action::Done(info) => self.output.details = Some(Ok(info)),
                Action::Unusable(error) => self.output.details = Some(Err(error)),
            }
        }
    }

    /// Says whether we want something of the peer, and keeps enough requests
    /// open.
    fn ask(&mut self, key: PeerKey, now: Duration) {
        let Some(peer) = self.peers.get(&key) else {
            return;
        };
        let is_interesting = self.picker.is_interesting(key);
        if is_interesting != peer.connection.is_interested() {
            let message = if is_interesting {
                Message::Interested
            } else {
                Message::NotInterested
            };
            self.say(key, &message);
        }
        if !self.is_disk_busy {
            let wanted = self.picker.wanted_requests(key, now);
            let room = wanted.saturating_sub(self.picker.requested(key).len());
            for block in self.picker.next(key, room, now) {
                if self.say(key, &Message::Request(block))
                    && let Some(peer) = self.peers.get_mut(&key)
                {
                    peer.asked.insert(block, now);
                } else {
                    self.picker.rejected(key, block, now);
                }
            }
        }
        self.note_asking(key, now);
        // Requests at slow peers, for what this one is asked for now.
        for (slow, block) in self.picker.to_cancel() {
            self.cancel(slow, block, now);
        }
    }

    /// Takes back a request that the picker has closed.
    fn cancel(&mut self, key: PeerKey, block: Block, now: Duration) {
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.asked.remove(&block);
            if peer.connection.is_fast() {
                peer.taken_back.push(block);
            }
            self.say(key, &Message::Cancel(block));
            self.note_asking(key, now);
            self.to_ask.insert(key);
        }
    }

    /// Tells the choker whether the peer owes us a block.
    fn note_asking(&mut self, key: PeerKey, now: Duration) {
        let is_asking = self.picker.requested(key).len() > 0;
        self.choker.asking(key, is_asking, now);
    }

    /// Chooses whom to serve when that is due. In between, whoever wants
    /// something gets a slot at once if there is a free one, but not a peer
    /// that keeps us waiting for blocks: for such a one there is only the
    /// trial that the choker may give it.
    fn unchoke(&mut self, now: Duration) {
        // A round with nobody in it would only make the first one wait for
        // the next.
        let anybody = self
            .peers
            .values()
            .any(|peer| peer.connection.is_peer_interested());
        if anybody && now >= self.choker.next_round() {
            self.choker.round(now);
            for key in self.keys() {
                let is_served = self.choker.is_unchoked(key);
                let was_served = self
                    .peers
                    .get(&key)
                    .is_some_and(|peer| !peer.connection.is_choking_peer());
                match (was_served, is_served) {
                    (false, true) => {
                        self.say(key, &Message::Unchoke);
                    }
                    (true, false) => self.choke(key),
                    _ => {}
                }
            }
        }
        if self.rules.upload_slots == 0 {
            return;
        }
        let served = self.peers.values().filter(|peer| {
            peer.connection.is_peer_interested() && !peer.connection.is_choking_peer()
        });
        // The choker has one more, on trial.
        let free = (self.rules.upload_slots + 1).saturating_sub(served.count());
        let waiting = self.peers.iter().filter(|(key, peer)| {
            peer.connection.is_peer_interested()
                && peer.connection.is_choking_peer()
                // When we want nothing any more, nobody owes us anything.
                && (self.is_seeding || !self.choker.is_snubbed(**key, now))
        });
        let lucky: Vec<PeerKey> = waiting.map(|(key, _)| *key).take(free).collect();
        for key in lucky {
            self.say(key, &Message::Unchoke);
        }
    }

    fn choke(&mut self, key: PeerKey) {
        self.say(key, &Message::Choke);
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        if !peer.connection.is_fast() {
            // The choke has answered them all.
            peer.uploads.clear();
            return;
        }
        let refused: Vec<Block> = peer.connection.to_reject().collect();
        peer.uploads.retain(|block| !refused.contains(block));
        for block in refused {
            self.say(key, &Message::Reject(block));
        }
    }

    /// Has the next blocks read that the peer wants, as many as may be on
    /// their way to it at a time.
    fn serve(&mut self, key: PeerKey) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        // While choked it gets a few pieces to start with, one block after
        // the other.
        let most = if peer.connection.is_choking_peer() {
            0
        } else {
            SERVED_AT_ONCE
        };
        let mut blocks = Vec::new();
        while let Some(block) = peer.uploads.front()
            && (peer.in_flight == 0 || peer.in_flight.saturating_add(block.length) <= most)
        {
            peer.in_flight += block.length;
            blocks.push(*block);
            peer.uploads.pop_front();
        }
        if !blocks.is_empty() {
            self.output.reads.push((key, blocks));
        }
    }

    /// Puts a message into the queue of a peer. False if it may not be sent.
    fn say(&mut self, key: PeerKey, message: &Message<'_>) -> bool {
        let Some(peer) = self.peers.get_mut(&key) else {
            return false;
        };
        if let Err(violation) = peer.connection.send(message) {
            debug!(?message, %violation, "a message was not sent");
            return false;
        }
        peer.control += message.encoded_len();
        if let Some(packet) = peer.queue.back_mut()
            && packet.payload == 0
        {
            message.encode_into(&mut packet.bytes);
        } else {
            let mut bytes = Vec::with_capacity(message.encoded_len());
            message.encode_into(&mut bytes);
            peer.queue.push_back(Packet { bytes, payload: 0 });
        }
        self.to_flush.insert(key);
        true
    }

    /// Hands over to the socket's task what it can take.
    fn flush(&mut self, key: PeerKey, now: Duration) {
        while self.hand_over(key, now) {
            self.give_details(key, now);
        }
        if self
            .peers
            .get(&key)
            .is_some_and(|peer| peer.control > MOST_CONTROL)
        {
            self.close(key, Why::Silent);
        }
    }

    /// True if it has taken everything and there is more to be got ready.
    fn hand_over(&mut self, key: PeerKey, now: Duration) -> bool {
        let Some(peer) = self.peers.get_mut(&key) else {
            return false;
        };
        while let Some(packet) = peer.queue.pop_front() {
            let control = match packet.payload {
                0 => packet.bytes.len(),
                _ => 0,
            };
            match peer.link.packets.try_send(packet) {
                Ok(()) => {
                    peer.control -= control;
                    peer.last_sent = now;
                }
                Err(mpsc::error::TrySendError::Full(packet)) => {
                    peer.queue.push_front(packet);
                    return false;
                }
                // The end is on its way to us.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    peer.control -= control;
                    return false;
                }
            }
        }
        !peer.details.is_empty()
    }
}

/// What web seeds need. They are no peers, but the picker knows them.
#[cfg(feature = "webseed")]
impl Swarm {
    pub(super) fn info(&self) -> &Info {
        &self.info
    }

    /// Bytes of the wanted pieces that are not here, give or take one piece.
    pub(super) fn missing_bytes(&self) -> u64 {
        let pieces = u64::from(self.picker.missing());
        pieces.saturating_mul(self.info.piece_length())
    }

    pub(super) fn web_join(&mut self, key: PeerKey) {
        self.picker.join_source(key);
    }

    pub(super) fn web_leave(&mut self, key: PeerKey) {
        self.picker.leave(key);
        self.ask_all = true;
    }

    /// It gives nothing for now. What it was asked for can come from others.
    pub(super) fn web_rest(&mut self, key: PeerKey) {
        let open: Vec<Block> = self.picker.requested(key).collect();
        self.picker.choked(key, &open);
        self.ask_all = true;
    }

    pub(super) fn web_wake(&mut self, key: PeerKey) {
        self.picker.unchoked(key);
    }

    /// What it was asked for can come from others, though it is there.
    pub(super) fn web_give_back(&mut self, key: PeerKey) {
        self.picker.give_back(key);
        self.ask_all = true;
    }

    /// The same because next to nothing comes from it.
    pub(super) fn web_too_slow(&mut self, key: PeerKey, now: Duration) {
        self.picker.too_slow(key, now);
        self.ask_all = true;
    }

    /// True if there is nothing to ask a peer for that could send what this
    /// web seed is asked for.
    pub(super) fn web_keeps_from_peer(&self, key: PeerKey) -> bool {
        self.picker.keeps_from_peer(key)
    }

    /// What to ask it for now, `most` bytes or one piece.
    pub(super) fn web_run(&mut self, key: PeerKey, most: u64, now: Duration) -> Vec<Block> {
        let run = self.picker.next_run(key, most, now);
        for (slow, block) in self.picker.to_cancel() {
            self.cancel(slow, block, now);
        }
        run
    }

    pub(super) fn web_is_asked(&self, key: PeerKey, block: Block) -> bool {
        self.picker.is_requested(key, block)
    }

    /// A block has come. True if it was the last one of its piece.
    pub(super) fn web_block(
        &mut self,
        key: PeerKey,
        block: Block,
        data: &[u8],
        now: Duration,
    ) -> bool {
        self.block(key, block, data, now)
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::Semaphore;
    use tokio::task::JoinSet;

    use super::*;
    use crate::bencode::Item;
    use crate::peer::{BLOCK_SIZE, Reserved};

    /// A swarm and the other ends of its connections. Pieces have two blocks
    /// of zeros.
    struct Table {
        swarm: Swarm,
        places: Arc<Semaphore>,
        tasks: JoinSet<()>,
        ends: BTreeMap<PeerKey, mpsc::Receiver<Packet>>,
    }

    const PIECES: u32 = 8;

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    impl Table {
        fn new(have: &Bitfield) -> Self {
            Self::with(have, None)
        }

        /// The torrent is private, if anything is to be said about that.
        fn with(have: &Bitfield, private: Option<bool>) -> Self {
            let length = BLOCK_SIZE as usize * 2;
            let hash = InfoHash::of(&vec![0; length]);
            let mut info = Item::dict([
                ("length", Item::from(length as i64 * i64::from(PIECES))),
                ("name", Item::from("a")),
                ("piece length", Item::from(length as i64)),
                (
                    "pieces",
                    Item::from(hash.as_bytes().repeat(PIECES as usize)),
                ),
            ]);
            if let (Item::Dict(info), Some(private)) = (&mut info, private) {
                info.insert(b"private".to_vec(), Item::from(i64::from(private)));
            }
            let info = Info::from_bytes(&info.encode()).unwrap();
            let rules = Rules {
                timing: Timing::default(),
                upload_slots: 2,
                port: 7,
                node_port: None,
            };
            let swarm = Swarm::new(info, have, &[Priority::Normal], rules, 1).unwrap();
            Self {
                swarm,
                places: Arc::new(Semaphore::new(100)),
                tasks: JoinSet::new(),
                ends: BTreeMap::new(),
            }
        }

        /// Somebody without the extension protocol joins.
        async fn join(&mut self, number: u8, reserved: Reserved, now: Duration) -> PeerKey {
            let key = PeerKey(u64::from(number));
            let (packets, end) = mpsc::channel(1_000);
            self.ends.insert(key, end);
            let newcomer = Newcomer {
                address: SocketAddr::from(([10, 0, 0, number], 1)),
                source: PeerSource::Tracker,
                is_incoming: false,
                handshake: Handshake {
                    reserved,
                    info_hash: self.swarm.info.info_hash(),
                    peer_id: PeerId::new([number; 20]),
                },
                link: Link {
                    packets,
                    tasks: [(); 2].map(|()| self.tasks.spawn(async {})),
                    held: Arc::default(),
                    _permit: self.places.clone().acquire_owned().await.unwrap(),
                },
            };
            self.swarm.join(key, newcomer, now);
            key
        }

        fn say(&mut self, key: PeerKey, messages: &[Message<'_>], now: Duration) {
            let mut bytes = Vec::new();
            for message in messages {
                message.encode_into(&mut bytes);
            }
            self.swarm.bytes(key, &bytes, now);
        }

        /// The messages of extensions that the peer gets, and the DHT ports.
        fn extended(&mut self, key: PeerKey, now: Duration) -> (Vec<(u8, Vec<u8>)>, Vec<u16>) {
            self.swarm.settle(now);
            let (mut messages, mut ports) = (Vec::new(), Vec::new());
            let mut decoder = Decoder::new(Some(PIECES));
            while let Ok(packet) = self.ends.get_mut(&key).unwrap().try_recv() {
                let mut input = &packet.bytes[..];
                while let Some(message) = decoder.decode(&mut input).unwrap() {
                    match message {
                        Message::Extended { id, payload } => messages.push((id, payload.to_vec())),
                        Message::Port(port) => ports.push(port),
                        _ => {}
                    }
                }
            }
            (messages, ports)
        }

        /// What the peer gets to hear, one word each, and the blocks we ask
        /// for or take back.
        fn heard(&mut self, key: PeerKey, now: Duration) -> (Vec<String>, Vec<Block>) {
            self.swarm.settle(now);
            let (mut words, mut blocks) = (Vec::new(), Vec::new());
            let mut decoder = Decoder::new(Some(PIECES));
            while let Ok(packet) = self.ends.get_mut(&key).unwrap().try_recv() {
                let mut input = &packet.bytes[..];
                while let Some(message) = decoder.decode(&mut input).unwrap() {
                    let word = format!("{message:?}");
                    let end = word.find(|c: char| !c.is_alphabetic());
                    words.push(word[..end.unwrap_or(word.len())].to_owned());
                    if let Message::Request(block) | Message::Cancel(block) = message {
                        blocks.push(block);
                    }
                }
            }
            (words, blocks)
        }
    }

    fn piece(block: Block) -> Message<'static> {
        Message::Piece {
            index: block.index,
            begin: block.begin,
            data: &[0; BLOCK_SIZE as usize],
        }
    }

    const FAST: Reserved = Reserved::NONE.with_fast();
    const EXTENDED: Reserved = Reserved::NONE.with_extension_protocol().with_dht();

    /// A handshake of somebody who speaks both extensions, under these
    /// numbers.
    fn hello(metadata: u8, pex: u8) -> Vec<u8> {
        let hello = ExtendedHandshake {
            extensions: Extensions::from_iter([
                (MetadataMessage::NAME, metadata),
                (PexMessage::NAME, pex),
            ]),
            ..ExtendedHandshake::default()
        };
        hello.to_bytes()
    }

    #[tokio::test]
    async fn the_details_are_given_to_those_who_ask() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let key = table.join(1, EXTENDED, seconds(0)).await;
        let raw = table.swarm.info.as_bytes().to_vec();
        let (messages, ports) = table.extended(key, seconds(0));
        let ours = ExtendedHandshake::from_bytes(&messages[0].1).unwrap();
        assert_eq!(ours.metadata_size, Some(raw.len() as u32));
        assert_eq!(ours.extensions.id(MetadataMessage::NAME), Some(1));
        assert_eq!(ours.extensions.id(PexMessage::NAME), Some(2));
        assert!(ports.is_empty(), "there is no node");

        let request = |piece| MetadataMessage::Request { piece }.to_bytes();
        let say = |table: &mut Table, id, payload: &[u8]| {
            table.say(key, &[Message::Extended { id, payload }], seconds(1));
        };
        say(&mut table, 0, &hello(9, 0));
        say(&mut table, 1, &request(0));
        say(&mut table, 1, &request(7));
        // Neither of these is worth a word.
        say(&mut table, 1, b"nonsense");
        say(&mut table, 77, b"nonsense");
        let (answers, _) = table.extended(key, seconds(1));
        let answers: Vec<_> = answers
            .iter()
            .map(|(id, payload)| (*id, MetadataMessage::from_bytes(payload).unwrap()))
            .collect();
        let data = MetadataMessage::Data {
            piece: 0,
            total_size: Some(raw.len() as u32),
            data: &raw,
        };
        let refusal = MetadataMessage::Reject { piece: 7 };
        assert_eq!(answers, [(9, Some(data)), (9, Some(refusal))]);

        // However many it asks for, there is an end to what it gets and to
        // what waits, and it is not sent away for it.
        for _ in 0..10_000 {
            say(&mut table, 1, &request(0));
            assert!(table.swarm.peers[&key].details.len() <= MOST_DETAILS);
        }
        assert!(table.swarm.output.gone.is_empty());
        table.swarm.close(key, Why::Ended);
        assert!(table.swarm.output.gone[0].was_good);
    }

    #[tokio::test]
    async fn peers_are_told_of_one_another_unless_the_torrent_is_private() {
        for private in [false, true] {
            let mut table = Table::with(&Bitfield::none(PIECES), Some(private));
            table.swarm.rules.node_port = (!private).then_some(4_000);
            let first = table.join(1, EXTENDED, seconds(0)).await;
            let second = table.join(2, EXTENDED, seconds(0)).await;
            let told = PexMessage {
                added: vec![crate::pex::PexPeer {
                    address: SocketAddr::from(([10, 0, 0, 77], 5)),
                    flags: crate::pex::PexFlags::NONE,
                }],
                dropped: Vec::new(),
            };
            for key in [first, second] {
                let hello = hello(3, 4);
                let messages = [
                    Message::Extended {
                        id: 0,
                        payload: &hello,
                    },
                    Message::Extended {
                        id: OUR_PEX,
                        payload: &told.to_bytes(),
                    },
                    Message::Port(9),
                    Message::Port(10),
                ];
                table.say(key, &messages, seconds(0));
            }
            table.swarm.tick(seconds(1));
            let (messages, ports) = table.extended(first, seconds(1));
            let ours = ExtendedHandshake::from_bytes(&messages[0].1).unwrap();
            let sent = messages.iter().filter(|(id, _)| *id == 4);
            let sent: Vec<_> = sent
                .map(|(_, payload)| PexMessage::from_bytes(payload).unwrap())
                .collect();
            if private {
                assert_eq!(ours.extensions.id(PexMessage::NAME), None);
                assert!(sent.is_empty() && ports.is_empty());
                assert!(table.swarm.exchange.is_none());
                assert!(table.swarm.output.nodes.is_empty());
                continue;
            }
            assert_eq!(ports, [4_000]);
            assert_eq!(sent.len(), 1);
            let second = SocketAddr::from(([10, 0, 0, 2], 1));
            assert!(sent[0].added.iter().any(|peer| peer.address == second));
            let exchange = table.swarm.exchange.as_mut().unwrap();
            let candidates = exchange.candidates(9);
            let named = SocketAddr::from(([10, 0, 0, 77], 5));
            assert_eq!(candidates, [(named, IpAddr::from([10, 0, 0, 1]))]);
            // One node each.
            let nodes = [1, 2].map(|n| SocketAddrV4::new([10, 0, 0, n].into(), 9));
            assert_eq!(table.swarm.output.nodes, nodes);
        }
    }

    #[tokio::test]
    async fn a_refusal_of_what_was_taken_back_is_no_refusal() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let key = table.join(1, FAST, seconds(0)).await;
        // One piece short of a seed: that one would be sent away as soon as
        // nothing is wanted.
        let has = [Message::Bitfield(&[0xfe]), Message::Unchoke];
        table.say(key, &has, seconds(0));
        let (words, first) = table.heard(key, seconds(0));
        assert_eq!(words[..3], ["HaveNone", "Interested", "Request"]);

        // Nothing is wanted, and then everything again.
        let files = |table: &mut Table, priority| {
            table
                .swarm
                .set_files(&[priority], false, seconds(0))
                .unwrap();
            table.heard(key, seconds(0)).1
        };
        let cancelled = files(&mut table, Priority::Skip);
        assert_eq!(cancelled.len(), first.len());
        let second = files(&mut table, Priority::Normal);
        assert_eq!(second.len(), first.len());
        // The answers to the first requests, and to the second ones.
        let refusals: Vec<Message<'_>> = first.iter().copied().map(Message::Reject).collect();
        table.say(key, &refusals, seconds(1));
        assert_eq!(table.swarm.picker.requested(key).len(), second.len());
        let pieces: Vec<Message<'_>> = second.iter().copied().map(piece).collect();
        table.say(key, &pieces, seconds(1));
        assert_eq!(table.swarm.output.writes.len(), second.len());
        assert_eq!(table.swarm.take_counters().wasted, 0);
        assert!(table.swarm.output.gone.is_empty());

        // A real one is taken for what it is: that piece is left alone.
        let (_, third) = table.heard(key, seconds(1));
        table.say(key, &[Message::Reject(third[0])], seconds(1));
        let (_, fourth) = table.heard(key, seconds(1));
        assert!(fourth.iter().all(|block| block.index != third[0].index));
    }

    #[tokio::test]
    async fn a_change_of_mind_does_not_make_it_complete() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let key = table.join(1, FAST, seconds(0)).await;
        table.say(key, &[Message::HaveAll, Message::Unchoke], seconds(0));
        let swarm = &mut table.swarm;
        swarm
            .set_files(&[Priority::Skip], true, seconds(0))
            .unwrap();
        assert!(!swarm.is_complete());
        // The seed is still there when it is wanted again.
        swarm
            .set_files(&[Priority::High], false, seconds(0))
            .unwrap();
        assert_eq!((swarm.is_complete(), swarm.count()), (false, 1));
        swarm
            .set_files(&[Priority::Skip], false, seconds(0))
            .unwrap();
        assert_eq!((swarm.is_complete(), swarm.count()), (true, 0));
    }

    #[tokio::test]
    async fn requests_nobody_answers_go_elsewhere_and_then_the_peer_goes() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let silent = table.join(1, FAST, seconds(0)).await;
        table.say(silent, &[Message::HaveAll, Message::Unchoke], seconds(0));
        let (_, asked) = table.heard(silent, seconds(0));
        assert!(!asked.is_empty());
        table.swarm.tick(seconds(59));
        assert!(table.heard(silent, seconds(59)).1.is_empty());
        // The time is up.
        table.swarm.tick(seconds(60));
        let (words, _) = table.heard(silent, seconds(60));
        let cancels = words.iter().filter(|word| *word == "Cancel").count();
        assert_eq!(cancels, asked.len());
        let now = seconds(61);
        let good = table.join(2, FAST, now).await;
        table.say(good, &[Message::HaveAll, Message::Unchoke], now);
        assert!(!table.heard(good, now).1.is_empty());
        for minute in 2..10 {
            // It is still there, but gives nothing.
            table.say(silent, &[Message::KeepAlive], seconds(minute * 60));
            table.swarm.tick(seconds(minute * 60 + 30));
            table.swarm.settle(seconds(minute * 60 + 30));
        }
        let gone = &table.swarm.output.gone;
        assert!(
            gone.iter()
                .any(|gone| gone.ip == IpAddr::from([10, 0, 0, 1]))
        );
        assert!(
            gone.iter()
                .all(|gone| gone.why == Why::Silent && !gone.was_good)
        );
    }

    #[tokio::test]
    async fn nothing_is_asked_while_the_disk_is_busy() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        table.swarm.set_disk_busy(true);
        let key = table.join(1, FAST, seconds(0)).await;
        table.say(key, &[Message::HaveAll, Message::Unchoke], seconds(0));
        assert_eq!(table.heard(key, seconds(0)).0, ["HaveNone", "Interested"]);
        table.swarm.set_disk_busy(false);
        assert!(!table.heard(key, seconds(0)).1.is_empty());
    }

    #[tokio::test]
    async fn a_peer_we_keep_waiting_ourselves_is_not_to_blame() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let key = table.join(1, FAST, seconds(0)).await;
        table.say(key, &[Message::HaveAll, Message::Unchoke], seconds(0));
        table.heard(key, seconds(0));
        let held = table.swarm.peers[&key].link.held.clone();
        held.store(true, Ordering::Relaxed);
        for minute in 1..5 {
            table.swarm.tick(seconds(minute * 60));
        }
        held.store(false, Ordering::Relaxed);
        table.swarm.tick(seconds(299));
        assert_eq!(table.swarm.count(), 1);
        assert!(
            !table
                .heard(key, seconds(299))
                .0
                .contains(&"Cancel".to_owned())
        );
        table.swarm.tick(seconds(300));
        assert!(
            table
                .heard(key, seconds(300))
                .0
                .contains(&"Cancel".to_owned())
        );
    }

    #[tokio::test]
    async fn slots_are_given_at_once_and_taken_back_with_an_answer() {
        let mut table = Table::new(&Bitfield::all(PIECES));
        let mut keys = Vec::new();
        for number in 1..=4 {
            let key = table.join(number, FAST, seconds(0)).await;
            table.say(key, &[Message::HaveNone, Message::Interested], seconds(0));
            keys.push(key);
        }
        let is_served = |table: &mut Table, key, now| {
            let words = table.heard(key, now).0;
            words.contains(&"Unchoke".to_owned())
        };
        let served = keys
            .iter()
            .map(|key| is_served(&mut table, *key, seconds(0)));
        let served: Vec<bool> = served.collect();
        // Two, and one on trial.
        assert_eq!(served.iter().filter(|served| **served).count(), 3);
        // One goes, and the last one gets its place.
        let first = served.iter().position(|served| *served).unwrap();
        let last = served.iter().position(|served| !*served).unwrap();
        table.say(keys[first], &[Message::NotInterested], seconds(1));
        assert!(is_served(&mut table, keys[last], seconds(1)));
        // A block past the end of a piece is the end.
        let bad = Block {
            index: 0,
            begin: BLOCK_SIZE,
            length: BLOCK_SIZE + 1,
        };
        table.say(keys[last], &[Message::Request(bad)], seconds(1));
        assert_eq!(table.swarm.output.gone.len(), 1);
        assert_eq!(table.swarm.output.gone[0].why, Why::Broke);
    }

    #[tokio::test]
    async fn another_number_of_slots_counts_at_once() {
        let mut table = Table::new(&Bitfield::all(PIECES));
        for number in 1..=9 {
            let key = table.join(number, FAST, seconds(0)).await;
            table.say(key, &[Message::HaveNone, Message::Interested], seconds(0));
        }
        let served = |table: &mut Table, now| {
            table.swarm.settle(now);
            let peers = table.swarm.infos(now);
            peers.iter().filter(|peer| peer.is_served).count()
        };
        // One more is on trial each time.
        assert_eq!(served(&mut table, seconds(0)), 3);
        table.swarm.set_upload_slots(5);
        assert_eq!(served(&mut table, seconds(1)), 6);
        table.swarm.set_upload_slots(1);
        assert_eq!(served(&mut table, seconds(2)), 2);
        // Nobody else gets one of them between two rounds.
        assert_eq!(served(&mut table, seconds(3)), 2);
        table.swarm.set_upload_slots(0);
        assert_eq!(served(&mut table, seconds(4)), 0);
        // Not even one of the pieces that everybody may have at the start. Of
        // so few that is any of them.
        const { assert!(PIECES <= ALLOWED_FAST_COUNT) };
        let key = PeerKey(1);
        let block = Block {
            index: 0,
            begin: 0,
            length: BLOCK_SIZE,
        };
        table.heard(key, seconds(4));
        table.say(key, &[Message::Request(block)], seconds(4));
        assert_eq!(table.heard(key, seconds(4)).0, ["Reject"]);
        assert!(table.swarm.output.reads.is_empty());
        table.swarm.set_upload_slots(20);
        assert_eq!(served(&mut table, seconds(5)), 9);
    }

    #[tokio::test]
    async fn a_peer_that_keeps_us_waiting_gets_nothing_but_a_trial() {
        let mut have = Bitfield::none(PIECES);
        have.set(0);
        let mut table = Table::new(&have);
        let mut keys = Vec::new();
        for number in 1..=3 {
            let key = table.join(number, FAST, seconds(0)).await;
            // All but the first piece, which is what they want of us.
            let hello = [
                Message::Bitfield(&[0x7f]),
                Message::Unchoke,
                Message::Interested,
            ];
            table.say(key, &hello, seconds(0));
            keys.push(key);
        }
        let served = |table: &Table| -> Vec<PeerKey> {
            let peers = table.swarm.peers.iter();
            let served = peers.filter(|(_, peer)| !peer.connection.is_choking_peer());
            served.map(|(key, _)| *key).collect()
        };
        table.swarm.settle(seconds(0));
        assert_eq!(served(&table), keys);

        let mut unchokes = 0;
        for second in 1..=100 {
            let now = seconds(second);
            table.swarm.tick(now);
            for key in &keys {
                let (words, _) = table.heard(*key, now);
                unchokes += words.iter().filter(|word| *word == "Unchoke").count();
            }
            // The first round after a minute without a block, and all later
            // ones.
            if second >= 70 {
                let trial = table.swarm.choker.optimistic();
                assert_eq!(served(&table), Vec::from_iter(trial), "second {second}");
            }
        }
        // Three at the start, and then a trial takes half a minute.
        assert!((4..=5).contains(&unchokes), "{unchokes}");

        // A block, and all is well between us.
        let choked = |table: &Table| {
            let served = served(table);
            keys.iter().copied().find(|key| !served.contains(key))
        };
        let better = choked(&table).unwrap();
        let block = table.swarm.picker.requested(better).next().unwrap();
        table.say(better, &[piece(block)], seconds(101));
        table.swarm.settle(seconds(101));
        assert!(served(&table).contains(&better));
        // Nor does it matter who gave what once we have all we want.
        assert!(choked(&table).is_some());
        table
            .swarm
            .set_files(&[Priority::Skip], false, seconds(102))
            .unwrap();
        table.swarm.settle(seconds(102));
        assert_eq!(served(&table), keys);
    }

    #[tokio::test]
    async fn some_addresses_are_of_no_use_now() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        table.join(1, FAST, seconds(0)).await;
        let known = |number| Some(PeerId::new([number; 20]));
        let there = SocketAddr::from(([10, 0, 0, 1], 9));
        let elsewhere = SocketAddr::from(([10, 0, 0, 9], 9));
        let swarm = &mut table.swarm;
        assert!(swarm.may_dial(elsewhere, None, false, 0, 1));
        assert!(swarm.may_dial(elsewhere, known(2), true, 0, 1));
        // Another address of a peer that is connected,
        assert!(!swarm.may_dial(elsewhere, known(1), false, 0, 1));
        // one too many from there,
        assert!(!swarm.may_dial(there, None, false, 0, 1));
        assert!(swarm.may_dial(there, None, false, 0, 2));
        assert!(!swarm.may_dial(there, None, false, 1, 2));
        // and a seed when nothing is wanted.
        swarm
            .set_files(&[Priority::Skip], false, seconds(0))
            .unwrap();
        assert!(!swarm.may_dial(elsewhere, known(2), true, 0, 1));
        assert!(swarm.may_dial(elsewhere, known(2), false, 0, 1));
    }

    #[tokio::test]
    async fn a_peer_says_once_where_it_listens() {
        let mut table = Table::new(&Bitfield::none(PIECES));
        let extended = FAST.with_extension_protocol();
        let hellos = |ports: std::ops::Range<u16>| -> Vec<Vec<u8>> {
            let hello = |port| ExtendedHandshake {
                port: Some(port),
                ..ExtendedHandshake::default()
            };
            ports.map(|port| hello(port).to_bytes()).collect()
        };
        let say = |table: &mut Table, key, payloads: &[Vec<u8>]| {
            let message = |payload| Message::Extended { id: 0, payload };
            let messages: Vec<_> = payloads.iter().map(|bytes| message(bytes)).collect();
            table.say(key, &messages, seconds(0));
        };
        for number in 1..=2 {
            let key = table.join(number, extended, seconds(0)).await;
            let peer = table.swarm.peers.get_mut(&key).unwrap();
            (peer.is_incoming, peer.dial) = (true, None);
            // In one packet, and in the next.
            say(&mut table, key, &hellos(100..600));
            say(&mut table, key, &hellos(600..700));
        }
        let (first, second) = (PeerKey(1), PeerKey(2));
        let listening = |table: &Table| -> Vec<(PeerKey, u16)> {
            let said = table.swarm.output.listening.iter();
            said.map(|(key, address, _)| (*key, address.port()))
                .collect()
        };
        assert_eq!(listening(&table), [(first, 100), (second, 100)]);
        // Whoever has gone does not listen.
        table.swarm.close(first, Why::Ended);
        assert_eq!(listening(&table), [(second, 100)]);
        // And there is one address for each.
        let at = |port| SocketAddr::from(([10, 0, 0, 2], port));
        assert!(!table.swarm.set_dial(first, at(100)));
        assert!(table.swarm.set_dial(second, at(100)));
        assert!(!table.swarm.set_dial(second, at(101)));
        table.swarm.close(second, Why::Ended);
        assert_eq!(table.swarm.output.gone[1].dial, Some(at(100)));
    }

    #[tokio::test]
    async fn of_two_connections_both_sides_close_the_same() {
        let (small, great) = (PeerId::new([1; 20]), PeerId::new([2; 20]));
        let address = SocketAddr::from(([10, 0, 0, 2], 5));
        // We are the small one and have dialled the great one: its own
        // connection is the one that stays.
        let mut table = Table::new(&Bitfield::none(PIECES));
        table.join(2, FAST, seconds(0)).await;
        let swarm = &mut table.swarm;
        assert!(swarm.is_connected_to(great));
        // Not from elsewhere, and not later,
        let elsewhere = SocketAddr::from(([10, 0, 0, 3], 5));
        assert!(!swarm.settle_double(small, great, elsewhere, true, seconds(1)));
        assert!(!swarm.settle_double(small, great, address, true, seconds(60)));
        // nor a second one of the same kind.
        assert!(!swarm.settle_double(small, great, address, false, seconds(1)));
        assert!(swarm.settle_double(small, great, address, true, seconds(1)));
        assert_eq!((swarm.count(), swarm.output.gone[0].why), (0, Why::Double));

        // The other side: we are the great one, and the small one's comes.
        let mut table = Table::new(&Bitfield::none(PIECES));
        table.join(1, FAST, seconds(0)).await;
        let address = SocketAddr::from(([10, 0, 0, 1], 5));
        let swarm = &mut table.swarm;
        assert!(!swarm.settle_double(great, small, address, true, seconds(1)));
        assert_eq!(swarm.count(), 1);
    }
}
