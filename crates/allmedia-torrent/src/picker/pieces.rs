//! Which block to ask which peer for.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use super::PeerKey;
use super::begun::{Begun, MOST_ASKED};
use super::doubt::{Doubt, Sharing};
use super::order::{Fit, Key, Order, Stage, Walk};
use super::random::shuffled;
use super::rate::Rate;
use super::reach::{Reach, Standing};
use super::selection::{Files, Priority};
use crate::Info;
use crate::peer::{BLOCK_SIZE, Bitfield, Block};

/// So many pieces are complete before the rarest come first. Whoever has no
/// piece yet has nothing to trade, and the rarest pieces are slow to get.
const RANDOM_FIRST: u32 = 4;

/// How long a peer is not asked again for a piece of which it refused a
/// block or did not send one in time.
const AVOID_FOR: Duration = Duration::from_secs(30);

/// A peer that has so many pieces it was not able to send is not asked for
/// anything until the first of them may be asked for again.
const AVOID_LIMIT: usize = 64;

/// How many of the pieces a peer suggests are remembered.
const SUGGESTED_LIMIT: usize = 16;

/// How many pieces are remembered that a peer lets us have while it chokes
/// us.
const ALLOWED_LIMIT: usize = 128;

/// If nothing has come for so long of a piece that several peers share, they
/// count as slow, however much of it is here.
const STALLED: Duration = Duration::from_secs(60);

/// The bytes per second expected of a peer that has not sent anything yet.
/// Low, because a piece that is on its way may be thrown away on the strength
/// of it.
const UNKNOWN_SPEED: u64 = 32 * 1024;

/// The requests to keep open at a peer, whatever its speed.
const FEWEST_REQUESTS: usize = 4;
const MOST_REQUESTS: usize = 250;

/// The seconds over which the speed of a peer is measured.
const SPEED_WINDOW: usize = 5;

/// What decides between pieces of the same priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Random,
    RarestFirst,
    Sequential,
}

#[derive(Debug, Clone, Copy)]
struct Piece {
    /// How many peers have it, without those that joined with every piece:
    /// they make no difference between pieces.
    holders: u32,
    priority: Priority,
    /// It is the first or the last one of a wanted file.
    is_end: bool,
    /// Its place in the order. `None` if no block of it can be asked for.
    stage: Option<Stage>,
}

/// What there is to know about each piece on its own.
#[derive(Debug)]
struct Table {
    pieces: Vec<Piece>,
    mode: Mode,
    seed: u64,
}

impl Table {
    fn get(&self, index: u32) -> Option<&Piece> {
        self.pieces.get(index as usize)
    }

    /// Where the piece stands in the order, if it does.
    fn key(&self, index: u32) -> Option<Key> {
        let piece = self.get(index)?;
        let (rank, tie) = match self.mode {
            Mode::Random => (0, shuffled(self.seed, index)),
            Mode::RarestFirst => (piece.holders, shuffled(self.seed, index)),
            Mode::Sequential => (u32::from(!piece.is_end), 0),
        };
        Some(Key {
            stage: piece.stage?,
            urgency: Priority::High as u8 - piece.priority as u8,
            rank,
            tie,
            index,
        })
    }

    fn is_wanted(&self, index: u32) -> bool {
        self.get(index)
            .is_some_and(|piece| piece.priority != Priority::Skip)
    }
}

/// What there is to know about a peer.
#[derive(Debug)]
struct Peer {
    /// Where it is in [`Reach`].
    place: usize,
    pieces: Bitfield,
    /// It joined with every piece, so [`Picker::seeds`] counts it.
    is_seed: bool,
    /// How many pieces it has that we want and do not have.
    interesting: u32,
    choking: bool,
    allowed: BTreeSet<u32>,
    suggested: Vec<u32>,
    /// Pieces it is not asked for until the time given, which is in
    /// [`Picker::avoided`] as well.
    avoid: BTreeMap<u32, Duration>,
    requests: BTreeSet<Block>,
    /// Pieces that come from this peer only.
    own: Vec<u32>,
    walk: Walk,
    speed: Rate<SPEED_WINDOW>,
    /// The most it has sent in a second, which is what it can be expected to
    /// do again after it had nothing to do. 0 if it has not sent anything.
    best_speed: u64,
    /// False if it let a request run out and has sent nothing since, true if
    /// it has sent something since. `None` if neither has happened yet:
    /// nobody knows what it will do.
    answers: Option<bool>,
    /// How many requests it keeps in its queue.
    queue_limit: Option<u32>,
    /// It had a part in so many failed pieces that came from several peers,
    /// none of which has been named.
    failures: u32,
    /// So many whole pieces it has to send by itself before it may share one
    /// again.
    probation: u32,
    /// The open piece it was last asked for a part of while on probation.
    shared: Option<u32>,
    banned: bool,
    /// It is a [source](Picker::join_source) and no peer: it gets whole pieces,
    /// and shares none before the endgame.
    is_source: bool,
    /// It was looked for something to ask it for, and there was nothing,
    /// though nothing else is asked of it.
    is_idle: bool,
}

impl Peer {
    fn new(place: usize, pieces: Bitfield) -> Self {
        Self {
            place,
            is_seed: pieces.is_all(),
            pieces,
            interesting: 0,
            choking: true,
            allowed: BTreeSet::new(),
            suggested: Vec::new(),
            avoid: BTreeMap::new(),
            requests: BTreeSet::new(),
            own: Vec::new(),
            walk: Walk::new(),
            speed: Rate::new(),
            best_speed: 0,
            answers: None,
            queue_limit: None,
            failures: 0,
            probation: 0,
            shared: None,
            banned: false,
            is_source: false,
            is_idle: false,
        }
    }

    /// True if the piece may be asked for, if the peer has it.
    fn may_ask(&self, index: u32) -> bool {
        (!self.choking || self.allowed.contains(&index)) && !self.avoid.contains_key(&index)
    }

    /// False while nothing at all is to be asked of the peer.
    fn is_usable(&self) -> bool {
        !self.banned && self.avoid.len() < AVOID_LIMIT
    }

    /// What [`Reach`] has to know. `None` while nothing is to be asked of it.
    fn standing(&self) -> Option<Standing> {
        self.is_usable().then(|| Standing {
            choking: self.choking,
            answers: self.answers == Some(true),
            sharing: match self.is_source {
                true => Sharing::Nothing,
                false => Sharing::new(self.probation, self.failures, None),
            },
        })
    }

    /// True if it adds nothing to what others have begun.
    fn is_alone(&self) -> bool {
        self.probation > 0 || self.is_source
    }

    /// True if a request for a block of the piece is open.
    fn is_asked(&self, index: u32) -> bool {
        let first = Block {
            index,
            begin: 0,
            length: 0,
        };
        let next = self.requests.range(first..).next();
        next.is_some_and(|block| block.index == index)
    }

    /// What it may be asked for together with others, going by the pieces in
    /// `begun`.
    fn sharing(&self, begun: &BTreeMap<u32, Begun>) -> Sharing {
        match self.is_source {
            true => Sharing::Nothing,
            false => self.last_sharing(begun),
        }
    }

    /// The same in the endgame, in which a source has a part.
    fn last_sharing(&self, begun: &BTreeMap<u32, Begun>) -> Sharing {
        // One that is done or was given up does not count any more.
        let shared = self.shared.filter(|index| begun.contains_key(index));
        Sharing::new(self.probation, self.failures, shared)
    }

    /// How long it would need for so many bytes.
    fn time_for(&self, bytes: u32) -> Duration {
        let speed = match self.best_speed {
            0 => UNKNOWN_SPEED,
            speed => speed,
        };
        Duration::from_secs(u64::from(bytes) / speed)
    }

    /// True if the peer can be asked for the piece.
    fn can_send(&self, index: u32) -> bool {
        self.pieces.get(index) && self.may_ask(index) && self.is_usable()
    }
}

/// The peers that sent a bad piece together, one of which must be bad.
#[derive(Debug)]
struct Suspicion {
    index: u32,
    senders: BTreeSet<PeerKey>,
}

