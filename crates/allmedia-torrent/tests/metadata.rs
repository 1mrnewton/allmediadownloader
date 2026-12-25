//! Fetching a torrent's details from swarms of peers without sockets: honest
//! ones, slow ones, and ones that lie about everything a peer can lie about.
//!
//! Every order of events comes from a seed, so a failure can be run again.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use allmedia_torrent::bencode::Item;
use allmedia_torrent::metadata::{Action, Fault, Fetch, Serve};
use allmedia_torrent::peer::{ExtendedHandshake, MetadataMessage};
use allmedia_torrent::{Info, InfoHash};
use common::Random;

type Peer = u64;

const PIECE: usize = MetadataMessage::PIECE_SIZE as usize;

/// The raw info dictionary of a torrent with this many pieces.
fn info(pieces: usize, seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    let hashes: Vec<u8> = (0..pieces * 20).map(|_| random.byte()).collect();
    Item::dict([
        ("length", Item::from(pieces as i64 * 262_144)),
        ("name", Item::from("a disk image.iso")),
        ("piece length", Item::from(262_144)),
        ("pieces", Item::from(hashes)),
    ])
    .encode()
}

/// How a peer behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Sends what it is asked for, sooner or later.
    Honest,
    /// Rejects some requests, forgets some, and is sometimes too late.
    Moody,
    /// Never answers.
    Silent,
    /// Rejects everything.
    Refuses,
    /// Sends one false piece out of this many, and never none.
    Liar(usize),
    /// Claims this size, and sends pieces that fit it.
    WrongSize(u32),
}

struct Member {
    kind: Kind,
    /// When the connection ends.
    leaves: Option<Duration>,
    requests: u32,
    /// The pieces it has sent falsely.
    lied: BTreeSet<u32>,
}

enum Answer {
    Piece(u32),
    Reject(u32),
}

/// What came of a search.
struct Outcome {
    info: Option<Info>,
    faults: BTreeMap<Peer, Fault>,
    requests: u32,
    time: Duration,
}

struct Swarm {
    raw: Vec<u8>,
    fetch: Fetch<Peer>,
    members: BTreeMap<Peer, Member>,
    /// Answers on their way, and when they arrive.
    answers: Vec<(Duration, Peer, Answer)>,
    /// Peers that come later.
    arrivals: Vec<(Duration, Peer, Member)>,
    random: Random,
}

impl Swarm {
    fn new(raw: &[u8], seed: u64) -> Self {
        Self {
            raw: raw.to_vec(),
            fetch: Fetch::new(InfoHash::of(raw)),
            members: BTreeMap::new(),
            answers: Vec::new(),
            arrivals: Vec::new(),
            random: Random::new(seed),
        }
    }

    fn add(&mut self, at: Duration, kind: Kind, leaves: Option<Duration>) -> Peer {
        let peer = self.arrivals.len() as Peer;
        let member = Member {
            kind,
            leaves,
            requests: 0,
            lied: BTreeSet::new(),
        };
        self.arrivals.push((at, peer, member));
        peer
    }

    fn ask(&mut self, now: Duration, peer: Peer, piece: u32) {
        let member = self.members.get_mut(&peer).expect("it is connected");
        member.requests += 1;
        let random = &mut self.random;
        let soon = Duration::from_millis(20 + random.below(3_000) as u64);
        let (after, answer) = match member.kind {
            Kind::Silent => return,
            Kind::Refuses => (soon, Answer::Reject(piece)),
            Kind::Moody => match random.below(6) {
                0 => (soon, Answer::Reject(piece)),
                1 => return,
                2 => (soon + Duration::from_secs(11), Answer::Piece(piece)),
                _ => (soon, Answer::Piece(piece)),
            },
            _ => (soon, Answer::Piece(piece)),
        };
        self.answers.push((now + after, peer, answer));
    }

