//! Getting the info dictionary from peers of which some lie.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::Duration;

use super::assembly::{Assembly, piece_count};
use crate::peer::MetadataMessage;
use crate::{Info, InfoHash, metainfo};

/// Requests open at one peer.
const MAX_OPEN: usize = 4;

/// Peers that may be asked for the same piece at a time, when no other piece
/// is left to ask for.
const MAX_ASKED: usize = 2;

/// How long a peer that owes answers may say nothing, until it has been
/// silent once. Also how long nobody else is asked for the last pieces.
const TIMEOUT: Duration = Duration::from_secs(10);

/// A peer that let this many times pass in a row is given up.
const MAX_SILENT: u32 = 3;

/// How long a peer is left alone after its first reject.
const REST: Duration = Duration::from_secs(30);

/// A peer that rejected this many times in a row is given up.
const MAX_REFUSALS: u32 = 5;

/// How many of its last pieces tell how fast a peer is, at most.
const RECENT: u32 = 16;

/// Sizes of which pieces are kept while no peer is there that claims them.
const MAX_ORPHANS: usize = 16;

const PIECE_SIZE: usize = MetadataMessage::PIECE_SIZE as usize;

/// What a [`Fetch`] wants done, or has found out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<K> {
    /// Send this peer a [`MetadataMessage::Request`].
    Ask {
        /// The peer.
        peer: K,
        /// The piece, counted from 0.
        piece: u32,
    },
    /// This peer did what no honest one does. It is not asked again. It may
    /// have left already.
    Fault {
        /// The peer.
        peer: K,
        /// What it did.
        fault: Fault,
    },
    /// The dictionary is here and is the one that the info-hash names.
    /// [`Info::as_bytes`] has the raw bytes. This is the last action.
    Done(Box<Info>),
    /// The dictionary is the right one, but it does not describe a torrent
    /// that can be downloaded. Other peers have the same one, so this is the
    /// last action too.
    Unusable(metainfo::Error),
}

/// What gave a peer away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Fault {
    /// It claimed a size of 0 or of more than [`Fetch::MAX_SIZE`].
    Size(u32),
    /// It claimed one size first and another one later.
    SizeChanged {
        /// The first size.
        before: u32,
        /// The other one.
        after: u32,
    },
    /// It sent a piece with a length that does not fit the size it claimed.
    /// Holds the length.
    PieceLength(usize),
    /// It sent bytes that are not in the dictionary.
    WrongData,
    /// The dictionary turned out to have another size than it claimed.
    WrongSize,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size(size) => write!(f, "metadata cannot have {size} bytes"),
            Self::SizeChanged { before, after } => {
                write!(
                    f,
                    "the size of the metadata changed from {before} to {after}"
                )
            }
            Self::PieceLength(length) => write!(
                f,
                "a piece of metadata has {length} bytes, which does not fit its place"
            ),
            Self::WrongData => f.write_str("a piece of metadata was false"),
            Self::WrongSize => f.write_str("the claimed size of the metadata was false"),
        }
    }
}

/// Gets the info dictionary of one torrent from its peers.
///
/// `K` is the caller's name for a connection to a peer. A name must not be
/// used for a second connection: what a peer has sent is remembered under it
/// after it has left. See the [module](super) for how this is used and for
/// its rules.
#[derive(Debug)]
pub struct Fetch<K> {
    info_hash: InfoHash,
    peers: BTreeMap<K, Peer<K>>,
    /// By the size that their peers claim.
    groups: BTreeMap<u32, Group<K>>,
    /// Findings that `poll` has not returned yet.
    found: VecDeque<Action<K>>,
    finished: bool,
    /// The latest time we were told.
    now: Duration,
}

/// The peers that claim one size.
#[derive(Debug)]
struct Group<K> {
    /// The copy they all add to. Stays empty once `alone` is set.
    shared: Assembly<K>,
    /// A shared copy was wrong, so each peer fills its own.
    alone: bool,
    /// Who sent what, of pieces whose bytes are gone.
    sums: Vec<Sum<K>>,
}