/// Decides which block to ask which peer for.
///
/// See the [module](super) for the rules it follows and for how it is used
/// together with [`Connection`](crate::peer::Connection).
///
/// Methods that name a peer that has not joined, or a piece the torrent does
/// not have, do nothing.
#[derive(Debug)]
pub struct Picker {
    piece_length: u32,
    last_piece: u32,
    files: Files,
    priorities: Vec<Priority>,
    have: Bitfield,
    /// How many wanted pieces we do not have.
    missing: u32,
    table: Table,
    order: Order,
    sequential: bool,
    /// Peers that joined with every piece.
    seeds: u32,
    begun: BTreeMap<u32, Begun>,
    /// Those of the begun pieces that have an owner.
    owned: BTreeSet<u32>,
    doubts: BTreeMap<u32, Doubt>,
    /// What no peer has been named for yet.
    suspicions: Vec<Suspicion>,
    peers: BTreeMap<PeerKey, Peer>,
    /// What there is in `peers`, for questions about all of them. Whatever
    /// changes there is [told](Self::tell) or changed here as well.
    reach: Reach,
    /// When which peer may be asked for which piece again.
    avoided: BTreeSet<(Duration, PeerKey, u32)>,
    /// Peers that sent a bad piece, also those that have left: blocks of
    /// theirs may still be in pieces that are not complete.
    banned: BTreeSet<PeerKey>,
    /// Requests that were closed and have not been cancelled yet.
    closed: Vec<(PeerKey, Block)>,
    looked: u64,
    /// What [`next`](Self::next) went through apart from pieces.
    other_steps: u64,
}

impl Picker {
    /// A picker for the torrent `info`, of which we already have the pieces
    /// `have`. Every file is wanted with [`Priority::Normal`].
    ///
    /// `seed` decides which piece comes first among equals. Take a random
    /// number: if all clients made the same choice, they would all have the
    /// same pieces and nothing to trade. The same seed and the same calls
    /// give the same requests.
    pub fn new(info: &Info, have: &Bitfield, seed: u64) -> Result<Self, PickerError> {
        let too_large = || PickerError::TooLarge {
            pieces: info.piece_count(),
            piece_length: info.piece_length(),
        };
        let count = u32::try_from(info.piece_count()).map_err(|_| too_large())?;
        let last = info.piece_count().saturating_sub(1);
        // The longest piece there is: a torrent shorter than its piece length
        // has only the last one.
        let longest = info.piece_size(0).unwrap_or(0);
        let piece_length = u32::try_from(longest).map_err(|_| too_large())?;
        let last_piece = u32::try_from(info.piece_size(last).unwrap_or(0));

        let mut ours = Bitfield::none(count);
        for index in have.iter() {
            ours.set(index);
        }
        let piece = Piece {
            holders: 0,
            priority: Priority::Skip,
            is_end: false,
            stage: None,
        };
        let files = Files::new(info, count);
        let mut picker = Self {
            piece_length,
            last_piece: last_piece.map_err(|_| too_large())?,
            priorities: vec![Priority::Normal; files.count()],
            files,
            have: ours,
            missing: 0,
            table: Table {
                pieces: vec![piece; count as usize],
                mode: Mode::Random,
                seed,
            },
            order: Order::default(),
            sequential: false,
            seeds: 0,
            begun: BTreeMap::new(),
            owned: BTreeSet::new(),
            doubts: BTreeMap::new(),
            suspicions: Vec::new(),
            peers: BTreeMap::new(),
            reach: Reach::new(count),
            avoided: BTreeSet::new(),
            banned: BTreeSet::new(),
            closed: Vec::new(),
            looked: 0,
            other_steps: 0,
        };
        picker.apply_files();
        Ok(picker)
    }

    // What is wanted.

    /// Says how much each file is wanted, in the order of
    /// [`Info::files`](crate::Info::files). A piece that several files share
    /// has the highest priority of them.
    ///
    /// Returns the open requests for blocks that are not wanted any more.
    /// They are closed; send the peers a
    /// [`Cancel`](crate::peer::Message::Cancel).
    pub fn set_files(
        &mut self,
        priorities: &[Priority],
    ) -> Result<Vec<(PeerKey, Block)>, PickerError> {
        if priorities.len() != self.files.count() {
            return Err(PickerError::FileCount {
                expected: self.files.count(),
                actual: priorities.len(),
            });
        }
        self.priorities = priorities.to_vec();
        Ok(self.apply_files())
    }

    fn apply_files(&mut self) -> Vec<(PeerKey, Block)> {
        let priorities = self.files.priorities(&self.priorities);
        for (piece, priority) in self.table.pieces.iter_mut().zip(priorities) {
            piece.priority = priority;
            piece.is_end = false;
        }
        for end in self.files.ends(&self.priorities) {
            self.table.pieces[end as usize].is_end = true;
        }

        let unwanted = self
            .begun
            .iter()
            .filter(|(index, _)| !self.table.is_wanted(**index));
        let cancel: Vec<_> = unwanted.flat_map(|(_, begun)| begun.waiting()).collect();
        for (peer, block) in &cancel {
            self.release(*peer, *block);
        }

        let missing = |index: &u32| self.table.is_wanted(*index) && !self.have.get(*index);
        self.missing = (0..self.piece_count()).filter(missing).count() as u32;
        for peer in self.peers.values_mut() {
            peer.interesting = peer.pieces.iter().filter(missing).count() as u32;
        }
        for index in 0..self.piece_count() {
            self.table.pieces[index as usize].stage = self.stage(index);
        }
        self.sort_all();
        cancel
    }

    /// Switches between downloading in order, for a preview while the rest
    /// is on its way, and rarest first. In order means: the first and the
    /// last piece of each wanted file, where players find what a file holds,
    /// then the others from front to back.
    pub fn set_sequential(&mut self, sequential: bool) {
        if self.sequential != sequential {
            self.sequential = sequential;
            self.sort_all();
        }
    }

    // Peers.

    /// A peer has joined, and has `pieces`. It chokes us until
    /// [`unchoked`](Self::unchoked).
    ///
    /// If it says only later what it has, let it join with
    /// [`Bitfield::none`] and call [`set_pieces`](Self::set_pieces) then. A
    /// key that is in use already is taken to have left first.
    pub fn join(&mut self, peer: PeerKey, pieces: Bitfield) {
        self.leave(peer);
        self.count_holder(&pieces, true);
        let mut new = Peer::new(self.reach.join(), pieces);
        self.reach.hold(new.place, &new.pieces, new.is_seed, true);
        new.interesting = self.count_interesting(&new.pieces);
        new.banned = self.banned.contains(&peer);
        self.peers.insert(peer, new);
        self.tell(peer);
    }

    /// Something has joined that is no peer but has every piece and serves
    /// us, such as a [web seed](crate::metainfo::Metainfo::web_seeds). It is
    /// asked with [`next_run`](Self::next_run). In all else it is like a peer:
    /// it can be [away for a while](Self::choked), be [named](Failed::bad) for
    /// a bad piece, and [leave](Self::leave).
    ///
    /// It gets whole pieces that nobody else is asked for, so what is wrong
    /// with one of them is its own fault. Only in the endgame it shares.
    pub fn join_source(&mut self, source: PeerKey) {
        self.join(source, Bitfield::all(self.piece_count()));
        if let Some(known) = self.peers.get_mut(&source) {
            known.is_source = true;
            known.choking = false;
            known.walk.restart(true);
        }
        self.tell(source);
    }

    /// The peer has said which pieces it has, all at once
    /// ([`Event::Pieces`](crate::peer::Event::Pieces)).
    pub fn set_pieces(&mut self, peer: PeerKey, pieces: Bitfield) {
        let interesting = self.count_interesting(&pieces);
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        let was_seed = known.is_seed;
        known.is_seed = pieces.is_all();
        known.interesting = interesting;
        known.walk.restart(known.is_alone());
        let before = std::mem::replace(&mut known.pieces, pieces.clone());
        self.reach.hold(known.place, &before, was_seed, false);
        self.reach.hold(known.place, &pieces, known.is_seed, true);
        self.uncount_holder(&before, was_seed);
        self.count_holder(&pieces, true);
    }