    fn deliver(&mut self, now: Duration, peer: Peer, answer: Answer) {
        let Some(member) = self.members.get_mut(&peer) else {
            return;
        };
        let piece = match answer {
            Answer::Reject(piece) => return self.fetch.rejected(peer, piece, now),
            Answer::Piece(piece) => piece,
        };
        let start = piece as usize * PIECE;
        let size = match member.kind {
            Kind::WrongSize(size) => size as usize,
            _ => self.raw.len(),
        };
        let end = size.min(start + PIECE);
        let there = |at: usize| at.min(self.raw.len());
        let mut data = self.raw[there(start)..there(end)].to_vec();
        data.resize(end - start, b'x');
        if let Kind::Liar(one_in) = member.kind
            && (member.lied.is_empty() || self.random.one_in(one_in))
        {
            let at = self.random.below(data.len());
            data[at] ^= 1;
            member.lied.insert(piece);
        }
        let total = (!self.random.one_in(10)).then_some(size as u32);
        self.fetch.piece(peer, piece, total, &data);
    }

    /// Runs until the search is over or nothing more will happen.
    fn run(mut self) -> (Outcome, BTreeMap<Peer, Member>) {
        let mut now = Duration::ZERO;
        let mut outcome = Outcome {
            info: None,
            faults: BTreeMap::new(),
            requests: 0,
            time: now,
        };
        let mut gone = BTreeMap::new();
        loop {
            while let Some(action) = self.fetch.poll(now) {
                assert!(outcome.info.is_none(), "nothing comes after the end");
                match action {
                    Action::Ask { peer, piece } => {
                        assert!(!outcome.faults.contains_key(&peer), "asked after a fault");
                        outcome.requests += 1;
                        self.ask(now, peer, piece);
                    }
                    Action::Fault { peer, fault } => {
                        assert_eq!(outcome.faults.insert(peer, fault), None, "named twice");
                    }
                    Action::Done(info) => outcome.info = Some(*info),
                    Action::Unusable(error) => panic!("{error}"),
                }
            }
            assert!(self.fetch.memory() <= Fetch::<Peer>::MAX_MEMORY);
            outcome.time = now;
            if self.fetch.is_finished() {
                break;
            }
            let answers = self.answers.iter().map(|(at, ..)| *at);
            let arrivals = self.arrivals.iter().map(|(at, ..)| *at);
            let leaves = self.members.values().filter_map(|member| member.leaves);
            let next = answers.chain(arrivals).chain(leaves);
            let Some(next) = next.chain(self.fetch.deadline()).min() else {
                assert!(self.fetch.needs_peers(), "it waits for nothing");
                break;
            };
            now = now.max(next);
            for at in (0..self.arrivals.len()).rev() {
                if self.arrivals[at].0 <= now {
                    let (_, peer, member) = self.arrivals.swap_remove(at);
                    let size = match member.kind {
                        Kind::WrongSize(size) => size,
                        _ => self.raw.len() as u32,
                    };
                    self.members.insert(peer, member);
                    self.fetch.arrived(peer, size);
                }
            }
            for at in (0..self.answers.len()).rev() {
                if self.answers[at].0 <= now {
                    let (_, peer, answer) = self.answers.swap_remove(at);
                    self.deliver(now, peer, answer);
                }
            }
            let leaving = self.members.iter();
            let leaving: Vec<Peer> = leaving
                .filter(|(_, member)| member.leaves.is_some_and(|at| at <= now))
                .map(|(peer, _)| *peer)
                .collect();
            for peer in leaving {
                self.fetch.left(peer);
                gone.extend(self.members.remove_entry(&peer));
            }
        }
        gone.append(&mut self.members);
        (outcome, gone)
    }
}

fn seconds(random: &mut Random, below: usize) -> Duration {
    Duration::from_millis(random.below(below * 1000) as u64)
}