impl<K> Default for Group<K> {
    fn default() -> Self {
        Self {
            shared: Assembly::default(),
            alone: false,
            sums: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct Sum<K> {
    from: K,
    piece: u32,
    hash: InfoHash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Useful,
    /// Not asked any more, but what it still sends is welcome. Its copy is
    /// kept for that, as long as nobody else needs the memory.
    GivenUp,
    /// Has been named. Nothing from it counts.
    Bad,
}

/// A request without an answer yet.
#[derive(Debug, Clone, Copy)]
struct Owed {
    piece: u32,
    /// When the peer was asked.
    since: Duration,
    /// The peer has been silent since, so it may never come. If it is only
    /// slow, it still will, and before all that was asked for later.
    late: bool,
}

impl Owed {
    /// True if others need not be asked for the same yet.
    fn is_fresh(&self, now: Duration) -> bool {
        self.since + TIMEOUT > now
    }
}

#[derive(Debug)]
struct Peer<K> {
    /// The size it claims.
    size: u32,
    state: State,
    /// Requests that it has not answered, in the order they were sent.
    owed: Vec<Owed>,
    /// When its time to answer one of those that are not late is over.
    until: Duration,
    /// Pieces that it seems to have forgotten. They are welcome all the same.
    lost: BTreeSet<u32>,
    /// How many requests it has had in all.
    asked: u32,
    /// How often in a row it let the time pass.
    silent: u32,
    /// How often in a row it rejected.
    refusals: u32,
    /// Not to be asked before this.
    rest_until: Duration,
    /// How many pieces it has sent lately.
    sent: u32,
    /// How long it has taken for them, while it owed something or rested.
    worked: Duration,
    /// Since when it has owed something that is not in `worked` yet.
    works_since: Option<Duration>,
    /// Its own copy, once its group no longer shares one.
    own: Assembly<K>,
}

impl<K: Copy + Eq> Peer<K> {
    fn new(size: u32) -> Self {
        Self {
            size,
            state: State::Useful,
            owed: Vec::new(),
            until: Duration::ZERO,
            lost: BTreeSet::new(),
            asked: 0,
            silent: 0,
            refusals: 0,
            rest_until: Duration::ZERO,
            sent: 0,
            worked: Duration::ZERO,
            works_since: None,
            own: Assembly::default(),
        }
    }

    /// The most requests it ever gets.
    fn allowance(&self) -> u32 {
        4 * piece_count(self.size) + 16
    }

    /// The requests that are expected to be answered.
    fn open(&self) -> usize {
        self.owed.iter().filter(|owed| !owed.late).count()
    }

    /// What it owes counts, also when it is late: a slow peer sends that
    /// first, and more requests would only make its queue longer. One that has
    /// gone silent may have forgotten all, so it gets one more.
    fn may_be_asked(&self, now: Duration) -> bool {
        let room = if self.silent == 0 {
            self.owed.len() < MAX_OPEN
        } else {
            self.open() == 0
        };
        room && self.state == State::Useful
            && self.rest_until <= now
            && self.asked < self.allowance()
    }

    fn ask(&mut self, piece: u32, now: Duration) {
        if self.open() == 0 {
            self.until = now + TIMEOUT * (1 << self.silent.min(MAX_SILENT));
        }
        self.owed.push(Owed {
            piece,
            since: now,
            late: false,
        });
        self.asked += 1;
        self.works_since.get_or_insert(now);
    }

    /// Counts a piece. The older ones weigh less and less, or a peer could be
    /// fast once and live on that.
    fn has_sent(&mut self) {
        self.sent += 1;
        if self.sent >= RECENT {
            self.sent /= 2;
            self.worked /= 2;
        }
    }

    /// How long it will need for the rest of its own copy, if it goes on as
    /// before. It gets one piece for free, so a peer that has not been tried
    /// yet is the fastest of all.
    fn needs(&self, now: Duration) -> Duration {
        let since = self.works_since.unwrap_or(now);
        let worked = self.worked + now.saturating_sub(since);
        let missing = piece_count(self.size).saturating_sub(self.own.len() as u32);
        worked.saturating_mul(missing) / (self.sent + 1)
    }

    /// Takes note of an answer. False if nobody asked for it.
    fn answers(&mut self, piece: u32, now: Duration) -> bool {
        if let Some(at) = self.owed.iter().position(|owed| owed.piece == piece) {
            // Answers come in the order of the requests, more or less. What
            // was passed over and is not recent will hardly come any more.
            self.owed.remove(at);
            let passed = self.owed.extract_if(..at, |owed| !owed.is_fresh(now));
            self.lost.extend(passed.map(|owed| owed.piece));
        } else if !self.lost.remove(&piece) {
            return false;
        }
        if let Some(since) = self.works_since.take() {
            self.worked += now.saturating_sub(since);
            self.works_since = (!self.owed.is_empty()).then_some(now);
        }
        // It is there, so the rest can be expected again.
        self.silent = 0;
        self.until = now + TIMEOUT;
        for owed in &mut self.owed {
            owed.late = false;
        }
        true
    }

    /// Nothing is expected of it any more, but may still come.
    fn forget_owed(&mut self) {
        let owed = self.owed.drain(..);
        self.lost.extend(owed.map(|owed| owed.piece));
    }
}

/// How much a copy deserves its memory: the smaller the more. Copies of peers
/// that were given up, and of a size that nobody claims now, come last, then
/// the larger sizes, and of one size those that will take the longest. Slow
/// peers cannot keep the memory from a fast one that way, however much of it
/// they have filled.
type Rank<K> = (bool, u32, Duration, Option<K>);

impl<K: Copy + Ord> Fetch<K> {
    /// The largest dictionary that is fetched, in bytes.
    ///
    /// Most of a dictionary are the hashes of the pieces, 20 bytes each. 16
    /// MiB have room for 800 000 of them, which is a torrent of 3 TiB in
    /// pieces of 4 MiB. Usual ones have some hundred KiB, and what is parsed
    /// afterwards takes a multiple of its size in memory.
    pub const MAX_SIZE: u32 = 16 * 1024 * 1024;

    /// The most memory for pieces, in bytes, counting those that were asked
    /// for: two of the largest dictionaries.
    pub const MAX_MEMORY: usize = 2 * Self::MAX_SIZE as usize;

    /// Starts to look for the dictionary that `info_hash` names.
    pub fn new(info_hash: InfoHash) -> Self {
        Self {
            info_hash,
            peers: BTreeMap::new(),
            groups: BTreeMap::new(),
            found: VecDeque::new(),
            finished: false,
            now: Duration::ZERO,
        }
    }

    /// A peer speaks `ut_metadata` and claims that the dictionary has `size`
    /// bytes: [`ExtendedHandshake::metadata_size`]. A peer that names no size
    /// does not have it.
    ///
    /// Call it again when the peer sends another handshake. The same size
    /// means that a peer that rejected or was silent is worth asking again.
    ///
    /// [`ExtendedHandshake::metadata_size`]: crate::peer::ExtendedHandshake::metadata_size
    pub fn arrived(&mut self, peer: K, size: u32) {
        if self.finished {
            return;
        }
        if let Some(known) = self.peers.get_mut(&peer) {
            if known.size != size {
                self.size_changed(peer, size);
            } else if known.state != State::Bad {
                if known.state == State::GivenUp {
                    known.state = State::Useful;
                    known.silent = 0;
                    known.forget_owed();
                }
                known.refusals = 0;
                known.rest_until = Duration::ZERO;
            }
            return;
        }
        self.peers.insert(peer, Peer::new(size));
        if size == 0 || size > Self::MAX_SIZE {
            self.blame(peer, size, Fault::Size(size));
        } else {
            self.groups.entry(size).or_default();
        }
    }

    /// A peer sent a piece: the fields of a [`MetadataMessage::Data`]. What
    /// nobody asked for is ignored.
    pub fn piece(
        &mut self,
        peer: K,
        piece: u32,
        total_size: Option<u32>,
        data: &[u8],
        now: Duration,
    ) {
        self.now = self.now.max(now);
        let Some(sender) = self.peers.get_mut(&peer) else {
            return;
        };
        if sender.state == State::Bad {
            return;
        }
        let size = sender.size;
        if let Some(other) = total_size.filter(|other| *other != size) {
            return self.size_changed(peer, other);
        }
        if !sender.answers(piece, self.now) {
            return;
        }
        let length = MetadataMessage::piece_len(size, piece);
        if length.is_none_or(|length| length as usize != data.len()) {
            return self.blame(peer, size, Fault::PieceLength(data.len()));
        }
        sender.state = State::Useful;
        sender.refusals = 0;
        sender.has_sent();

        let group = self.groups.entry(size).or_default();
        if group.alone {
            if !sender.own.has(piece) && self.make_room(peer, data.len()) {
                self.add_alone(peer, size, piece, data);
            }
        } else if group.shared.has(piece) {
            // Two were asked. The first answer counts, but once we know the
            // right one, this one can tell on its sender as well.
            if group.sums.len() < 4 * piece_count(size) as usize {
                group.sums.push(Sum {
                    from: peer,
                    piece,
                    hash: InfoHash::of(data),
                });
            }
        } else if self.make_room(peer, data.len()) {
            self.add_shared(peer, size, piece, data);
        }
    }

    /// A peer does not give us a piece: [`MetadataMessage::Reject`].
    pub fn rejected(&mut self, peer: K, piece: u32, now: Duration) {
        self.now = self.now.max(now);
        let Some(sender) = self.peers.get_mut(&peer) else {
            return;
        };
        // Several requests are open, so rejects come in groups. One group
        // counts once.
        if sender.state != State::Bad
            && sender.answers(piece, self.now)
            && sender.rest_until <= self.now
        {
            let rest = REST * (1 << sender.refusals.min(MAX_REFUSALS));
            sender.rest_until = self.now + rest;
            // It will be ready that much later, so it cannot reject and still
            // count as fast.
            sender.worked += rest;
            sender.refusals += 1;
            if sender.refusals >= MAX_REFUSALS {
                sender.state = State::GivenUp;
            }
        }
    }

    /// The connection to a peer has ended. Its pieces stay as good as they
    /// were.
    pub fn left(&mut self, peer: K) {
        self.peers.remove(&peer);
        self.tidy();
    }

    /// The next thing to do, or `None` if there is nothing to do before
    /// something happens or the [`deadline`](Self::deadline) comes.
    pub fn poll(&mut self, now: Duration) -> Option<Action<K>> {
        self.now = self.now.max(now);
        if let Some(action) = self.found.pop_front() {
            return Some(action);
        }
        if self.finished {
            return None;
        }
        self.expire();
        self.ask()
    }

    /// When to call [`poll`](Self::poll) again if nothing happens until then.
    pub fn deadline(&self) -> Option<Duration> {
        let peers = self.peers.values();
        peers
            .flat_map(|peer| {
                let rest = (peer.state == State::Useful).then_some(peer.rest_until);
                let until = (peer.open() > 0).then_some(peer.until);
                // From then on others may be asked for the same.
                let owed = peer.owed.iter().filter(|_| peer.silent == 0);
                let stale = owed.map(|owed| owed.since + TIMEOUT);
                stale.chain(until).chain(rest)
            })
            .filter(|time| *time > self.now)
            .min()
    }

    /// True if nobody is left who can be asked or still owes an answer. Only
    /// a peer that [`arrived`](Self::arrived) later can help then.
    pub fn needs_peers(&self) -> bool {
        !self.finished
            && self.peers.values().all(|peer| {
                peer.open() == 0 && (peer.state != State::Useful || peer.asked >= peer.allowance())
            })
    }

    /// True once the dictionary has been found. Nothing happens after that.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// How many bytes of pieces are held now.
    pub fn memory(&self) -> usize {
        let shared = self.groups.values().map(|group| group.shared.bytes());
        let own = self.peers.values().map(|peer| peer.own.bytes());
        shared.chain(own).sum()
    }

    fn size_changed(&mut self, peer: K, after: u32) {
        if let Some(known) = self.peers.get(&peer)
            && known.state != State::Bad
        {
            let before = known.size;
            self.blame(peer, before, Fault::SizeChanged { before, after });
        }
    }

    /// Names a peer that claimed `size`, and forgets what it sent.
    fn blame(&mut self, peer: K, size: u32, fault: Fault) {
        if let Some(bad) = self.peers.get_mut(&peer) {
            *bad = Peer::new(bad.size);
            bad.state = State::Bad;
        }
        if let Some(group) = self.groups.get_mut(&size) {
            group.shared.remove_sender(peer);
            group.sums.retain(|sum| sum.from != peer);
        }
        self.found.push_back(Action::Fault { peer, fault });
        self.tidy();
    }

    /// Adds to the copy that all peers of a size share.
    fn add_shared(&mut self, peer: K, size: u32, piece: u32, data: &[u8]) {
        let Some(group) = self.groups.get_mut(&size) else {
            return;
        };
        group.shared.add(piece, peer, data.into());
        if !group.shared.is_complete(size) {
            return;
        }
        if let Some(raw) = group.shared.check(self.info_hash) {
            return self.finish(&raw);
        }
        let wrong = std::mem::take(&mut group.shared);
        let senders: BTreeSet<K> = wrong.iter().map(|(_, from, _)| from).collect();
        if senders.len() == 1 {
            return self.blame(peer, size, Fault::WrongData);
        }
        group.alone = true;
        for (piece, from, data) in wrong.into_pieces() {
            group.sums.push(Sum {
                from,
                piece,
                hash: InfoHash::of(&data),
            });
            if let Some(sender) = self.peers.get_mut(&from)
                && sender.state != State::Bad
            {
                sender.own.add(piece, from, data);
            }
        }
    }

    /// Adds to the copy that only this peer fills.
    fn add_alone(&mut self, peer: K, size: u32, piece: u32, data: &[u8]) {
        let Some(sender) = self.peers.get_mut(&peer) else {
            return;
        };
        sender.own.add(piece, peer, data.into());
        if sender.own.is_complete(size) {
            match sender.own.check(self.info_hash) {
                Some(raw) => self.finish(&raw),
                None => self.blame(peer, size, Fault::WrongData),
            }
        }
    }

    /// The right bytes are here: names everybody who said something else, and
    /// reads them.
    fn finish(&mut self, raw: &[u8]) {
        let right = |piece: u32| {
            let start = piece as usize * PIECE_SIZE;
            raw.get(start..raw.len().min(start + PIECE_SIZE))
        };
        let mut bad = BTreeMap::new();
        for (size, group) in &self.groups {
            if *size as usize == raw.len() {
                let wrong = group.sums.iter();
                let wrong =
                    wrong.filter(|sum| right(sum.piece).map(InfoHash::of) != Some(sum.hash));
                bad.extend(wrong.map(|sum| (sum.from, Fault::WrongData)));
            }
        }
        for (key, peer) in &self.peers {
            if peer.state == State::Bad {
                continue;
            }
            let mut own = peer.own.iter();
            if peer.size as usize != raw.len() {
                bad.insert(*key, Fault::WrongSize);
            } else if own.any(|(piece, _, data)| right(piece) != Some(data)) {
                bad.insert(*key, Fault::WrongData);
            }
        }
        let faults = bad.into_iter();
        self.found
            .extend(faults.map(|(peer, fault)| Action::Fault { peer, fault }));
        self.found.push_back(match Info::from_bytes(raw) {
            Ok(info) => Action::Done(Box::new(info)),
            Err(error) => Action::Unusable(error),
        });
        self.finished = true;
        self.peers.clear();
        self.groups.clear();
    }

    /// Ends the wait for peers that have said nothing for too long.
    fn expire(&mut self) {
        for peer in self.peers.values_mut() {
            let silent = peer.open() > 0 && peer.until <= self.now;
            if silent {
                for owed in &mut peer.owed {
                    owed.late = true;
                }
            }
            if peer.state != State::Useful {
                continue;
            }
            peer.silent += u32::from(silent);
            let spent = peer.asked >= peer.allowance() && peer.open() == 0;
            if peer.silent >= MAX_SILENT || spent {
                peer.state = State::GivenUp;
            }
        }
    }

    /// Opens one more request, at the peer that has the fewest. Of those that
    /// fill their own copies, first at the one that will be ready first.
    fn ask(&mut self) -> Option<Action<K>> {
        let peers = self.peers.iter();
        let mut free: Vec<_> = peers
            .filter(|(_, peer)| peer.may_be_asked(self.now))
            .map(|(key, peer)| {
                let alone = self.is_alone(peer.size);
                let needs = alone.then(|| peer.needs(self.now));
                (peer.silent, needs, peer.open(), *key)
            })
            .collect();
        free.sort_unstable();
        for (.., key) in free {
            let Some(piece) = self.choose(key) else {
                continue;
            };
            if !self.make_room(key, PIECE_SIZE) {
                continue;
            }
            if let Some(peer) = self.peers.get_mut(&key) {
                peer.ask(piece, self.now);
            }
            return Some(Action::Ask { peer: key, piece });
        }
        None
    }

    /// True if the peers that claim this size no longer share a copy.
    fn is_alone(&self, size: u32) -> bool {
        self.groups.get(&size).is_some_and(|group| group.alone)
    }

    /// What to ask a peer for: the first of the pieces that are the least
    /// likely to be on their way already.
    fn choose(&self, key: K) -> Option<u32> {
        let peer = self.peers.get(&key)?;
        let group = self.groups.get(&peer.size)?;
        // Those of the same size.
        let others = self.peers.iter();
        let others = others.filter(|(other, state)| **other != key && state.size == peer.size);
        if group.alone {
            // More copies than there is memory for would only push each other
            // out. Those that are ready first go on, not those that were
            // there first, or slow peers could make a fast one wait.
            let mine = (peer.needs(self.now), key);
            let ahead = others.filter(|(key, other)| {
                let busy = other.state == State::Useful && other.silent == 0 && other.open() > 0;
                busy && (other.needs(self.now), **key) < mine
            });
            let copies = Self::MAX_MEMORY / (piece_count(peer.size) as usize * PIECE_SIZE);
            if ahead.count() >= copies {
                return None;
            }
            return self.least(peer, &peer.own, |_| Some(0));
        }
        let others = others.map(|(_, other)| other);
        // By how many each piece is owed, and by how many of those that are
        // expected to send it soon.
        let mut asked: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
        for other in others {
            let expected = other.state == State::Useful && other.silent == 0;
            for owed in &other.owed {
                let (all, soon) = asked.entry(owed.piece).or_default();
                *all += 1;
                *soon += usize::from(expected && owed.is_fresh(self.now));
            }
        }
        self.least(peer, &group.shared, |piece| match asked.get(&piece) {
            None => Some(0),
            Some((_, soon)) if *soon >= MAX_ASKED => None,
            Some((all, _)) => Some(*all),
        })
    }

    /// The first piece not in `copy` that this peer owes the fewest times, and
    /// of those the one with the lowest `count`. Without a count it is left
    /// out.
    fn least(
        &self,
        peer: &Peer<K>,
        copy: &Assembly<K>,
        count: impl Fn(u32) -> Option<usize>,
    ) -> Option<u32> {
        let mut best = None;
        for piece in (0..piece_count(peer.size)).filter(|piece| !copy.has(*piece)) {
            let mut owed = peer.owed.iter().filter(|owed| owed.piece == piece);
            if owed.any(|owed| !owed.late) {
                continue;
            }
            let own = peer.owed.iter().filter(|owed| owed.piece == piece).count();
            let own = own + usize::from(peer.lost.contains(&piece));
            let Some(count) = count(piece) else {
                continue;
            };
            let rank = (own, count, piece);
            if best.is_none_or(|best| rank < best) {
                best = Some(rank);
            }
            if (own, count) == (0, 0) {
                break;
            }
        }
        best.map(|(.., piece)| piece)
    }

    /// Sees to it that `bytes` more fit into the memory for the copy that
    /// this peer adds to, at the cost of copies that deserve it less.
    fn make_room(&mut self, key: K, bytes: usize) -> bool {
        let Some(peer) = self.peers.get(&key) else {
            return false;
        };
        let size = peer.size;
        let mine: Rank<K> = if self.is_alone(size) {
            (false, size, peer.needs(self.now), Some(key))
        } else {
            (false, size, Duration::ZERO, None)
        };
        loop {
            let open: usize = self.peers.values().map(Peer::open).sum();
            if self.memory() + open * PIECE_SIZE + bytes <= Self::MAX_MEMORY {
                return true;
            }
            match self.least_deserving() {
                Some(rank) if rank > mine => self.drop_copy(rank),
                _ => return false,
            }
        }
    }

    fn least_deserving(&self) -> Option<Rank<K>> {
        let claimed = self.claimed();
        let groups = self.groups.iter();
        let shared = groups
            .filter(|(_, group)| group.shared.len() > 0)
            .map(|(size, _)| (!claimed.contains(size), *size, Duration::ZERO, None));
        let peers = self.peers.iter();
        let own = peers
            .filter(|(_, peer)| peer.own.len() > 0)
            .map(|(key, peer)| {
                let given_up = peer.state != State::Useful;
                (given_up, peer.size, peer.needs(self.now), Some(*key))
            });
        shared.chain(own).max()
    }

    fn drop_copy(&mut self, (_, size, _, key): Rank<K>) {
        let copy = match key {
            Some(key) => self.peers.get_mut(&key).map(|peer| &mut peer.own),
            None => self.groups.get_mut(&size).map(|group| &mut group.shared),
        };
        if let Some(copy) = copy {
            *copy = Assembly::default();
        }
    }

    /// The sizes that somebody claims who can still be of use.
    fn claimed(&self) -> BTreeSet<u32> {
        let peers = self.peers.values();
        peers
            .filter(|peer| peer.state == State::Useful)
            .map(|peer| peer.size)
            .collect()
    }

    /// Forgets sizes that nobody claims any more, but a few of them only when
    /// there are too many: the next peer may claim the same.
    fn tidy(&mut self) {
        let peers = self.peers.values();
        let present: BTreeSet<u32> = peers
            .filter(|peer| peer.state != State::Bad)
            .map(|peer| peer.size)
            .collect();
        self.groups.retain(|size, group| {
            present.contains(size) || group.shared.len() > 0 || !group.sums.is_empty()
        });
        while self.groups.len() > present.len() + MAX_ORPHANS {
            let mut sizes = self.groups.keys().rev();
            match sizes.find(|size| !present.contains(size)).copied() {
                Some(size) => self.groups.remove(&size),
                None => return,
            };
        }
    }
}
