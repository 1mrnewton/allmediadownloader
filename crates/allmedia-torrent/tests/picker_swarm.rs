//! A whole swarm without sockets and without a clock: every peer has a
//! [`Picker`], a [`Choker`] and a real [`Connection`] to every other one, and
//! the bytes between them arrive when the simulation says so.
//!
//! One peer has the torrent at the start. The others are fast and slow, some
//! come late, some leave, some spoil every block they send, and one takes
//! requests and never answers.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{
    BLOCK_SIZE, Bitfield, Block, Connection, Decoder, Event, Message, Reserved,
};
use allmedia_torrent::picker::{Choker, PeerKey, Picker, Received};
use allmedia_torrent::{Info, InfoHash};
use common::Random;

const PIECES: u32 = 90;
const PIECE: usize = 3 * BLOCK_SIZE as usize;
const PEERS: usize = 28;

const TICK: Duration = Duration::from_millis(50);
const REQUEST_LIMIT: Duration = Duration::from_secs(60);

/// Peer 0 has everything from the start.
const SEED: usize = 0;
const BAD: [usize; 3] = [5, 13, 21];
const SILENT: usize = 9;
/// Who leaves, and after how many seconds.
const LEAVING: [(usize, u64); 4] = [(3, 15), (8, 25), (17, 30), (24, 10)];

/// What a peer can do, apart from what it knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Good,
    Bad,
    Silent,
}

struct Peer {
    kind: Kind,
    /// Bytes per second it can send.
    speed: usize,
    comes_at: Duration,
    leaves_at: Option<Duration>,
    reserved: Reserved,
    picker: Picker,
    choker: Choker,
    links: BTreeMap<PeerKey, Link>,
    data: Vec<u8>,
    /// Blocks to send, and how many bytes may be sent already.
    uploads: VecDeque<(PeerKey, Block)>,
    budget: usize,
    /// Whom it has named as bad, after how many failed pieces.
    named: BTreeMap<PeerKey, usize>,
    failures: usize,
    finished_at: Option<Duration>,
}

/// One end of a connection.
struct Link {
    connection: Connection,
    decoder: Decoder,
    /// When each request was sent.
    asked: BTreeMap<Block, Duration>,
}

struct Swarm {
    info: Info,
    content: Vec<u8>,
    now: Duration,
    peers: Vec<Peer>,
    /// Bytes on their way, by the time they arrive. The second number keeps
    /// the order in which they were sent.
    wire: BTreeMap<(Duration, u64), (usize, usize, Vec<u8>)>,
    sent: u64,
    /// Every request ever made: when, by whom, to whom.
    requests: Vec<(Duration, usize, usize, Block)>,
    /// Requests that were closed because the peer was slow.
    taken_from_slow: usize,
}

fn key(peer: usize) -> PeerKey {
    PeerKey(peer as u64)
}

fn number(key: PeerKey) -> usize {
    key.0 as usize
}