/// 400 KiB, as for a torrent of 5 GiB, from peers that answer in any order,
/// reject, forget, are late and leave.
#[test]
fn the_details_are_put_together_whatever_honest_peers_do() {
    let raw = info(20_000, 1);
    assert_eq!(raw.len().div_ceil(PIECE), 25);
    // SHA-1 is slow in a test build, so the seeds share the processors.
    std::thread::scope(|scope| {
        for part in 0..8 {
            let raw = &raw;
            scope.spawn(move || {
                (0..1000)
                    .skip(part)
                    .step_by(8)
                    .for_each(|seed| honest(raw, seed))
            });
        }
    });
}

fn honest(raw: &[u8], seed: u64) {
    let mut random = Random::new(seed);
    let mut swarm = Swarm::new(raw, seed);
    for _ in 0..1 + random.below(8) {
        let kind = *random.pick(&[Kind::Moody, Kind::Moody, Kind::Silent, Kind::Refuses]);
        let at = seconds(&mut random, 20);
        let leaves = random.one_in(2).then(|| at + seconds(&mut random, 40));
        swarm.add(at, kind, leaves);
    }
    // One that stays, or there might be nobody to get it from.
    let at = seconds(&mut random, 60);
    swarm.add(at, Kind::Honest, None);
    let (outcome, _) = swarm.run();
    let found = outcome.info.unwrap_or_else(|| panic!("seed {seed}"));
    assert_eq!(found.as_bytes(), raw, "seed {seed}");
    assert_eq!(outcome.faults, BTreeMap::new(), "seed {seed}");
    assert!(outcome.time < Duration::from_secs(120), "seed {seed}");
}

#[test]
fn liars_are_named_and_the_honest_never() {
    // Seven pieces: enough for any mixture, and SHA-1 is slow in a test build.
    let raw = info(5_000, 2);
    let (mut lies, mut left_before) = (0, 0);
    for seed in 0..1000 {
        let mut random = Random::new(seed);
        let mut swarm = Swarm::new(&raw, seed);
        for _ in 0..1 + random.below(4) {
            let kind = match random.below(4) {
                0 => Kind::WrongSize(1 + random.below(200_000) as u32),
                _ => Kind::Liar(1 + random.below(30)),
            };
            let at = seconds(&mut random, 5);
            let leaves = random.one_in(4).then(|| at + seconds(&mut random, 10));
            swarm.add(at, kind, leaves);
        }
        for _ in 0..random.below(4) {
            let at = seconds(&mut random, 5);
            let kind = *random.pick(&[Kind::Honest, Kind::Moody]);
            swarm.add(at, kind, None);
        }
        let at = seconds(&mut random, 5);
        swarm.add(at, Kind::Honest, None);
        let (outcome, members) = swarm.run();
        let found = outcome.info.unwrap_or_else(|| panic!("seed {seed}"));
        assert_eq!(found.as_bytes(), raw, "seed {seed}");
        for (peer, member) in members {
            let fault = outcome.faults.get(&peer);
            let stayed = member.leaves.is_none();
            match member.kind {
                Kind::Liar(_) if stayed && !member.lied.is_empty() => {
                    assert_eq!(fault, Some(&Fault::WrongData), "seed {seed}, peer {peer}");
                    lies += 1;
                }
                Kind::Liar(_) => {
                    left_before += usize::from(fault.is_some());
                }
                Kind::WrongSize(size) => {
                    // It may have sent everything it claimed to have.
                    let allowed = [Fault::WrongSize, Fault::WrongData];
                    let named = fault.is_some_and(|fault| allowed.contains(fault));
                    assert!(
                        named || !stayed || size as usize == raw.len(),
                        "seed {seed}"
                    );
                }
                _ => assert_eq!(fault, None, "seed {seed}, peer {peer}"),
            }
        }
    }
    assert!(lies > 500 && left_before > 20, "{lies} {left_before}");
}