    /// The peer has one more piece.
    pub fn have(&mut self, peer: PeerKey, index: u32) {
        let missing = self.is_missing(index);
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        if !known.pieces.set(index) {
            return;
        }
        known.interesting += u32::from(missing);
        self.reach.hold_one(known.place, index, true);
        self.refile(index, |piece| piece.holders += 1);
        // For this peer the piece is new, even where it did not move.
        if let Some(key) = self.table.key(index)
            && let Some(known) = self.peers.get_mut(&peer)
        {
            known.walk.offer(key);
        }
    }

    /// The peer has left. Its open requests can be asked elsewhere.
    pub fn leave(&mut self, peer: PeerKey) {
        self.release_all(peer);
        if let Some(gone) = self.peers.remove(&peer) {
            self.uncount_holder(&gone.pieces, gone.is_seed);
            self.forget_place(peer, &gone);
            // Without any of the peers there is nobody left to clear.
            let peers = &self.peers;
            self.suspicions
                .retain(|suspicion| suspicion.senders.iter().any(|p| peers.contains_key(p)));
            for doubt in self.doubts.values_mut() {
                doubt.forget(peer);
            }
        }
    }

    /// The peer stopped serving us and dropped the requests `dropped`, as
    /// [`Event::Choked`](crate::peer::Event::Choked) says.
    pub fn choked(&mut self, peer: PeerKey, dropped: &[Block]) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.choking = true;
        }
        self.tell(peer);
        for block in dropped {
            self.release(peer, *block);
        }
    }

    /// The peer serves us from now on.
    pub fn unchoked(&mut self, peer: PeerKey) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.choking = false;
        }
        self.tell(peer);
    }

    /// Whatever `peer` has begun can be begun by others now. It stays, and can
    /// be asked again.
    pub fn give_back(&mut self, peer: PeerKey) {
        self.release_all(peer);
    }

    /// The same for one that has sent next to nothing. It is no longer taken to
    /// be as fast as it once was.
    pub fn too_slow(&mut self, peer: PeerKey, now: Duration) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.best_speed = known.speed.per_second(now).max(1);
        }
        self.release_all(peer);
    }

    /// We may ask the peer for piece `index` even while it chokes us.
    pub fn allowed_fast(&mut self, peer: PeerKey, index: u32) {
        if let Some(known) = self.peers.get_mut(&peer)
            && known.allowed.len() < ALLOWED_LIMIT
        {
            known.allowed.insert(index);
            self.reach.allow(known.place, index, true);
        }
    }

    /// The peer would like to be asked for piece `index`. It is, if nothing
    /// but the seed speaks for another one. The last 16 are remembered.
    pub fn suggested(&mut self, peer: PeerKey, index: u32) {
        if let Some(known) = self.peers.get_mut(&peer)
            && !known.suggested.contains(&index)
        {
            if known.suggested.len() >= SUGGESTED_LIMIT {
                known.suggested.remove(0);
            }
            known.suggested.push(index);
        }
    }

    /// How many requests the peer keeps in its queue: `reqq` of its extended
    /// handshake.
    pub fn set_queue_limit(&mut self, peer: PeerKey, requests: u32) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.queue_limit = Some(requests);
        }
    }

    /// How many requests to keep open at the peer: as many blocks as it
    /// sends in two seconds, so that it never runs dry while a request is on
    /// its way.
    ///
    /// At least 4 and at most 250, and never more than the peer
    /// [keeps in its queue](Self::set_queue_limit). The speed is that of the
    /// last five seconds.
    pub fn wanted_requests(&self, peer: PeerKey, now: Duration) -> usize {
        let Some(known) = self.peers.get(&peer) else {
            return 0;
        };
        let two_seconds = known.speed.per_second(now).saturating_mul(2);
        let blocks = two_seconds.div_ceil(u64::from(BLOCK_SIZE));
        let limit = known.queue_limit.map_or(MOST_REQUESTS, |limit| {
            (limit as usize).clamp(1, MOST_REQUESTS)
        });
        usize::try_from(blocks)
            .unwrap_or(limit)
            .clamp(FEWEST_REQUESTS.min(limit), limit)
    }

    // Requests.

    /// Up to `how_many` blocks to ask the peer for now, in the order to ask.
    /// They count as asked for from here on.
    ///
    /// Nothing is left to ask of this peer if there are fewer. That can
    /// change with every other call, also with one about another peer, and as
    /// time passes. So call this for every peer once a second or so, not only
    /// when something has come from it.
    ///
    /// It may close requests of other peers; see
    /// [`to_cancel`](Self::to_cancel).
    pub fn next(&mut self, peer: PeerKey, how_many: usize, now: Duration) -> Vec<Block> {
        let mut blocks = Vec::new();
        self.end_avoiding(now);
        while blocks.len() < how_many {
            let before = blocks.len();
            if let Some(index) = self.choose(peer, now) {
                self.ask_free(peer, index, how_many, now, &mut blocks);
            } else if let Some((index, most)) = self.choose_again(peer) {
                self.ask_again(peer, index, most, how_many, &mut blocks);
            }
            if blocks.len() == before {
                break;
            }
        }
        if let Some(known) = self.peers.get_mut(&peer)
            && how_many > 0
        {
            known.is_idle = known.requests.is_empty();
        }
        blocks
    }

    /// Blocks to ask a [source](Self::join_source) for now with one request:
    /// they follow each other without a gap. They count as asked for from here
    /// on. Empty if there is nothing for it.
    ///
    /// It begins with the best piece that nobody has begun, and adds those
    /// beside it that nobody has begun either and that are wanted as much,
    /// until there are `most` bytes. When all are begun, it is one piece that
    /// the others do not go on with, that somebody slow has, or that is asked
    /// from others as well because this is the endgame.
    ///
    /// It may close requests of peers; see [`to_cancel`](Self::to_cancel).
    pub fn next_run(&mut self, source: PeerKey, most: u64, now: Duration) -> Vec<Block> {
        self.end_avoiding(now);
        let mut run = Vec::new();
        let Some(index) = self.choose(source, now) else {
            if let Some((index, times)) = self.choose_again(source) {
                let how_many = usize::try_from(most / u64::from(BLOCK_SIZE)).unwrap_or(usize::MAX);
                run = self.ask_again_in_a_row(source, index, times, how_many.max(1));
            }
            return run;
        };
        self.ask_in_a_row(source, index, now, &mut run);
        let priority = self.table.get(index).map(|piece| piece.priority);
        let size = u64::from(self.piece_length);
        let mut left = most.saturating_sub(u64::from(self.piece_size(index)));
        let mut last = index;
        // There can be a gap in one that was begun before.
        let ends = run
            .last()
            .is_some_and(|block| block.begin + block.length == self.piece_size(index));
        while ends && left >= size && self.is_like(last.checked_add(1), priority) {
            last += 1;
            left -= size;
            self.ask_in_a_row(source, last, now, &mut run);
        }
        let begins = run.first().is_some_and(|block| block.begin == 0);
        // What is before it is there already if the pieces go in order.
        if begins && self.table.mode != Mode::Sequential {
            let mut first = index;
            while left >= size && self.is_like(first.checked_sub(1), priority) {
                first -= 1;
                left -= size;
                self.ask_in_a_row(source, first, now, &mut run);
            }
            run.sort_unstable();
        }
        run
    }

    /// True if nobody has begun the piece, and it is wanted as much as this.
    fn is_like(&self, index: Option<u32>, priority: Option<Priority>) -> bool {
        index
            .and_then(|index| self.table.get(index))
            .is_some_and(|piece| {
                piece.stage == Some(Stage::Untouched) && Some(piece.priority) == priority
            })
    }

    /// Asks a source for the first free blocks of a piece that follow each
    /// other.
    fn ask_in_a_row(
        &mut self,
        source: PeerKey,
        index: u32,
        now: Duration,
        blocks: &mut Vec<Block>,
    ) {
        let all = self.piece_size(index).div_ceil(BLOCK_SIZE) as usize;
        let free = self.begun.get(&index).map_or(all, Begun::free_in_a_row);
        self.ask_free(source, index, blocks.len() + free, now, blocks);
    }

    /// Asks a source for blocks of piece `index` that others are asked for as
    /// well, but fewer than `times`.
    fn ask_again_in_a_row(
        &mut self,
        source: PeerKey,
        index: u32,
        times: usize,
        how_many: usize,
    ) -> Vec<Block> {
        let known = self.peers.get_mut(&source);
        let (Some(known), Some(begun)) = (known, self.begun.get_mut(&index)) else {
            return Vec::new();
        };
        let blocks = begun.ask_again_in_a_row(source, times, how_many);
        known.requests.extend(&blocks);
        self.restage(index);
        blocks
    }

    /// The requests that [`next`](Self::next) has closed since the last call
    /// of this method, because it gave a piece from a slow peer to another
    /// one. Send the peers a [`Cancel`](crate::peer::Message::Cancel).
    pub fn to_cancel(&mut self) -> Vec<(PeerKey, Block)> {
        let mut closed = std::mem::take(&mut self.closed);
        // A peer that has left needs none, nor one that was asked again.
        closed.retain(|(peer, block)| {
            let known = self.peers.get(peer);
            known.is_some_and(|known| !known.requests.contains(block))
        });
        closed
    }

    /// The best piece with a free block for the peer.
    fn choose(&mut self, peer: PeerKey, now: Duration) -> Option<u32> {
        if !self.peers.get(&peer)?.is_usable() {
            return None;
        }
        self.choose_own(peer)
            .or_else(|| self.choose_shared(peer))
            .or_else(|| self.take_over(peer, now))
    }

    /// A piece that comes from this peer only and is not finished.
    fn choose_own(&mut self, peer: PeerKey) -> Option<u32> {
        let known = self.peers.get(&peer)?;
        self.looked += known.own.len() as u64;
        let open = known.own.iter().copied().filter(|index| {
            self.begun.get(index).is_some_and(Begun::has_free)
                && self.table.is_wanted(*index)
                && known.may_ask(*index)
        });
        // The first of equals, which was begun first.
        open.min_by_key(|index| {
            self.table
                .get(*index)
                .map(|piece| Priority::High as u8 - piece.priority as u8)
        })
    }

    /// The first piece in the order for this peer. One on probation gets
    /// only those that nobody has begun, and so does a source.
    fn choose_shared(&mut self, peer: PeerKey) -> Option<u32> {
        let (table, looked) = (&self.table, &mut self.looked);
        let known = self.peers.get_mut(&peer)?;
        let first = if known.is_alone() {
            Stage::Untouched
        } else {
            Stage::Begun
        };
        if known.choking {
            *looked += known.allowed.len() as u64;
            let keys = known
                .allowed
                .iter()
                .filter(|index| known.pieces.get(**index) && known.may_ask(**index))
                .filter_map(|index| table.key(*index))
                .filter(|key| (first..Stage::Asked).contains(&key.stage));
            return keys.min().map(|key| key.index);
        }

        let Peer {
            pieces,
            avoid,
            walk,
            suggested,
            ..
        } = known;
        let fit = |index| match (pieces.get(index), avoid.contains_key(&index)) {
            (false, _) => Fit::Lacks,
            (true, true) => Fit::NotNow,
            (true, false) => Fit::Yes,
        };
        self.other_steps += walk.catch_up(&self.order, |index| pieces.get(index));
        let best = walk.find(&self.order, Some(Stage::Asked), looked, fit)?;
        if table.mode == Mode::Sequential {
            return Some(best.index);
        }
        *looked += suggested.len() as u64;
        let suggestion = suggested.iter().copied().find(|index| {
            fit(*index) == Fit::Yes && table.key(*index).is_some_and(|key| key.ties_with(&best))
        });
        Some(suggestion.unwrap_or(best.index))
    }

    /// The last resort before the endgame: a piece that somebody has who
    /// cannot go on with it, or who is slow. It is started over for `peer`.
    fn take_over(&mut self, peer: PeerKey, now: Duration) -> Option<u32> {
        let known = self.peers.get(&peer)?;
        let sharing = known.sharing(&self.begun);
        let (mut looked, compared) = (0, Cell::new(0));
        let mut look = |index: &u32| {
            looked += 1;
            known.pieces.get(*index) && known.may_ask(*index)
        };
        // Nobody is asked for any of it. Once it has gone from hand to hand,
        // it is left alone for a while: whoever has it may come back, and
        // would never get it done if it were started over each time.
        let is_idle = |index: &u32| {
            self.begun.get(index).is_some_and(|begun| {
                let doubt = self.doubts.get(index).filter(|doubt| doubt.is_open());
                begun.has_free()
                    && !begun.is_waiting()
                    && doubt.is_none_or(|doubt| begun.quiet(now) >= doubt.wait(peer))
            })
        };

        // From a peer that chokes us, or did not send what it was asked for.
        let is_stuck = |index: &u32| {
            let owner = self.begun.get(index).and_then(|begun| begun.owner);
            owner.is_some_and(|owner| {
                owner != peer
                    && !self
                        .peers
                        .get(&owner)
                        .is_some_and(|owner| owner.can_send(*index))
            })
        };
        let owned = self.owned.iter().copied();
        let mut found = owned
            .filter(|index| self.table.is_wanted(*index))
            .find(|index| look(index) && is_idle(index) && is_stuck(index));
        let mut start_over = true;

        // A peer on probation may not add to what others have begun, unless
        // that is open, but it may do the whole piece if none of the others
        // can. A source is no different.
        if found.is_none() && known.is_alone() {
            let may_add = |index: &u32| sharing.allows(*index, self.doubts.get(index));
            let others_can = |index: u32| {
                compared.set(compared.get() + self.reach.steps());
                self.reach.has(index, self.doubts.get(&index), false)
            };
            found = self
                .order
                .in_stage(Stage::Begun)
                .map(|key| key.index)
                .find(|index| {
                    look(index) && (may_add(index) || is_idle(index) && !others_can(*index))
                });
            start_over = found.is_some_and(|index| !may_add(&index));
        }

        // From a peer that is slow, if this one needs half the time for all of
        // it that the other needs for the rest. Peers that are about equal
        // would only take it from each other. To somebody on probation, most
        // pieces that others have begun are out of reach, so any of them may
        // be slow.
        if found.is_none() {
            let shared = known
                .is_alone()
                .then(|| [Stage::Begun, Stage::Asked].map(|stage| self.order.in_stage(stage)));
            let shared = shared.into_iter().flatten().flatten().map(|key| key.index);
            let shared = shared.filter(|index| !sharing.allows(*index, self.doubts.get(index)));
            let unknown = Doubt::default();
            let is_slow = |index: &u32| {
                let doubt = self.doubts.get(index).unwrap_or(&unknown);
                if doubt.guessed && known.best_speed == 0 {
                    // One try for each piece, or peers that never send could
                    // take turns.
                    return false;
                }
                let patience = doubt.patience();
                let needed = known.time_for(self.piece_size(*index));
                self.begun.get(index).is_some_and(|begun| {
                    let is_stalled = begun.owner.is_none() && begun.quiet(now) >= STALLED;
                    begun.owner != Some(peer)
                        && begun.age(now) >= doubt.wait(peer)
                        && (is_stalled
                            || begun.time_left(now) >= patience.max(needed.saturating_mul(2)))
                })
            };
            found = self
                .owned
                .iter()
                .copied()
                .chain(shared)
                .filter(|index| self.table.is_wanted(*index))
                .find(|index| look(index) && is_slow(index) && !known.is_asked(*index));
            if let Some(index) = found {
                self.looked += looked;
                self.other_steps += compared.get();
                let guessed = known.best_speed == 0;
                self.doubts.entry(index).or_default().guessed |= guessed;
                self.take_from_slow(index, peer, now);
                return found;
            }
        }
        self.looked += looked;
        self.other_steps += compared.get();
        if let Some(index) = found
            && start_over
        {
            self.take_from_stuck(index, peer);
        }
        found
    }

    /// In the endgame, the best piece of which a block can be asked from
    /// this peer as well, and from how many peers at most, this one included.
    /// One on probation may share only what is open.
    fn choose_again(&mut self, peer: PeerKey) -> Option<(u32, usize)> {
        if !self.is_endgame() {
            return None;
        }
        let known = self.peers.get_mut(&peer)?;
        if !known.is_usable() {
            return None;
        }
        let mut walk = std::mem::replace(&mut known.walk, Walk::new());
        if !known.choking {
            self.other_steps += walk.catch_up(&self.order, |index| known.pieces.get(index));
        }
        let (mut looked, compared) = (0, Cell::new(0));
        let found = self.find_again(peer, &mut walk, &mut looked, &compared);
        self.looked += looked;
        self.other_steps += compared.get();
        if let Some(known) = self.peers.get_mut(&peer) {
            known.walk = walk;
        }
        found
    }

    fn find_again(
        &self,
        peer: PeerKey,
        walk: &mut Walk,
        looked: &mut u64,
        compared: &Cell<u64>,
    ) -> Option<(u32, usize)> {
        let known = self.peers.get(&peer)?;
        let sharing = known.last_sharing(&self.begun);
        let most = |index: u32| self.most_asked(known, index, compared);
        let can_ask = |index: u32| {
            sharing.allows(index, self.doubts.get(&index))
                && self.begun.get(&index).is_some_and(|begun| {
                    begun.can_ask_again(peer, MOST_ASKED) && begun.can_ask_again(peer, most(index))
                })
        };
        if known.choking {
            *looked += known.allowed.len() as u64;
            let keys = known
                .allowed
                .iter()
                .filter(|index| known.pieces.get(**index) && known.may_ask(**index))
                .filter_map(|index| self.table.key(*index))
                .filter(|key| can_ask(key.index));
            return keys.min().map(|key| (key.index, most(key.index)));
        }
        let found = walk.find(&self.order, None, looked, |index| {
            if !known.pieces.get(index) {
                Fit::Lacks
            } else if known.avoid.contains_key(&index) || !can_ask(index) {
                Fit::NotNow
            } else {
                Fit::Yes
            }
        });
        found.map(|key| (key.index, most(key.index)))
    }

    /// From how many peers a block of the piece may be asked, `known`
    /// included. The last place is not for one that let a request run out, or
    /// peers that never answer could take all places again and again. One of
    /// which nobody knows yet whether it answers leaves the place to those
    /// that do, if there are any.
    fn most_asked(&self, known: &Peer, index: u32, compared: &Cell<u64>) -> usize {
        let has_better = || {
            compared.set(compared.get() + self.reach.steps());
            self.reach.has(index, self.doubts.get(&index), true)
        };
        match known.answers {
            Some(true) => MOST_ASKED,
            None if !has_better() => MOST_ASKED,
            _ => MOST_ASKED - 1,
        }
    }

    /// Asks the peer for free blocks of piece `index`, until there are
    /// `how_many` in `blocks`.
    fn ask_free(
        &mut self,
        peer: PeerKey,
        index: u32,
        how_many: usize,
        now: Duration,
        blocks: &mut Vec<Block>,
    ) {
        let size = self.piece_size(index);
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        let sharing = known.sharing(&self.begun);
        let begun = self.begun.entry(index).or_insert_with(|| {
            self.reach.begin(index, true);
            let mut begun = Begun::new(index, size, now);
            if !sharing.allows(index, self.doubts.get(&index)) {
                begun.owner = Some(peer);
                known.own.push(index);
                self.owned.insert(index);
            }
            begun
        });
        if known.probation > 0 && begun.owner.is_none() {
            let before = known.shared.replace(index);
            self.reach.share(known.place, before, known.shared);
        }
        while blocks.len() < how_many
            && let Some(block) = begun.ask_free(peer)
        {
            known.requests.insert(block);
            blocks.push(block);
        }
        self.restage(index);
    }

    /// Asks the peer for blocks of piece `index` that others are asked for,
    /// but fewer than `most`, until there are `how_many` in `blocks`.
    fn ask_again(
        &mut self,
        peer: PeerKey,
        index: u32,
        most: usize,
        how_many: usize,
        blocks: &mut Vec<Block>,
    ) {
        let known = self.peers.get_mut(&peer);
        let (Some(known), Some(begun)) = (known, self.begun.get_mut(&index)) else {
            return;
        };
        if known.probation > 0 {
            let before = known.shared.replace(index);
            self.reach.share(known.place, before, known.shared);
        }
        while blocks.len() < how_many
            && let Some(block) = begun.ask_again(peer, most)
        {
            known.requests.insert(block);
            blocks.push(block);
        }
        self.restage(index);
    }

    /// A block has arrived from the peer. Ask this before writing it: a block
    /// that is [`Unwanted`](Received::Unwanted) must not be written, because
    /// it can come from another peer than the piece is meant to.
    ///
    /// A block that is late, after its request was given up, is still taken
    /// if it is of use.
    pub fn received(&mut self, peer: PeerKey, block: Block, now: Duration) -> Received {
        let index = block.index;
        let Some(known) = self.peers.get_mut(&peer) else {
            return Received::Unwanted;
        };
        known.speed.add(u64::from(block.length), now);
        known.best_speed = known.best_speed.max(known.speed.per_second(now));
        let is_news = known.answers.replace(true) != Some(true);
        let was_open = known.requests.remove(&block);
        let is_alone = known.is_alone();
        let is_banned = known.banned;
        if is_news {
            self.tell(peer);
        }
        if is_banned || !self.is_missing(index) {
            return Received::Unwanted;
        }

        if !self.begun.contains_key(&index) {
            // Late, and the piece has been given up since.
            let doubted = self.doubts.get(&index).is_some_and(Doubt::is_from_one);
            let begun = Begun::new(index, self.piece_size(index), now);
            if is_alone || doubted || begun.place(block).is_none() {
                return Received::Unwanted;
            }
            self.begun.insert(index, begun);
            self.reach.begin(index, true);
        }
        let Some(begun) = self.begun.get_mut(&index) else {
            return Received::Unwanted;
        };
        let may_add = match begun.owner {
            Some(owner) => owner == peer,
            None => was_open || !is_alone,
        };
        let place = begun.place(block).filter(|_| may_add);
        let Some(asked) = place.and_then(|number| begun.arrive(number, peer, now)) else {
            return Received::Unwanted;
        };
        let complete = begun.is_complete();
        let cancel: Vec<PeerKey> = asked.iter().filter(|other| *other != peer).collect();
        for other in &cancel {
            if let Some(other) = self.peers.get_mut(other) {
                other.requests.remove(&block);
            }
        }
        self.restage(index);
        Received::New { complete, cancel }
    }

    /// The peer will not send a block we asked for
    /// ([`Event::Rejected`](crate::peer::Event::Rejected)).
    ///
    /// Unless it is choking us, it is not asked for a block of that piece
    /// again for 30 seconds.
    pub fn rejected(&mut self, peer: PeerKey, block: Block, now: Duration) {
        if !self.release(peer, block) {
            // It crossed our cancel.
            return;
        }
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        if known.choking {
            known.allowed.remove(&block.index);
            self.reach.allow(known.place, block.index, false);
        } else {
            self.avoid(peer, block.index, now + AVOID_FOR);
        }
    }

    /// The caller has waited long enough for a block. It can be asked
    /// elsewhere now, and the peer is not asked for a block of that piece
    /// again for 30 seconds.
    ///
    /// True if the request was open; send the peer a
    /// [`Cancel`](crate::peer::Message::Cancel) then.
    pub fn timed_out(&mut self, peer: PeerKey, block: Block, now: Duration) -> bool {
        let was_open = self.release(peer, block);
        if was_open && let Some(known) = self.peers.get_mut(&peer) {
            known.answers = Some(false);
            self.avoid(peer, block.index, now + AVOID_FOR);
        }
        was_open
    }

    /// The peer is not asked for piece `index` before the time `until`.
    fn avoid(&mut self, peer: PeerKey, index: u32, until: Duration) {
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        if let Some(before) = known.avoid.insert(index, until) {
            self.avoided.remove(&(before, peer, index));
        }
        self.avoided.insert((until, peer, index));
        self.reach.avoid(known.place, index, true);
        self.tell(peer);
    }

    /// Lets every peer be asked again for what it was not to be asked for
    /// until `now`.
    fn end_avoiding(&mut self, now: Duration) {
        while let Some(&(until, peer, index)) = self.avoided.first()
            && until <= now
        {
            self.avoided.pop_first();
            self.other_steps += 1;
            if let Some(known) = self.peers.get_mut(&peer) {
                known.avoid.remove(&index);
                self.reach.avoid(known.place, index, false);
            }
            self.tell(peer);
        }
    }

    // Pieces that are complete.

    /// Piece `index` is here and its hash is right.
    ///
    /// Returns requests for its blocks that are still open, which is only
    /// possible if the piece came from somewhere else than from peers. They
    /// are closed; send the peers a
    /// [`Cancel`](crate::peer::Message::Cancel).
    pub fn verified(&mut self, index: u32) -> Vec<(PeerKey, Block)> {
        let was_missing = self.is_missing(index);
        if !self.have.set(index) {
            return Vec::new();
        }
        if was_missing {
            self.missing -= 1;
            for peer in self.peers.values_mut() {
                peer.interesting -= u32::from(peer.pieces.get(index));
            }
        }
        self.doubts.remove(&index);

        let mut cancel = Vec::new();
        if let Some(begun) = self.forget(index) {
            cancel.extend(begun.waiting());
            for (peer, block) in &cancel {
                if let Some(peer) = self.peers.get_mut(peer) {
                    peer.requests.remove(block);
                }
            }
            // A whole good piece from one peer speaks for it.
            let senders = begun.senders();
            if begun.is_complete()
                && let (1, Some(sender)) = (senders.len(), senders.first())
                && let Some(peer) = self.peers.get_mut(sender)
                && peer.probation > 0
            {
                peer.probation -= 1;
                if peer.probation == 0 {
                    self.tell(*sender);
                    self.trust(&BTreeSet::from([*sender]));
                }
            }
        }
        self.restage(index);
        if self.table.mode != self.mode() {
            self.sort_all();
        }
        cancel
    }

    /// Piece `index` is here and its hash is wrong. All its blocks are free
    /// again.
    ///
    /// If one peer sent all of them, it is [named](Failed::bad) and nothing
    /// is asked of it any more: close the connection. If there were several,
    /// the [module](super#bad-peers) says how the bad one is found.
    pub fn failed(&mut self, index: u32) -> Failed {
        if !self.begun.get(&index).is_some_and(Begun::is_complete) {
            return Failed::default();
        }
        let senders = self.forget(index).map(|begun| begun.senders());
        let senders = senders.unwrap_or_default();
        let mut failed = Failed::default();
        if let (1, Some(bad)) = (senders.len(), senders.first()) {
            failed.bad = Some(*bad);
            self.banned.insert(*bad);
            self.release_all(*bad);
            if let Some(peer) = self.peers.get_mut(bad) {
                peer.banned = true;
            }
            self.tell(*bad);
            self.clear_others(*bad);
        } else if senders.is_disjoint(&self.banned) {
            for sender in &senders {
                if let Some(peer) = self.peers.get_mut(sender) {
                    peer.failures += 1;
                    peer.probation = peer.failures;
                    peer.walk.restart(true);
                }
                self.tell(*sender);
            }
            self.doubts.entry(index).or_default().failed += 1;
            failed.suspects = senders.iter().copied().collect();
            self.suspicions.push(Suspicion { index, senders });
        }
        // Otherwise a peer that is known to be bad had a part in it, which is
        // reason enough.
        self.restage(index);
        failed
    }

    /// Peer `bad` has been named. Whatever failed with a block from it
    /// speaks no longer against the other senders, nor against the piece.
    fn clear_others(&mut self, bad: PeerKey) {
        let is_explained = |suspicion: &mut Suspicion| suspicion.senders.contains(&bad);
        let explained: Vec<_> = self.suspicions.extract_if(.., is_explained).collect();
        let mut trusted = BTreeSet::new();
        for Suspicion { index, senders } in explained {
            if let Some(doubt) = self.doubts.get_mut(&index) {
                doubt.failed = doubt.failed.saturating_sub(1);
            }
            for sender in senders {
                if let Some(peer) = self.peers.get_mut(&sender) {
                    peer.failures = peer.failures.saturating_sub(1);
                    if peer.probation == 1 {
                        trusted.insert(sender);
                    }
                    peer.probation = peer.probation.saturating_sub(1);
                }
                self.tell(sender);
            }
        }
        self.trust(&trusted);
    }

    /// The peers have come to the end of their probation: they may add to
    /// what others have begun, and others to what they have.
    fn trust(&mut self, peers: &BTreeSet<PeerKey>) {
        for peer in peers {
            if let Some(peer) = self.peers.get_mut(peer) {
                peer.walk.restart(peer.is_alone());
            }
        }
        let doubts = &self.doubts;
        let is_open = |index: &u32| !doubts.get(index).is_some_and(Doubt::is_from_one);
        let owned: Vec<u32> = self.owned.iter().copied().filter(is_open).collect();
        for index in owned {
            let Some(begun) = self.begun.get_mut(&index) else {
                continue;
            };
            let Some(owner) = begun.owner.and_then(|owner| self.peers.get_mut(&owner)) else {
                continue;
            };
            if !owner.is_alone() {
                begun.owner = None;
                owner.own.retain(|own| *own != index);
                self.owned.remove(&index);
                self.restage(index);
            }
        }
    }

    // Questions.

    /// The pieces we have, as far as this picker was told.
    pub fn pieces(&self) -> &Bitfield {
        &self.have
    }

    /// How many wanted pieces we do not have.
    pub fn missing(&self) -> u32 {
        self.missing
    }

    /// True if we have every wanted piece.
    pub fn is_complete(&self) -> bool {
        self.missing == 0
    }

    /// True if every block that is wanted and not here is asked for, so that
    /// peers are asked for blocks that others are asked for as well.
    ///
    /// Pieces that are to come from [one peer only](super#bad-peers) do not
    /// count, because nobody else could be asked for their free blocks.
    pub fn is_endgame(&self) -> bool {
        self.missing > 0 && !self.order.has_free()
    }

    /// True if the peer has a piece that we want and do not have, which is
    /// what [`Interested`](crate::peer::Message::Interested) tells it.
    pub fn is_interesting(&self, peer: PeerKey) -> bool {
        let known = self.peers.get(&peer);
        known.is_some_and(|known| known.interesting > 0 && !known.banned)
    }

    /// True if the peer is asked for the block.
    pub fn is_requested(&self, peer: PeerKey, block: Block) -> bool {
        let known = self.peers.get(&peer);
        known.is_some_and(|known| known.requests.contains(&block))
    }

    /// True if a peer could send something that the [source](Self::join_source)
    /// is to send, and there was nothing to ask that peer for when it was last
    /// [looked for](Self::next).
    pub fn keeps_from_peer(&self, source: PeerKey) -> bool {
        let Some(known) = self.peers.get(&source) else {
            return false;
        };
        let mut idle = self.peers.values().filter(|peer| peer.is_idle).peekable();
        if idle.peek().is_none() {
            return false;
        }
        let own = known.own.iter().copied();
        let held: BTreeSet<u32> = own
            .chain(known.requests.iter().map(|block| block.index))
            .filter(|index| self.begun.get(index).is_some_and(|b| !b.is_complete()))
            .collect();
        idle.any(|peer| held.iter().any(|index| peer.can_send(*index)))
    }

    /// The open requests at the peer, in the order of the torrent.
    pub fn requested(&self, peer: PeerKey) -> impl ExactSizeIterator<Item = Block> {
        let known = self.peers.get(&peer);
        known
            .map(|known| known.requests.iter())
            .unwrap_or_default()
            .copied()
    }

    /// How many of the peers have piece `index`.
    pub fn holders(&self, index: u32) -> u32 {
        self.table
            .get(index)
            .map_or(0, |piece| piece.holders + self.seeds)
    }

    /// How many pieces all calls of [`next`](Self::next) have looked at so
    /// far. For watching what they cost.
    pub fn looked_at(&self) -> u64 {
        self.looked
    }

    /// Everything that all calls of [`next`](Self::next) have gone through so
    /// far, one by one: the pieces [looked at](Self::looked_at), the changes
    /// among them since the peer was asked last, and the other peers, of which
    /// it takes 512 at a time. For watching what they cost.
    pub fn steps(&self) -> u64 {
        self.looked + self.other_steps
    }

    // Keeping the parts in step.

    fn piece_count(&self) -> u32 {
        self.have.pieces()
    }

    fn piece_size(&self, index: u32) -> u32 {
        if index + 1 == self.piece_count() {
            self.last_piece
        } else {
            self.piece_length
        }
    }

    /// True if the piece is wanted and we do not have it.
    fn is_missing(&self, index: u32) -> bool {
        self.table.is_wanted(index) && !self.have.get(index)
    }

    fn count_interesting(&self, pieces: &Bitfield) -> u32 {
        pieces
            .iter()
            .filter(|index| self.is_missing(*index))
            .count() as u32
    }

    fn mode(&self) -> Mode {
        if self.sequential {
            Mode::Sequential
        } else if self.have.count() < RANDOM_FIRST {
            Mode::Random
        } else {
            Mode::RarestFirst
        }
    }

    /// Where the piece belongs in the order.
    fn stage(&self, index: u32) -> Option<Stage> {
        if !self.is_missing(index) {
            return None;
        }
        match self.begun.get(&index) {
            None => Some(Stage::Untouched),
            // Only its owner is asked for it, who finds it in `Peer::own`.
            Some(begun) if begun.owner.is_some() => None,
            Some(begun) if begun.has_free() => Some(Stage::Begun),
            Some(begun) if begun.is_extendable() => Some(Stage::Asked),
            Some(_) => None,
        }
    }

    /// Puts the piece where it belongs after its blocks have changed.
    fn restage(&mut self, index: u32) {
        let stage = self.stage(index);
        self.refile(index, |piece| piece.stage = stage);
    }

    /// Changes a piece and moves it to its new place in the order.
    fn refile(&mut self, index: u32, change: impl FnOnce(&mut Piece)) {
        let before = self.table.key(index);
        if let Some(piece) = self.table.pieces.get_mut(index as usize) {
            change(piece);
        }
        let after = self.table.key(index);
        if before == after {
            return;
        }
        if let Some(before) = &before {
            self.order.remove(before);
        }
        if let Some(after) = after {
            self.order.insert(after);
        }
    }

    /// Tells `reach` what the peer may be asked for now.
    fn tell(&mut self, peer: PeerKey) {
        if let Some(known) = self.peers.get(&peer) {
            self.reach.stand(known.place, known.standing());
        }
    }

    /// Takes the peer out of `reach`, and what it was not to be asked for out
    /// of `avoided`.
    fn forget_place(&mut self, peer: PeerKey, gone: &Peer) {
        let place = gone.place;
        self.reach.hold(place, &gone.pieces, gone.is_seed, false);
        for index in &gone.allowed {
            self.reach.allow(place, *index, false);
        }
        for (index, until) in &gone.avoid {
            self.avoided.remove(&(*until, peer, *index));
            self.reach.avoid(place, *index, false);
        }
        self.reach.share(place, gone.shared, None);
        self.reach.leave(place);
    }

    /// Makes the whole order anew.
    fn sort_all(&mut self) {
        self.table.mode = self.mode();
        let table = &self.table;
        let keys = (0..self.have.pieces()).filter_map(|index| table.key(index));
        self.order.replace(keys);
    }

    fn count_holder(&mut self, pieces: &Bitfield, joined: bool) {
        if pieces.is_all() {
            self.seeds += 1;
        } else {
            self.change_holders(pieces, joined);
        }
    }

    fn uncount_holder(&mut self, pieces: &Bitfield, is_seed: bool) {
        if is_seed {
            self.seeds -= 1;
        } else {
            self.change_holders(pieces, false);
        }
    }

    /// Counts one holder more, or less, for each of `pieces`.
    fn change_holders(&mut self, pieces: &Bitfield, more: bool) {
        let change = |piece: &mut Piece| {
            piece.holders = if more {
                piece.holders + 1
            } else {
                piece.holders.saturating_sub(1)
            };
        };
        // To sort everything once costs less than to move many pieces.
        let many = pieces.count() > self.piece_count() / 8;
        if self.table.mode == Mode::RarestFirst && !many {
            for index in pieces.iter() {
                self.refile(index, change);
            }
            return;
        }
        for index in pieces.iter() {
            if let Some(piece) = self.table.pieces.get_mut(index as usize) {
                change(piece);
            }
        }
        if self.table.mode == Mode::RarestFirst {
            self.sort_all();
        }
    }

    /// Closes a request. False if it was not open.
    fn release(&mut self, peer: PeerKey, block: Block) -> bool {
        let known = self.peers.get_mut(&peer);
        if !known.is_some_and(|known| known.requests.remove(&block)) {
            return false;
        }
        if let Some(begun) = self.begun.get_mut(&block.index) {
            if let Some(number) = begun.place(block) {
                begun.release(number, peer);
            }
            if begun.is_untouched() {
                self.forget(block.index);
            }
        }
        self.restage(block.index);
        true
    }

    /// Closes all requests of a peer and gives up the pieces that were to
    /// come from it alone.
    fn release_all(&mut self, peer: PeerKey) {
        let Some(known) = self.peers.get(&peer) else {
            return;
        };
        let requests: Vec<Block> = known.requests.iter().copied().collect();
        for block in requests {
            self.release(peer, block);
        }
        let own = self.peers.get(&peer).map(|known| known.own.clone());
        for index in own.unwrap_or_default() {
            // One that is complete is being checked, and that goes on.
            if !self.begun.get(&index).is_some_and(Begun::is_complete) {
                self.pass_on(index);
            }
        }
    }

    /// Drops what there is of a begun piece because the peer it was to come
    /// from is gone.
    fn pass_on(&mut self, index: u32) {
        self.forget(index);
        self.doubts.entry(index).or_default().pass();
        self.restage(index);
    }

    /// Drops what there is of a begun piece because nobody who may go on with
    /// it can.
    fn take_from_stuck(&mut self, index: u32, by: PeerKey) {
        let owner = self.forget(index).and_then(|begun| begun.owner);
        let doubt = self.doubts.entry(index).or_default();
        if doubt.is_open() {
            doubt.take(owner, by);
        } else {
            doubt.pass();
        }
        self.restage(index);
    }

    /// Drops what there is of a begun piece because somebody else is faster,
    /// and closes the requests for it.
    fn take_from_slow(&mut self, index: u32, by: PeerKey, now: Duration) {
        if let Some(begun) = self.forget(index) {
            self.doubts.entry(index).or_default().take(begun.owner, by);
            for (peer, block) in begun.waiting() {
                if let Some(known) = self.peers.get_mut(&peer) {
                    known.requests.remove(&block);
                    // It is no longer taken to be as fast as it once was, or
                    // it would get the piece back.
                    known.best_speed = known.speed.per_second(now).max(1);
                    self.closed.push((peer, block));
                }
            }
        }
        self.restage(index);
    }

    /// Takes a piece out of those that are begun.
    fn forget(&mut self, index: u32) -> Option<Begun> {
        let begun = self.begun.remove(&index)?;
        self.reach.begin(index, false);
        if let Some(owner) = begun.owner {
            self.owned.remove(&index);
            if let Some(owner) = self.peers.get_mut(&owner) {
                owner.own.retain(|own| *own != index);
            }
        }
        Some(begun)
    }
}