impl Swarm {
    fn new(seed: u64) -> Self {
        let mut random = Random::new(seed);
        let length = PIECES as usize * PIECE - 5000;
        let content: Vec<u8> = (0..length.div_ceil(8))
            .flat_map(|_| random.next().to_le_bytes())
            .take(length)
            .collect();
        let hashes: Vec<u8> = content
            .chunks(PIECE)
            .flat_map(|piece| *InfoHash::of(piece).as_bytes())
            .collect();
        let info = Item::dict([
            ("length", Item::from(length as i64)),
            ("name", Item::from("swarm")),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let info = Info::from_bytes(&info.encode()).expect("a torrent");

        let peers = (0..PEERS)
            .map(|peer| {
                let have = if peer == SEED {
                    Bitfield::all(PIECES)
                } else {
                    Bitfield::none(PIECES)
                };
                let kind = match peer {
                    SILENT => Kind::Silent,
                    _ if BAD.contains(&peer) => Kind::Bad,
                    _ => Kind::Good,
                };
                let leaves = LEAVING.iter().find(|(who, _)| *who == peer);
                Peer {
                    kind,
                    // From 40 KB to 1 MB per second.
                    speed: if peer == SEED {
                        1_000_000
                    } else {
                        40_000 << random.below(5)
                    },
                    // Every fifth one comes a little later.
                    comes_at: Duration::from_secs(if peer % 5 == 4 { peer as u64 } else { 0 }),
                    leaves_at: leaves.map(|(_, at)| Duration::from_secs(*at)),
                    // Every fourth one does not know the fast extension.
                    reserved: if peer % 4 == 3 {
                        Reserved::NONE
                    } else {
                        Reserved::NONE.with_fast()
                    },
                    picker: Picker::new(&info, &have, random.next()).expect("a picker"),
                    choker: Choker::new(random.next()),
                    links: BTreeMap::new(),
                    data: if peer == SEED {
                        content.clone()
                    } else {
                        vec![0; length]
                    },
                    uploads: VecDeque::new(),
                    budget: 0,
                    named: BTreeMap::new(),
                    failures: 0,
                    finished_at: None,
                }
            })
            .collect();
        Self {
            info,
            content,
            now: Duration::ZERO,
            peers,
            wire: BTreeMap::new(),
            sent: 0,
            requests: Vec::new(),
            taken_from_slow: 0,
        }
    }

    fn connect(&mut self, one: usize, other: usize) {
        for (from, to) in [(one, other), (other, one)] {
            let theirs = self.peers[to].reserved;
            let now = self.now;
            let peer = &mut self.peers[from];
            let link = Link {
                connection: Connection::new(peer.reserved, theirs, Some(PIECES)),
                decoder: Decoder::new(Some(PIECES)),
                asked: BTreeMap::new(),
            };
            peer.links.insert(key(to), link);
            peer.picker.join(key(to), Bitfield::none(PIECES));
            peer.choker.join(key(to), now);
        }
        for (from, to) in [(one, other), (other, one)] {
            let peer = &self.peers[from];
            let pieces = peer.picker.pieces().clone();
            let fast = peer.links[&key(to)].connection.is_fast();
            if fast && pieces.is_all() {
                self.send(from, to, &Message::HaveAll);
            } else if fast && pieces.is_none() {
                self.send(from, to, &Message::HaveNone);
            } else if !pieces.is_none() {
                self.send(from, to, &Message::Bitfield(pieces.as_bytes()));
            }
            if fast {
                // A start for who has nothing yet.
                for number in 0..3 {
                    let piece = (to as u32 * 7 + number * 31) % PIECES;
                    self.send(from, to, &Message::AllowedFast(piece));
                }
            }
        }
    }

    fn disconnect(&mut self, one: usize, other: usize) {
        for (from, to) in [(one, other), (other, one)] {
            let peer = &mut self.peers[from];
            peer.links.remove(&key(to));
            peer.picker.leave(key(to));
            peer.choker.leave(key(to));
            peer.uploads.retain(|(whom, _)| *whom != key(to));
        }
        // What was on its way is lost.
        self.wire
            .retain(|_, (from, to, _)| ![(one, other), (other, one)].contains(&(*from, *to)));
    }

    fn send(&mut self, from: usize, to: usize, message: &Message<'_>) {
        let Some(link) = self.peers[from].links.get_mut(&key(to)) else {
            return;
        };
        // The picker and the connection have to agree on what is allowed.
        link.connection
            .send(message)
            .unwrap_or_else(|error| panic!("{from} to {to}: {message:?}: {error}"));
        let mut bytes = Vec::new();
        message.encode_into(&mut bytes);
        // Between 50 and 200 ms, the same in both directions.
        let delay = TICK * (1 + ((from * to + from + to) % 4) as u32);
        self.wire
            .insert((self.now + delay, self.sent), (from, to, bytes));
        self.sent += 1;
    }

    fn deliver(&mut self) {
        while let Some(entry) = self.wire.first_entry()
            && entry.key().0 <= self.now
        {
            let (from, to, bytes) = entry.remove();
            let Some(link) = self.peers[to].links.get_mut(&key(from)) else {
                continue;
            };
            // Taken out, so that the message can borrow from it.
            let mut decoder = std::mem::replace(&mut link.decoder, Decoder::new(Some(PIECES)));
            let mut input = &bytes[..];
            while let Some(message) = decoder.decode(&mut input).expect("a message") {
                let Some(link) = self.peers[to].links.get_mut(&key(from)) else {
                    break;
                };
                let event = link
                    .connection
                    .receive(message)
                    .unwrap_or_else(|error| panic!("{to} from {from}: {error}"));
                self.event(to, from, event);
            }
            if let Some(link) = self.peers[to].links.get_mut(&key(from)) {
                link.decoder = decoder;
            }
        }
    }

    /// Something from peer `from` has reached peer `at`.
    fn event(&mut self, at: usize, from: usize, event: Event<'_>) {
        let (peer, other, now) = (&mut self.peers[at], key(from), self.now);
        match event {
            Event::Pieces => {
                let pieces = peer.links[&other].connection.peer_pieces();
                let pieces = pieces.expect("the pieces are known").clone();
                peer.picker.set_pieces(other, pieces);
            }
            Event::Have(piece) => peer.picker.have(other, piece),
            Event::Choked { dropped } => peer.picker.choked(other, &dropped),
            Event::Unchoked => peer.picker.unchoked(other),
            Event::AllowedFast(piece) => peer.picker.allowed_fast(other, piece),
            Event::Interested => peer.choker.interested(other, true),
            Event::NotInterested => peer.choker.interested(other, false),
            Event::Rejected(block) => peer.picker.rejected(other, block, now),
            Event::Requested(block) if peer.picker.pieces().get(block.index) => {
                if peer.kind != Kind::Silent {
                    peer.uploads.push_back((other, block));
                }
            }
            Event::Requested(block) | Event::RequestedWhileChoked(block) => {
                if peer.links[&other].connection.is_fast() {
                    self.send(at, from, &Message::Reject(block));
                }
            }
            Event::Cancelled(block) => {
                peer.uploads.retain(|upload| *upload != (other, block));
                if peer.links[&other].connection.is_fast() {
                    self.send(at, from, &Message::Reject(block));
                }
            }
            Event::Block { block, data } => self.block(at, from, block, data),
            _ => {}
        }
        self.ask(at, from);
    }

    fn block(&mut self, at: usize, from: usize, block: Block, data: &[u8]) {
        let (peer, now) = (&mut self.peers[at], self.now);
        peer.choker.received(key(from), block.length, now);
        let received = peer.picker.received(key(from), block, now);
        let Received::New { complete, cancel } = received else {
            return;
        };
        let start = block.index as usize * PIECE;
        let place = start + block.begin as usize;
        peer.data[place..place + data.len()].copy_from_slice(data);
        for other in cancel {
            self.send(at, number(other), &Message::Cancel(block));
        }
        if !complete {
            return;
        }

        let peer = &mut self.peers[at];
        let end = (start + PIECE).min(peer.data.len());
        let hash = InfoHash::of(&peer.data[start..end]);
        if hash.as_bytes() == &self.info.pieces()[block.index as usize] {
            assert_eq!(peer.picker.verified(block.index), []);
            if peer.picker.is_complete() {
                peer.finished_at = Some(now);
                peer.choker.set_seeding(true);
            }
            let others: Vec<PeerKey> = peer.links.keys().copied().collect();
            for other in others {
                self.send(at, number(other), &Message::Have(block.index));
                self.ask(at, number(other));
            }
            return;
        }
        peer.failures += 1;
        if let Some(bad) = peer.picker.failed(block.index).bad {
            peer.named.entry(bad).or_insert(peer.failures);
            self.disconnect(at, number(bad));
        }
    }

    /// Says whether `at` wants something from `from`, and asks for it.
    fn ask(&mut self, at: usize, from: usize) {
        let now = self.now;
        let peer = &mut self.peers[at];
        let Some(link) = peer.links.get_mut(&key(from)) else {
            return;
        };
        let interesting = peer.picker.is_interesting(key(from));
        if interesting != link.connection.is_interested() {
            let message = if interesting {
                Message::Interested
            } else {
                Message::NotInterested
            };
            self.send(at, from, &message);
        }
        let peer = &mut self.peers[at];
        let wanted = peer.picker.wanted_requests(key(from), now);
        let open = peer.picker.requested(key(from)).len();
        let blocks = peer
            .picker
            .next(key(from), wanted.saturating_sub(open), now);
        let asking = open + blocks.len() > 0;
        peer.choker.asking(key(from), asking, now);
        let cancel = peer.picker.to_cancel();
        for block in blocks {
            self.requests.push((now, at, from, block));
            if let Some(link) = self.peers[at].links.get_mut(&key(from)) {
                link.asked.insert(block, now);
            }
            self.send(at, from, &Message::Request(block));
        }
        for (other, block) in cancel {
            self.taken_from_slow += 1;
            self.send(at, number(other), &Message::Cancel(block));
        }
    }

    /// Gives up requests that are open for too long.
    fn time_out(&mut self, at: usize) {
        let now = self.now;
        let peer = &mut self.peers[at];
        let mut cancel = Vec::new();
        for (other, link) in &mut peer.links {
            let open: BTreeSet<Block> = peer.picker.requested(*other).collect();
            link.asked.retain(|block, _| open.contains(block));
            for (block, since) in &link.asked {
                if now - *since >= REQUEST_LIMIT && peer.picker.timed_out(*other, *block, now) {
                    cancel.push((*other, *block));
                }
            }
        }
        for (other, block) in cancel {
            self.send(at, number(other), &Message::Cancel(block));
        }
    }

    fn serve(&mut self, at: usize) {
        let now = self.now;
        let peer = &mut self.peers[at];
        let changes = peer.choker.round(now);
        for other in changes.choke {
            self.send(at, number(other), &Message::Choke);
            let peer = &mut self.peers[at];
            let connection = &peer.links[&other].connection;
            let reject: Vec<Block> = connection.to_reject().collect();
            let open = connection.peer_requested().to_vec();
            peer.uploads
                .retain(|(whom, b)| *whom != other || open.contains(b) && !reject.contains(b));
            for block in reject {
                self.send(at, number(other), &Message::Reject(block));
            }
        }
        for other in changes.unchoke {
            self.send(at, number(other), &Message::Unchoke);
        }

        let peer = &mut self.peers[at];
        peer.budget += peer.speed * TICK.as_millis() as usize / 1000;
        while let Some((other, block)) = self.peers[at].uploads.front().copied() {
            let peer = &mut self.peers[at];
            if peer.budget < block.length as usize {
                return;
            }
            peer.budget -= block.length as usize;
            peer.uploads.pop_front();
            let start = block.index as usize * PIECE + block.begin as usize;
            let mut data = peer.data[start..start + block.length as usize].to_vec();
            if peer.kind == Kind::Bad {
                data[0] ^= 0xff;
            }
            peer.choker.sent(other, block.length, now);
            let message = Message::Piece {
                index: block.index,
                begin: block.begin,
                data: &data,
            };
            self.send(at, number(other), &message);
        }
        // Nothing to send now does not make it faster later.
        self.peers[at].budget = 0;
    }

    /// Who is there for good and has to finish.
    fn stays(&self, peer: usize) -> bool {
        self.peers[peer].kind != Kind::Bad && self.peers[peer].leaves_at.is_none()
    }

    fn run(&mut self) {
        while (1..PEERS).any(|peer| self.stays(peer) && self.peers[peer].finished_at.is_none()) {
            assert!(self.now < Duration::from_secs(1200), "the swarm is stuck");
            for peer in 0..PEERS {
                if self.peers[peer].comes_at == self.now {
                    let here = |other: &usize| {
                        let known = &self.peers[*other];
                        let left = known.leaves_at.is_some_and(|at| at <= self.now);
                        let came = (known.comes_at, *other) < (self.now, peer);
                        came && !left
                    };
                    for other in (0..PEERS).filter(here).collect::<Vec<_>>() {
                        self.connect(peer, other);
                    }
                }
                if self.peers[peer].leaves_at == Some(self.now) {
                    let others: Vec<PeerKey> = self.peers[peer].links.keys().copied().collect();
                    for other in others {
                        self.disconnect(peer, number(other));
                    }
                }
            }
            self.deliver();
            let whole_second = self.now.subsec_millis() == 0;
            for peer in 0..PEERS {
                self.serve(peer);
                if whole_second {
                    self.time_out(peer);
                    let others: Vec<PeerKey> = self.peers[peer].links.keys().copied().collect();
                    for other in others {
                        self.ask(peer, number(other));
                    }
                }
            }
            self.now += TICK;
        }
    }
}

#[test]
fn every_peer_that_stays_gets_every_piece_right() {
    for seed in 1..=3 {
        let mut swarm = Swarm::new(seed);
        swarm.run();
        let mut worst = 0;
        for (number, peer) in swarm.peers.iter().enumerate() {
            if swarm.stays(number) {
                assert!(peer.picker.pieces().is_all(), "peer {number}");
                assert!(peer.data == swarm.content, "peer {number}");
            }
            for (bad, failures) in &peer.named {
                assert!(BAD.contains(&(bad.0 as usize)), "{number} named {bad}");
                worst = worst.max(*failures);
            }
            // Each of the bad ones can spoil some pieces and no more.
            assert!(peer.failures <= 20, "{number}: {}", peer.failures);
        }
        let named: usize = swarm.peers.iter().map(|peer| peer.named.len()).sum();
        let wanted = swarm.peers.len() * PIECES as usize * 3;
        println!(
            "seed {seed}: done after {:?}, {} requests for {wanted} blocks, bad peers named {named} times, \
             after at most {worst} failed pieces, {} requests taken from slow ones",
            swarm.now,
            swarm.requests.len(),
            swarm.taken_from_slow,
        );
        assert!(named > 20, "{named}");
        assert!(LEAVING.iter().all(|(_, at)| swarm.now.as_secs() > *at));
        // The endgame and the choking cost something, but not much.
        assert!(swarm.requests.len() < wanted * 3 / 2);
    }
}

#[test]
fn the_same_seed_gives_the_same_requests() {
    let requests = |seed| {
        let mut swarm = Swarm::new(seed);
        swarm.run();
        swarm.requests
    };
    let first = requests(7);
    assert!(first.len() > 5000);
    assert!(first == requests(7));
    assert!(first != requests(8));
}