#[test]
fn a_search_among_liars_ends() {
    let raw = info(5_000, 3);
    let mut ended = 0;
    for seed in 0..500 {
        let mut random = Random::new(seed);
        let mut swarm = Swarm::new(&raw, seed);
        let mut most = 0;
        // With a few false pieces each, they can have the right ones between
        // them.
        let one_in = *random.pick(&[1, 1, 30]);
        for _ in 0..1 + random.below(8) {
            let mut size = raw.len() as u32;
            let kind = match random.below(5) {
                0 => Kind::Silent,
                1 => Kind::Refuses,
                2 => {
                    size = 1 + random.below(400_000) as u32;
                    Kind::WrongSize(size)
                }
                _ => Kind::Liar(one_in),
            };
            most += 4 * size.div_ceil(PIECE as u32) + 16;
            let at = seconds(&mut random, 100);
            let leaves = random.one_in(4).then(|| at + seconds(&mut random, 100));
            swarm.add(at, kind, leaves);
        }
        // `run` returns only when no event is left and no time to wait for.
        let (outcome, members) = swarm.run();
        if let Some(info) = outcome.info {
            assert!(one_in > 1 && info.as_bytes() == raw, "seed {seed}");
            continue;
        }
        ended += 1;
        assert!(outcome.requests <= most, "seed {seed}");
        assert!(outcome.time < Duration::from_secs(1200), "seed {seed}");
        for (peer, member) in members {
            if matches!(member.kind, Kind::Liar(_) | Kind::WrongSize(_)) && member.leaves.is_none()
            {
                let fault = outcome.faults.get(&peer);
                assert_eq!(fault, Some(&Fault::WrongData), "seed {seed}, peer {peer}");
            }
        }
    }
    assert!(ended > 450, "{ended}");
}

/// Everything a peer sent alone is wrong, so there is no doubt.
#[test]
fn a_liar_with_nobody_beside_it_is_named_at_once() {
    let raw = info(2_000, 4);
    let mut swarm = Swarm::new(&raw, 0);
    let liar = swarm.add(Duration::ZERO, Kind::Liar(1), None);
    let (outcome, members) = swarm.run();
    assert_eq!(outcome.info, None);
    assert_eq!(outcome.faults, [(liar, Fault::WrongData)].into());
    // No piece was asked for twice.
    assert_eq!(members[&liar].requests as usize, raw.len().div_ceil(PIECE));
}

/// Asks until there is nothing more to ask. Findings go into `faults`.
fn asked(
    fetch: &mut Fetch<Peer>,
    now: Duration,
    faults: &mut Vec<(Peer, Fault)>,
) -> Vec<(Peer, u32)> {
    let mut asked = Vec::new();
    while let Some(action) = fetch.poll(now) {
        match action {
            Action::Ask { peer, piece } => asked.push((peer, piece)),
            Action::Fault { peer, fault } => faults.push((peer, fault)),
            other => panic!("{other:?}"),
        }
    }
    asked
}

#[test]
fn a_size_of_4_gib_is_refused_before_anything_is_asked() {
    // What does not fit in 32 bits does not even get past the handshake.
    let handshake = b"d1:md11:ut_metadatai1ee13:metadata_sizei4294967296ee";
    let handshake = ExtendedHandshake::from_bytes(handshake).unwrap();
    assert_eq!(handshake.metadata_size, None);

    let mut fetch = Fetch::new(InfoHash::of(b""));
    let most = Fetch::<Peer>::MAX_SIZE;
    for (peer, size) in [(1, u32::MAX), (2, most + 1), (3, 0)] {
        let mut faults = Vec::new();
        fetch.arrived(peer, size);
        // It cannot get out of this by asking again, or with a piece.
        fetch.arrived(peer, 5);
        fetch.piece(peer, 0, None, b"hello");
        assert_eq!(asked(&mut fetch, Duration::ZERO, &mut faults), []);
        assert_eq!(faults, [(peer, Fault::Size(size))]);
        assert_eq!(fetch.memory(), 0);
        assert!(fetch.needs_peers());
    }
    // The largest size that is allowed costs nothing until pieces come.
    let mut faults = Vec::new();
    fetch.arrived(4, most);
    assert_eq!(asked(&mut fetch, Duration::ZERO, &mut faults).len(), 4);
    assert_eq!((fetch.memory(), faults.len()), (0, 0));
    fetch.piece(4, 0, None, &[1; PIECE]);
    assert_eq!(fetch.memory(), PIECE);
}