/// What [`Picker::received`] says about a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// It is of no use: it is here already, nobody wants it, or the piece is
    /// to come from another peer. Throw it away.
    Unwanted,
    /// It is new.
    New {
        /// It was the last one of its piece. Check the hash and call
        /// [`Picker::verified`] or [`Picker::failed`].
        complete: bool,
        /// Peers that were asked for the same block, which happens only in
        /// the endgame. Their requests are closed; send each a
        /// [`Cancel`](crate::peer::Message::Cancel) for it.
        cancel: Vec<PeerKey>,
    },
}

/// What [`Picker::failed`] says about the peers a bad piece came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Failed {
    /// The peer that sent the whole piece. It is broken or hostile. It is
    /// named again for each other piece it had sent by then.
    pub bad: Option<PeerKey>,
    /// The peers that sent the piece together. Most of them are probably
    /// good. They get whole pieces to themselves until that is settled, and
    /// nothing has to be done about them.
    pub suspects: Vec<PeerKey>,
}

/// Why a [`Picker`] cannot do as asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PickerError {
    /// The numbers of the peer protocol have 32 bits, and there are more
    /// pieces than that or a piece has more bytes.
    TooLarge {
        /// How many pieces there are.
        pieces: usize,
        /// How many bytes a piece has.
        piece_length: u64,
    },
    /// Not one priority for each file.
    FileCount {
        /// How many files there are.
        expected: usize,
        /// How many priorities there were.
        actual: usize,
    },
}

