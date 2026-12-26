//! The peers of one torrent and what is said to them.
//!
//! This joins [`Picker`], [`Choker`] and [`Connection`]. It opens no socket
//! and no file: bytes come in through [`Swarm::bytes`], and what is to be
//! written, read and noted elsewhere is gathered in [`Output`] for the owner
//! of the torrent, which calls [`Swarm::settle`] after each batch of news.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, mpsc};
use tokio::task::AbortHandle;
use tracing::debug;

use super::addresses::PeerSource;
use super::config::Timing;
use super::handle::PeerInfo;
use super::listener::OFFERED;
use super::wire::Packet;
use crate::peer::{
    ALLOWED_FAST_COUNT, Bitfield, Block, Connection, Decoder, Event, ExtendedHandshake, Handshake,
    Message, allowed_fast_set,
};
use crate::picker::rate::Rate;
use crate::picker::{Choker, PeerKey, Picker, PickerError, Priority, Received};
use crate::{Info, PeerId};

/// The longest extension message we take. Those we know of have 16 KiB and a
/// little more.
const EXTENDED_LIMIT: u32 = 64 * 1024;

/// How many bytes of blocks may be between the disk and the socket of a peer
/// that is served.
const SERVED_AT_ONCE: u32 = 256 * 1024;

/// How many bytes that are not of blocks may wait for a peer. One that does
/// not even take those is of no use.
const MOST_CONTROL: usize = 256 * 1024;

/// How many requests of a peer we say that we keep.
const REQUEST_QUEUE: u32 = 250;

/// A peer that sent nothing in so many time limits in a row has to go.
const MOST_TIMEOUTS: u32 = 3;

/// A block is asked for elsewhere after so many time limits, however much
/// else its peer sends.
const LAST_LIMIT: u32 = 10;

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
}

impl Why {
    /// True if the peer is to blame, and never to be seen again.
    pub(super) fn is_offence(self) -> bool {
        matches!(self, Self::Broke | Self::BadPiece)
    }
}

/// A connection that has ended.
#[derive(Debug)]
pub(super) struct Gone {
    pub(super) ip: IpAddr,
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
    /// Peers that connected to us and say at which address they listen.
    pub(super) listening: Vec<(PeerKey, SocketAddr, PeerId)>,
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
}

struct Peer {
    address: SocketAddr,
    /// Where it can be dialled.
    dial: Option<SocketAddr>,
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

/// See the [module](self).
pub(super) struct Swarm {
    info: Info,
    rules: Rules,
    picker: Picker,
    choker: Choker,
    is_seeding: bool,
    peers: BTreeMap<PeerKey, Peer>,
    /// Peers that have left: from where, and where they can be dialled.
    departed: BTreeMap<PeerKey, (IpAddr, Option<SocketAddr>)>,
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
            info,
            rules,
            picker,
            choker,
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

    // What the owner wants to know.