#[test]
fn a_size_that_changes_is_refused_with_all_that_came_before() {
    let raw = info(2_000, 5);
    let size = raw.len() as u32;
    let changed = |after| Fault::SizeChanged {
        before: size,
        after,
    };
    // In a second handshake, or with a piece.
    for in_handshake in [true, false] {
        let mut fetch = Fetch::new(InfoHash::of(&raw));
        let mut faults = Vec::new();
        fetch.arrived(1, size);
        assert_eq!(asked(&mut fetch, Duration::ZERO, &mut faults).len(), 3);
        fetch.piece(1, 0, Some(size), &raw[..PIECE]);
        assert_eq!(fetch.memory(), PIECE);
        if in_handshake {
            fetch.arrived(1, u32::MAX);
        } else {
            fetch.piece(1, 1, Some(u32::MAX), &raw[PIECE..2 * PIECE]);
        }
        assert_eq!(fetch.memory(), 0);
        assert_eq!(asked(&mut fetch, Duration::ZERO, &mut faults), []);
        assert_eq!(faults, [(1, changed(u32::MAX))]);
    }
}

#[test]
fn a_piece_of_the_wrong_length_is_refused() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    fetch.arrived(1, 20_000);
    asked(&mut fetch, Duration::ZERO, &mut faults);
    fetch.piece(1, 1, None, &[0; 3_617]);
    asked(&mut fetch, Duration::ZERO, &mut faults);
    assert_eq!(faults, [(1, Fault::PieceLength(3_617))]);
}

#[test]
fn the_time_limit_grows_and_the_third_silence_is_the_last() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    let at = Duration::from_secs;
    fetch.arrived(1, 100_000);
    assert_eq!(asked(&mut fetch, at(0), &mut faults).len(), 4);
    assert_eq!(fetch.deadline(), Some(at(10)));
    assert_eq!(asked(&mut fetch, at(9), &mut faults), []);
    assert_eq!(asked(&mut fetch, at(10), &mut faults).len(), 1);
    assert_eq!(fetch.deadline(), Some(at(30)));
    // Another peer is asked for the same piece meanwhile.
    fetch.arrived(2, 100_000);
    let other = asked(&mut fetch, at(11), &mut faults);
    assert_eq!(other, [(2, 0), (2, 1), (2, 2), (2, 3)]);
    fetch.left(2);
    assert_eq!(asked(&mut fetch, at(30), &mut faults).len(), 1);
    assert_eq!(fetch.deadline(), Some(at(70)));
    assert!(!fetch.needs_peers());
    assert_eq!(asked(&mut fetch, at(70), &mut faults), []);
    assert_eq!(fetch.deadline(), None);
    assert!(fetch.needs_peers());
    // An answer after all: it counts, and the peer is asked again.
    fetch.piece(1, 3, None, &[1; PIECE]);
    assert_eq!(fetch.memory(), PIECE);
    assert_eq!(
        asked(&mut fetch, at(71), &mut faults),
        [(1, 0), (1, 1), (1, 2), (1, 4)]
    );
    assert_eq!(faults, []);
}

#[test]
fn a_peer_that_rejects_rests_longer_each_time() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    let mut now = Duration::ZERO;
    fetch.arrived(1, 100_000);
    for rest in [30, 60, 120, 240] {
        let requests = asked(&mut fetch, now, &mut faults);
        assert_eq!(requests.len(), 4);
        for (peer, piece) in requests {
            fetch.rejected(peer, piece, now);
        }
        assert_eq!(asked(&mut fetch, now, &mut faults), []);
        now += Duration::from_secs(rest);
        assert_eq!(fetch.deadline(), Some(now));
    }
    for (peer, piece) in asked(&mut fetch, now, &mut faults) {
        fetch.rejected(peer, piece, now);
    }
    assert!(fetch.needs_peers());
    assert_eq!(fetch.deadline(), None);
    // By another handshake it says that it has the details now.
    fetch.arrived(1, 100_000);
    assert_eq!(asked(&mut fetch, now, &mut faults).len(), 4);
    assert_eq!(faults, []);
}