impl fmt::Display for PickerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge {
                pieces,
                piece_length,
            } => write!(
                f,
                "{pieces} pieces of {piece_length} bytes are more than peers can ask for"
            ),
            Self::FileCount { expected, actual } => {
                write!(f, "{actual} priorities for {expected} files")
            }
        }
    }
}

impl std::error::Error for PickerError {}

#[cfg(test)]
mod tests {
    use super::super::random::Random;
    use super::*;
    use crate::bencode::Item;

    const PIECES: u32 = 24;

    fn picker(seed: u64) -> Picker {
        let piece = i64::from(2 * BLOCK_SIZE);
        let info = Item::dict([
            ("length", Item::from(i64::from(PIECES) * piece)),
            ("name", Item::from("test")),
            ("piece length", Item::from(piece)),
            ("pieces", Item::from(vec![0; PIECES as usize * 20])),
        ]);
        let info = Info::from_bytes(&info.encode()).expect("a torrent");
        Picker::new(&info, &Bitfield::none(PIECES), seed).expect("a picker")
    }

    impl Picker {
        /// What [`Reach::has`] is to say about a piece that is begun, found by
        /// going through the peers.
        fn has_peer_for(&self, index: u32, answering: bool) -> bool {
            self.peers.values().any(|peer| {
                let sharing = peer.sharing(&self.begun);
                peer.can_send(index)
                    && sharing.allows(index, self.doubts.get(&index))
                    && (peer.answers == Some(true) || !answering)
            })
        }