    /// True if every wanted piece is there.
    pub(super) fn is_complete(&self) -> bool {
        self.picker.is_complete()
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
        self.peers.values().map(Peer::memory).sum()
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
        let peer = Peer {
            address,
            dial: (!is_incoming).then_some(address),
            source,
            is_incoming,
            id: handshake.peer_id,
            client: None,
            link,
            connection: Connection::new(OFFERED, handshake.reserved, Some(pieces)),
            decoder: Some(Decoder::new(Some(pieces)).with_extended_limit(EXTENDED_LIMIT)),
            queue: VecDeque::new(),
            control: 0,
            asked: HashMap::new(),
            taken_back: Vec::new(),
            latest_answered: Duration::ZERO,
            timeouts: 0,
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
        self.peers.insert(key, peer);
        self.picker.join(key, Bitfield::none(pieces));
        self.choker.join(key, now);

        let ours = self.picker.pieces().clone();
        if is_fast && ours.is_all() {
            self.say(key, &Message::HaveAll);
        } else if is_fast && ours.is_none() {
            self.say(key, &Message::HaveNone);
        } else if !ours.is_none() {
            self.say(key, &Message::Bitfield(ours.as_bytes()));
        }
        if is_extended {
            let hello = ExtendedHandshake {
                port: Some(self.rules.port),
                client: Some(concat!("All Media Downloader ", env!("CARGO_PKG_VERSION")).into()),
                your_ip: Some(address.ip()),
                request_queue: Some(REQUEST_QUEUE),
                ..ExtendedHandshake::default()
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
        if is_fast
            && self.rules.upload_slots > 0
            && let IpAddr::V4(ip) = address.ip()
        {
            let set = allowed_fast_set(ip, self.info.info_hash(), pieces, ALLOWED_FAST_COUNT);
            for piece in set.into_iter().filter(|piece| ours.get(*piece)) {
                self.say(key, &Message::AllowedFast(piece));
            }
        }
    }

    /// Says where a peer that connected to us can be dialled.
    pub(super) fn set_dial(&mut self, key: PeerKey, address: SocketAddr) {
        if let Some(peer) = self.peers.get_mut(&key) {
            peer.dial = Some(address);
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
        self.to_ask.remove(&key);
        self.to_flush.remove(&key);
        self.ask_all = true;
        self.departed.insert(key, (peer.address.ip(), peer.dial));
        if self.departed.len() > MOST_DEPARTED {
            self.departed.pop_first();
        }
        self.output.gone.push(Gone {
            ip: peer.address.ip(),
            dial: peer.dial,
            why,
            was_good: peer.downloaded + peer.uploaded > 0,
            is_seed: peer.is_seed(),
        });
    }

    pub(super) fn close_all(&mut self, why: Why) {
        for key in self.keys() {
            self.close(key, why);
        }
    }

    /// Decides between a connection that has just come about and one we have
    /// to the same peer. True if there is a place for the new one, because
    /// there was none or the old one is closed.
    ///
    /// When two peers dial each other at the same moment, both have to close
    /// the same one of the two connections. The one stays that was opened by
    /// the side with the greater id. Later, or from elsewhere, somebody may
    /// only pretend to be that peer, and the old connection stays.
    pub(super) fn settle_double(
        &mut self,
        us: PeerId,
        them: PeerId,
        address: SocketAddr,
        is_incoming: bool,
        now: Duration,
    ) -> bool {
        let old = self.peers.iter().find(|(_, peer)| peer.id == them);
        let Some((key, old)) = old else {
            return true;
        };
        let opened_by_greater = is_incoming == (them.as_bytes() > us.as_bytes());
        let is_same_moment = old.is_incoming != is_incoming
            && old.address.ip() == address.ip()
            && now.saturating_sub(old.joined) < self.rules.timing.connect;
        if !is_same_moment || !opened_by_greater {
            return false;
        }
        let key = *key;
        self.close(key, Why::Double);
        true
    }

    /// Closes the connection that was of no use for longest, if there is one
    /// that had its chance: any, or one that was opened from `ip`. True if
    /// that made room.
    pub(super) fn evict(&mut self, ip: Option<IpAddr>, now: Duration) -> bool {
        let useless = self.peers.iter().filter(|(_, peer)| {
            ip.is_none_or(|ip| peer.is_incoming && peer.address.ip() == ip)
                && now.saturating_sub(peer.last_use) >= self.rules.timing.useless
        });
        let first = useless.min_by_key(|(_, peer)| peer.last_use);
        let Some(key) = first.map(|(key, _)| *key) else {
            return false;
        };
        self.close(key, Why::Useless);
        true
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
            Event::Pieces => {
                if let Some(pieces) = peer.connection.peer_pieces() {
                    self.picker.set_pieces(key, pieces.clone());
                }
                self.close_if_useless(key);
            }
            Event::Have(piece) => {
                self.picker.have(key, piece);
                self.close_if_useless(key);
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
            Event::Block { block, data } => self.block(key, block, data, now),
            Event::ExtendedHandshake(hello) => {
                if hello.client.is_some() {
                    peer.client = hello.client;
                }
                if let Some(port) = hello.port
                    && peer.is_incoming
                    && peer.dial.is_none()
                {
                    let address = SocketAddr::new(peer.address.ip(), port);
                    self.output.listening.push((key, address, peer.id));
                }
                if let Some(requests) = hello.request_queue {
                    self.picker.set_queue_limit(key, requests);
                }
            }
            // The port of a DHT node, and extensions we did not offer.
            _ => {}
        }
    }

    /// Two that both have everything they want have nothing to say to each
    /// other.
    fn close_if_useless(&mut self, key: PeerKey) {
        if self.is_seeding && self.peers.get(&key).is_some_and(Peer::is_seed) {
            self.close(key, Why::Useless);
        }
    }

    fn block(&mut self, key: PeerKey, block: Block, data: &[u8], now: Duration) {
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
            Received::Unwanted => self.counters.wasted += bytes,
            Received::New { complete, cancel } => {
                for other in cancel {
                    self.cancel(other, block, now);
                }
                self.output.writes.push((block, data.to_vec(), complete));
            }
        }
    }

    fn requested(&mut self, key: PeerKey, block: Block) {
        let size = self.info.piece_size(block.index as usize).unwrap_or(0);
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
        if u64::from(block.begin) + u64::from(block.length) > size {
            self.close(key, Why::Broke);
        } else if self.picker.pieces().get(block.index) {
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
        let failed = self.picker.failed(piece);
        debug!(piece, suspects = failed.suspects.len(), "a piece is bad");
        let Some(bad) = failed.bad else {
            return;
        };
        if self.peers.contains_key(&bad) {
            self.close(bad, Why::BadPiece);
        } else if let Some((ip, dial)) = self.departed.get(&bad) {
            self.output.gone.push(Gone {
                ip: *ip,
                dial: *dial,
                why: Why::BadPiece,
                was_good: false,
                is_seed: false,
            });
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

    pub(super) fn set_files(
        &mut self,
        files: &[Priority],
        now: Duration,
    ) -> Result<(), PickerError> {
        for (key, block) in self.picker.set_files(files)? {
            self.cancel(key, block, now);
        }
        self.ask_all = true;
        self.check_complete();
        Ok(())
    }

    pub(super) fn set_sequential(&mut self, is_sequential: bool) {
        self.picker.set_sequential(is_sequential);
    }

    /// Says whether so much waits for the disk that nothing new may come.
    pub(super) fn set_disk_busy(&mut self, is_busy: bool) {
        self.ask_all |= self.is_disk_busy && !is_busy;
        self.is_disk_busy = is_busy;
    }

    fn check_complete(&mut self) {
        let is_complete = self.picker.is_complete();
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
        self.to_flush.extend(self.peers.keys());
        self.ask_all = true;
    }

    /// Gives up the requests a peer did not answer in time.
    fn time_out(&mut self, key: PeerKey, now: Duration) {
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
        };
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
    /// something gets a slot at once if there is a free one.
    fn unchoke(&mut self, now: Duration) {
        let is_waiting =
            |peer: &Peer| peer.connection.is_peer_interested() && peer.connection.is_choking_peer();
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
        let waiting = self.peers.iter().filter(|(_, peer)| is_waiting(peer));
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
        let Some(peer) = self.peers.get_mut(&key) else {
            return;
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
                    break;
                }
                // The end is on its way to us.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    peer.control -= control;
                }
            }
        }
        if peer.control > MOST_CONTROL {
            self.close(key, Why::Silent);
        }
    }
}