#[test]
fn the_last_pieces_are_asked_from_two_peers() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    for peer in 1..=4 {
        fetch.arrived(peer, 50_000);
    }
    let mut count = BTreeMap::new();
    for (_, piece) in asked(&mut fetch, Duration::ZERO, &mut faults) {
        *count.entry(piece).or_insert(0) += 1;
    }
    assert_eq!(count, [(0, 2), (1, 2), (2, 2), (3, 2)].into());
}

/// Peers that claim the most there can be, send a lot of it and stop short of
/// the end. The honest one still gets through.
#[test]
fn memory_has_a_limit_and_small_sizes_go_first() {
    let raw = info(20_000, 6);
    let most = Fetch::<Peer>::MAX_MEMORY;
    let mut fetch = Fetch::new(InfoHash::of(&raw));
    let mut faults = Vec::new();
    let now = Duration::ZERO;
    let sizes: Vec<u32> = (0..6)
        .map(|n| Fetch::<Peer>::MAX_SIZE - n * 100_000)
        .collect();
    for (peer, size) in sizes.iter().enumerate() {
        fetch.arrived(peer as Peer, *size);
    }
    let full = vec![7; PIECE];
    let mut peak = 0;
    loop {
        let requests = asked(&mut fetch, now, &mut faults);
        let before = peak;
        for (peer, piece) in requests {
            let size = sizes[peer as usize];
            if piece + 1 < size.div_ceil(PIECE as u32) {
                fetch.piece(peer, piece, Some(size), &full);
            }
            peak = peak.max(fetch.memory());
            assert!(fetch.memory() <= most);
        }
        if peak == before {
            break;
        }
    }
    assert!(peak > most - 10 * PIECE, "{peak}");

    fetch.arrived(100, raw.len() as u32);
    let mut found = None;
    while let Some(action) = fetch.poll(now) {
        match action {
            Action::Ask { peer: 100, piece } => {
                let start = piece as usize * PIECE;
                let data = &raw[start..raw.len().min(start + PIECE)];
                fetch.piece(100, piece, None, data);
            }
            Action::Fault { peer, fault } => faults.push((peer, fault)),
            Action::Done(info) => found = Some(info),
            _ => {}
        }
    }
    assert_eq!(found.expect("it is honest").as_bytes(), raw);
    assert_eq!(faults.len(), 6);
    assert!(faults.iter().all(|(_, fault)| *fault == Fault::WrongSize));
}