        /// What the walk of a peer is to find in a stage before `end`, by
        /// going through the order.
        fn first_for(&self, peer: &Peer, end: Option<Stage>) -> Option<u32> {
            let from = if peer.is_alone() {
                Stage::Untouched
            } else {
                Stage::Begun
            };
            let stages = [Stage::Begun, Stage::Untouched, Stage::Asked];
            let stages = stages
                .into_iter()
                .filter(|stage| *stage >= from && end.is_none_or(|end| *stage < end));
            let mut keys = stages.flat_map(|stage| self.order.in_stage(stage));
            keys.find(|key| peer.pieces.get(key.index) && !peer.avoid.contains_key(&key.index))
                .map(|key| key.index)
        }

        /// Compares all that is kept, and what is chosen for `peer`.
        fn check(&mut self, peer: PeerKey) {
            for index in self.begun.keys() {
                for answering in [false, true] {
                    let doubt = self.doubts.get(index);
                    let answer = self.reach.has(*index, doubt, answering);
                    assert_eq!(answer, self.has_peer_for(*index, answering), "{index}");
                }
            }
            for peer in self.peers.values() {
                let mut walk = peer.walk.clone();
                walk.catch_up(&self.order, |index| peer.pieces.get(index));
                let found = walk.find(&self.order, None, &mut 0, |index| {
                    if !peer.pieces.get(index) {
                        Fit::Lacks
                    } else if peer.avoid.contains_key(&index) {
                        Fit::NotNow
                    } else {
                        Fit::Yes
                    }
                });
                assert_eq!(found.map(|key| key.index), self.first_for(peer, None));
            }
            // The others have to catch up with more than one change.
            if let Some(known) = self.peers.get(&peer)
                && !known.choking
            {
                let first = self.first_for(known, Some(Stage::Asked));
                assert_eq!(self.choose_shared(peer), first);
            }
        }
    }

    fn some_pieces(random: &mut Random) -> Bitfield {
        let part = random.below(6);
        let mut pieces = Bitfield::none(PIECES);
        for index in 0..PIECES {
            if random.below(4) < part {
                pieces.set(index);
            }
        }
        pieces
    }

    /// Something that happens to a peer, or that it does.
    fn event(picker: &mut Picker, peer: PeerKey, random: &mut Random, now: Duration) {
        let open: Vec<Block> = picker.requested(peer).collect();
        let index = random.below(u64::from(PIECES)) as u32;
        let count = open.len() as u64;
        let block = open.get(random.below(count) as usize).copied();
        match random.below(24) {
            0..=6 => {
                let how_many = 1 + random.below(6) as usize;
                picker.next(peer, how_many, now);
            }
            7..=14 => {
                let sent = match random.below(5) {
                    0 | 1 => open,
                    // A late one, or one that it was never asked for.
                    2 => vec![Block {
                        index,
                        begin: random.below(2) as u32 * BLOCK_SIZE,
                        length: BLOCK_SIZE,
                    }],
                    _ => Vec::new(),
                };
                for block in sent.into_iter().chain(block) {
                    let received = picker.received(peer, block, now);
                    if !matches!(received, Received::New { complete: true, .. }) {
                        continue;
                    }
                    // Every fourth piece is bad, and all pieces of some peers.
                    if random.below(4) == 0 || peer.0.is_multiple_of(5) {
                        picker.failed(block.index);
                    } else {
                        picker.verified(block.index);
                    }
                }
            }
            15 => {
                picker.choked(peer, if random.below(3) == 0 { &[] } else { &open });
            }
            16 | 17 => picker.unchoked(peer),
            18 => {
                if let Some(block) = block {
                    picker.timed_out(peer, block, now);
                }
            }
            19 => {
                if let Some(block) = block {
                    picker.rejected(peer, block, now);
                }
            }
            20 => picker.allowed_fast(peer, index),
            21 => picker.have(peer, index),
            22 => {
                if random.below(4) == 0 {
                    let pieces = some_pieces(random);
                    picker.set_pieces(peer, pieces);
                } else {
                    picker.set_sequential(random.below(2) == 0);
                }
            }
            _ => picker.leave(peer),
        }
    }

    #[test]
    fn what_is_kept_says_what_going_through_everything_says() {
        let few = (0..400).map(|seed| (seed, 3));
        let more = (0..50).flat_map(|seed| [8, 80].map(|peers| (seed, peers)));
        for (seed, peers) in few.chain(more) {
            let mut random = Random::new(seed);
            let mut picker = picker(seed);
            for index in 0..PIECES / (1 + seed as u32 % 2) {
                // These have gone from hand to hand.
                let doubt = picker.doubts.entry(index).or_default();
                (0..3).for_each(|_| doubt.pass());
            }
            let mut now = Duration::from_secs(1);
            for _ in 0..400 {
                let peer = PeerKey(random.below(peers));
                if picker.peers.contains_key(&peer) {
                    event(&mut picker, peer, &mut random, now);
                } else {
                    // Some of them were named in an earlier life.
                    let pieces = some_pieces(&mut random);
                    picker.join(peer, pieces);
                    picker.unchoked(peer);
                }
                now += Duration::from_millis(random.below(1000));
                picker.check(peer);
            }
            for peer in picker.peers.keys().copied().collect::<Vec<_>>() {
                picker.leave(peer);
            }
            assert!(picker.avoided.is_empty() && picker.reach.is_empty());
        }
    }
}