/// Both sides as bytes, the way they go over the connection.
#[test]
fn fetch_and_serve_understand_each_other() {
    for pieces in [1, 700, 818, 819, 20_000] {
        let raw = info(pieces, 7);
        let mut serve = Serve::new(&raw);
        // Has nothing yet, and says so.
        let mut newcomer = Serve::nothing();
        let mut fetch = Fetch::new(InfoHash::of(&raw));
        let now = Duration::ZERO;
        fetch.arrived(0, serve.size().unwrap());
        fetch.arrived(1, serve.size().unwrap());
        let mut found = None;
        while let Some(action) = fetch.poll(now) {
            match action {
                Action::Ask { peer, piece } => {
                    let request = MetadataMessage::Request { piece }.to_bytes();
                    let Ok(Some(MetadataMessage::Request { piece })) =
                        MetadataMessage::from_bytes(&request)
                    else {
                        panic!("not a request");
                    };
                    let serve = if peer == 0 { &mut serve } else { &mut newcomer };
                    let answer = serve.answer("us", piece).to_bytes();
                    match MetadataMessage::from_bytes(&answer).unwrap().unwrap() {
                        MetadataMessage::Data {
                            piece,
                            total_size,
                            data,
                        } => fetch.piece(peer, piece, total_size, data),
                        MetadataMessage::Reject { piece } => fetch.rejected(peer, piece, now),
                        MetadataMessage::Request { .. } => panic!("not an answer"),
                    }
                }
                Action::Done(info) => found = Some(info),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(found.expect("it was there").as_bytes(), raw);
        assert!(fetch.is_finished() && !fetch.needs_peers());
        assert_eq!((fetch.memory(), fetch.deadline()), (0, None));
        fetch.arrived(2, 5);
        assert_eq!(fetch.poll(now), None);
    }
}

#[test]
fn the_right_bytes_need_not_be_a_torrent() {
    let raw = b"d4:name1:ae";
    let mut fetch = Fetch::new(InfoHash::of(raw));
    fetch.arrived(1, raw.len() as u32);
    assert!(matches!(
        fetch.poll(Duration::ZERO),
        Some(Action::Ask { peer: 1, piece: 0 })
    ));
    fetch.piece(1, 0, None, raw);
    let last = fetch.poll(Duration::ZERO);
    assert!(matches!(last, Some(Action::Unusable(_))), "{last:?}");
}

/// Events in any order with any numbers, and damaged messages.
#[test]
fn nothing_a_peer_does_makes_it_panic_or_grow() {
    let raw = info(5_000, 8);
    let sizes = [
        raw.len() as u32,
        raw.len() as u32,
        raw.len() as u32,
        1,
        PIECE as u32,
        50_000,
        0,
        u32::MAX,
        Fetch::<Peer>::MAX_SIZE,
    ];
    let (mut finished, mut faults) = (0, 0);
    for seed in 0..2_000 {
        let mut random = Random::new(seed);
        let mut fetch = Fetch::new(InfoHash::of(&raw));
        let mut serve = Serve::new(&raw);
        let mut now = Duration::ZERO;
        let mut open: Vec<(Peer, u32)> = Vec::new();
        for _ in 0..200 {
            let peer = random.below(6) as Peer;
            now += Duration::from_millis(random.below(3_000) as u64);
            match random.below(12) {
                0 => fetch.arrived(peer, *random.pick(&sizes)),
                1 if random.one_in(3) => fetch.left(peer),
                2 => fetch.rejected(peer, random.below(9) as u32, now),
                3 => {
                    let length = *random.pick(&[0, 1, 16_383, PIECE, PIECE + 1]);
                    let total = random.one_in(9).then(|| *random.pick(&sizes));
                    fetch.piece(peer, random.next() as u32, total, &vec![1; length]);
                }
                4 => {
                    // Any time, also one before the last.
                    fetch.poll(Duration::from_millis(random.below(600_000) as u64));
                }
                _ if !open.is_empty() => {
                    let (peer, piece) = open.swap_remove(random.below(open.len()));
                    let mut answer = serve.answer(peer, piece).to_bytes();
                    if random.one_in(12) {
                        let at = random.below(answer.len());
                        answer[at] = random.byte();
                    }
                    if let Ok(Some(MetadataMessage::Data {
                        piece,
                        total_size,
                        data,
                    })) = MetadataMessage::from_bytes(&answer)
                    {
                        fetch.piece(peer, piece, total_size, data);
                    }
                }
                _ => {}
            }
            while let Some(action) = fetch.poll(now) {
                match action {
                    Action::Ask { peer, piece } => open.push((peer, piece)),
                    Action::Fault { fault, .. } => {
                        faults += 1;
                        assert!(!fault.to_string().is_empty());
                    }
                    Action::Done(info) => {
                        finished += 1;
                        assert_eq!(info.as_bytes(), raw);
                    }
                    Action::Unusable(error) => panic!("{error}"),
                }
            }
            assert!(fetch.memory() <= 6 * 5 * PIECE);
            assert!(fetch.deadline().is_none_or(|time| time > now));
        }
    }
    assert!(finished > 500 && faults > 2_000, "{finished} {faults}");
}
