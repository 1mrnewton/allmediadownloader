//! Fetching a torrent's details from swarms of peers without sockets: honest
//! ones, slow ones, and ones that lie about everything a peer can lie about.
//!
//! Every order of events comes from a seed, so a failure can be run again.
//!
//! Time is fed, so nothing here waits. What takes long is SHA-1, which is slow
//! in a test build. So the large dictionaries are not tried in every mixture:
//! each kind of liar meets each size and speed, but not all of them at once.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
        self.fetch.piece(peer, piece, total, &data, now);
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
                (0..200)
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
    for seed in 0..250 {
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
    assert!(lies > 125 && left_before > 5, "{lies} {left_before}");
}

#[test]
fn a_search_among_liars_ends() {
    let raw = info(5_000, 3);
    let mut ended = 0;
    for seed in 0..200 {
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
    assert!(ended > 180, "{ended}");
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

/// A peer that answers one request after the other, over a line that carries
/// so many bytes a second. An honest one answers as [`Serve`] does, so it
/// rejects what it is asked for after it has given out everything four times.
#[derive(Debug, Clone, Copy)]
struct Line {
    speed: u32,
    /// It sends so many pieces at once before it is as slow as that.
    rushes: u32,
    /// Every how many requests it forgets one; 0 is never.
    forgets: u32,
    /// The first piece it sends is false.
    lies: bool,
    /// When the peer arrives, in seconds.
    from: u32,
    /// It sends for 40 seconds, then nothing for 80, and so on.
    pauses: bool,
    /// Slows down when so many pieces are missing: from then on it sends one
    /// at a time, and never the last. 0 is never.
    stops: usize,
    /// How often it rejects all that it is asked for before each of those. If
    /// it is 0, it says nothing instead for 9 seconds, which is not yet silence.
    rejects: u32,
    /// The size it claims, if it is not the right one. It has to be smaller.
    claims: Option<u32>,
}

impl Line {
    /// When something is through that takes this many seconds, sent from `now`
    /// on.
    fn through(&self, now: Duration, mut takes: f64) -> Duration {
        let mut now = now.as_secs_f64();
        loop {
            let left = (40.0 - now % 120.0).max(0.0);
            if !self.pauses || takes <= left {
                break;
            }
            takes -= left;
            now = (now / 120.0).floor() * 120.0 + 120.0;
        }
        Duration::from_secs_f64(now + takes)
    }
}

fn line(speed: u32) -> Line {
    Line {
        speed,
        rushes: 0,
        forgets: 0,
        lies: false,
        from: 0,
        pauses: false,
        stops: 0,
        rejects: 0,
        claims: None,
    }
}

/// The same, but one piece is false.
fn liar(speed: u32) -> Line {
    Line {
        lies: true,
        ..line(speed)
    }
}

/// Sends most of it fast, and then as little as it can get away with.
fn stopper(stops: usize, rejects: u32, from: u32) -> Line {
    Line {
        stops,
        rejects,
        from,
        ..liar(2_000_000)
    }
}

/// A [`Line`] at work.
#[derive(Default)]
struct Sender {
    /// What it still has to answer, and whether with a piece or a reject.
    queue: VecDeque<(u32, bool)>,
    /// When it is through with the first of it.
    through: Duration,
    asked: u32,
    /// The piece that it sends falsely.
    lie: Option<u32>,
    /// What we should have from it. When it is asked for one of them again,
    /// it knows that we threw its copy away.
    sent: BTreeSet<u32>,
    /// How many pieces it has sent in all.
    answered: u32,
    /// How often it has rejected since the last piece.
    rejected: u32,
}

impl Sender {
    /// Takes up the first request in the queue.
    fn start(&mut self, line: &Line, size: u32, now: Duration) {
        let Some((piece, gives)) = self.queue.front() else {
            return;
        };
        if line.stops > 0 && self.sent.contains(piece) {
            self.sent.clear();
        }
        let length = MetadataMessage::piece_len(size, *piece).expect("it is one of them");
        // A reject has next to no bytes.
        let is_quick = !gives || self.answered < line.rushes;
        let takes = f64::from(if is_quick { 0 } else { length }) / f64::from(line.speed);
        self.through = line.through(now, takes);
        if self.is_stopping(line, size) && line.rejects == 0 {
            self.through += Duration::from_secs(9);
        }
    }

    fn missing(&self, size: u32) -> usize {
        size.div_ceil(PIECE as u32) as usize - self.sent.len()
    }

    fn is_stopping(&self, line: &Line, size: u32) -> bool {
        line.stops > 0 && self.missing(size) <= line.stops
    }

    /// True if it does not send what is first in the queue.
    fn refuses(&self, line: &Line, size: u32) -> bool {
        self.is_stopping(line, size) && (self.rejected < line.rejects || self.missing(size) == 1)
    }
}

/// How a search among lines ended.
struct End {
    found: bool,
    seconds: f64,
    /// Of each line.
    asked: Vec<u32>,
}

/// How many seconds it takes, and how many requests.
fn on_lines(raw: &[u8], lines: &[Line]) -> (f64, u32) {
    let end = search(raw, lines);
    assert!(end.found, "{lines:?}: it stopped at {} s", end.seconds);
    (end.seconds, end.asked.iter().sum())
}

/// Runs until the search is over or nothing more will happen.
fn search(raw: &[u8], lines: &[Line]) -> End {
    let sizes = lines.iter();
    let sizes: Vec<u32> = sizes
        .map(|line| line.claims.unwrap_or(raw.len() as u32))
        .collect();
    let mut fetch = Fetch::new(InfoHash::of(raw));
    let mut senders: Vec<Sender> = lines.iter().map(|_| Sender::default()).collect();
    let mut serve = Serve::new(raw);
    let mut coming: BTreeSet<(Duration, usize)> = lines
        .iter()
        .enumerate()
        .map(|(peer, line)| (Duration::from_secs(line.from.into()), peer))
        .collect();
    let mut now = Duration::ZERO;
    let ended = |senders: &[Sender], now: Duration, found| End {
        found,
        seconds: now.as_secs_f64(),
        asked: senders.iter().map(|sender| sender.asked).collect(),
    };
    loop {
        while let Some((_, peer)) = coming.first().filter(|(at, _)| *at <= now).copied() {
            coming.pop_first();
            fetch.arrived(peer as Peer, sizes[peer]);
        }
        while let Some(action) = fetch.poll(now) {
            match action {
                Action::Ask { peer, piece } => {
                    let (sender, line) = (&mut senders[peer as usize], &lines[peer as usize]);
                    sender.asked += 1;
                    if line.forgets > 0 && sender.asked.is_multiple_of(line.forgets) {
                        continue;
                    }
                    // Those that lie have no reason to be sparing.
                    let gives = line.lies
                        || matches!(serve.answer(peer, piece), MetadataMessage::Data { .. });
                    sender.queue.push_back((piece, gives));
                    let pieces = sizes[peer as usize].div_ceil(PIECE as u32) as usize;
                    let owes = sender.queue.len();
                    assert!(line.lies || owes <= 8.min(pieces + 1), "{lines:?}: {owes}");
                    if sender.queue.len() == 1 {
                        sender.start(line, sizes[peer as usize], now);
                    }
                }
                Action::Done(info) => {
                    assert_eq!(info.as_bytes(), raw);
                    return ended(&senders, now, true);
                }
                Action::Fault { peer, .. } => {
                    let claims = lines[peer as usize].claims;
                    assert!(senders[peer as usize].lie.or(claims).is_some(), "{lines:?}");
                }
                Action::Unusable(error) => panic!("{error}"),
            }
        }
        assert!(fetch.memory() <= Fetch::<Peer>::MAX_MEMORY);
        let busy = (0..lines.len()).filter(|peer| !senders[*peer].queue.is_empty());
        let next = busy.min_by_key(|peer| senders[*peer].through);
        let arrival = coming.first().map(|(at, _)| *at);
        let deadline = fetch.deadline().into_iter().chain(arrival).min();
        let next = next.filter(|next| deadline.is_none_or(|time| senders[*next].through <= time));
        let Some(next) = next else {
            let Some(time) = deadline else {
                assert!(fetch.needs_peers(), "{lines:?}: it waits for nothing");
                return ended(&senders, now, false);
            };
            now = time;
            continue;
        };
        let (sender, line, size) = (&mut senders[next], &lines[next], sizes[next]);
        now = now.max(sender.through);
        if sender.refuses(line, size) {
            sender.rejected += 1;
            for (piece, _) in sender.queue.drain(..) {
                fetch.rejected(next as Peer, piece, now);
            }
            continue;
        }
        let (piece, gives) = sender.queue.pop_front().expect("it is busy");
        if !gives {
            sender.start(line, size, now);
            fetch.rejected(next as Peer, piece, now);
            continue;
        }
        sender.sent.insert(piece);
        sender.answered += 1;
        sender.rejected = 0;
        sender.start(line, size, now);
        let start = piece as usize * PIECE;
        let mut data = raw[start..(size as usize).min(start + PIECE)].to_vec();
        if line.lies && *sender.lie.get_or_insert(piece) == piece {
            data[0] ^= 1;
        }
        fetch.piece(next as Peer, piece, Some(size), &data, now);
    }
}

/// A busy peer may give us no more than a few hundred bytes a second. What it
/// was asked for is in its queue, so asking for the same again would only
/// make it slower.
#[test]
fn slow_peers_that_answer_in_order_are_as_fast_as_their_lines() {
    for raw in [500, 1_600, 4_000, 20_000, 50_000].map(|hashes| info(hashes, 9)) {
        let pieces = raw.len().div_ceil(PIECE) as u32;
        for speed in [100, 300, 500, 1_000, 1_600, 3_000, 4_000, 5_000, 50_000] {
            let (time, requests) = on_lines(&raw, &[line(speed)]);
            let best = raw.len() as f64 / f64::from(speed);
            assert!(time < best + 1.0, "{speed}: {time} s, not {best} s");
            // While it is silent it gets one more now and then, but it never
            // owes more than eight, or one more than there are.
            let repeats = if speed > 1_700 { 0 } else { 8.min(pieces) };
            let most = pieces + repeats;
            assert!(requests <= most, "{speed}: {requests} for {pieces} pieces");
        }
        if pieces < 25 {
            // Too few to share them evenly.
            continue;
        }
        for speeds in [
            &[500, 500, 500][..],
            &[2_000, 2_000, 2_000],
            &[300, 1_000, 5_000],
            &[200, 200, 200, 100_000],
        ] {
            let lines: Vec<_> = speeds.iter().copied().map(line).collect();
            let (time, requests) = on_lines(&raw, &lines);
            let best = raw.len() as f64 / f64::from(speeds.iter().sum::<u32>());
            assert!(time < 1.2 * best, "{speeds:?}: {time} s, not {best} s");
            assert!(requests < 3 * pieces, "{speeds:?}: {requests} requests");
        }
    }
}

#[test]
fn slow_peers_get_through_beside_a_liar_and_when_they_forget_requests() {
    let raw = info(20_000, 9);
    for speed in [300, 1_000, 2_000, 5_000, 50_000] {
        let best = raw.len() as f64 / f64::from(speed);
        // Together once, and then the honest ones all of it alone.
        let (time, _) = on_lines(&raw, &[line(speed), liar(speed), line(speed)]);
        assert!(time < 1.2 * best, "{speed}: {time} s, not {best} s");
        for forgets in [2, 3, 5, 10] {
            let forgetful = Line {
                forgets,
                ..line(speed)
            };
            let (time, requests) = on_lines(&raw, &[forgetful]);
            // What it forgot costs a time limit each, or several in one.
            let most = 1.7 * best + 120.0;
            assert!(time < most, "{speed}, {forgets}: {time} s, not {best} s");
            assert!(requests < 4 * 25 + 16, "{speed}, {forgets}: {requests}");
        }
    }
}

/// Once each peer sends all of it alone, the fastest decides how long it takes,
/// whoever was there first.
#[test]
fn slow_peers_do_not_hold_up_a_fast_one_after_a_lie() {
    // 62 pieces.
    let raw = info(50_000, 10);
    for speed in [1_000, 1_700, 2_500, 4_000, 10_000] {
        for slow in [4, 10] {
            for from in [0, 50] {
                let fast = Line {
                    from,
                    ..line(1_000_000)
                };
                let mut lines = vec![liar(speed)];
                lines.resize(1 + slow, line(speed));
                lines.push(fast);
                let (time, _) = on_lines(&raw, &lines);
                // Some seconds until the shared copy turns out to be wrong,
                // for which each slow peer has to send up to four pieces.
                let shared = 4.0 * PIECE as f64 / f64::from(speed);
                let most = f64::from(from) + shared + 3.0;
                assert!(time < most, "{slow} of {speed}, {from}: {time} s");
            }
        }
    }
    // Liars that send just enough not to be silent.
    let lines = [liar(1_672); 4].into_iter().chain([Line {
        from: 50,
        ..line(1_000_000)
    }]);
    let (time, _) = on_lines(&raw, &lines.collect::<Vec<_>>());
    assert!(time < 60.0, "{time} s");
}

/// Eight MB are 489 pieces, so there is memory for four copies.
#[test]
fn many_peers_after_a_lie_do_not_push_each_other_out_for_ever() {
    let raw = info(400_000, 12);
    let fits = (Fetch::<Peer>::MAX_MEMORY / PIECE) as u32;
    let mut lines = vec![liar(20_000)];
    lines.resize(41, line(20_000));
    let (time, requests) = on_lines(&raw, &lines);
    let best = raw.len() as f64 / 20_000.0;
    assert!(time < 1.1 * best, "{time} s, not {best} s");
    assert!(requests < 4 * fits, "{requests} requests");
    // Neither do slow ones hold the four places against a fast one.
    for from in [0, 50] {
        let mut lines = vec![liar(1_700)];
        lines.resize(5, line(1_700));
        lines.push(Line {
            from,
            ..line(1_000_000)
        });
        let (time, _) = on_lines(&raw, &lines);
        assert!(time < f64::from(from) + 60.0, "{from}: {time} s");
    }
}

/// 40 copies of 1 MB do not fit, so there is a time when the slow peers have
/// taken all the memory.
#[test]
fn a_fast_peer_gets_the_memory_that_slow_ones_hold() {
    let raw = info(50_000, 11);
    for from in [300, 400, 500, 550] {
        let mut lines = vec![liar(1_700)];
        lines.resize(41, line(1_700));
        lines.push(Line {
            from,
            ..line(1_000_000)
        });
        let (time, _) = on_lines(&raw, &lines);
        assert!(time < f64::from(from) + 12.0, "{from}: {time} s");
    }
}

/// Checks a search with honest peers after `liars`, and returns how many seconds
/// it took. The honest ones must not be asked for more than what one that
/// allows everything four times gives out.
fn found_after(raw: &[u8], liars: &[Line], honest: &[Line]) -> f64 {
    found_between(raw, liars, honest, &[])
}

/// The same with more liars after them.
fn found_between(raw: &[u8], before: &[Line], honest: &[Line], after: &[Line]) -> f64 {
    let lines = [before, honest, after].concat();
    let end = search(raw, &lines);
    assert!(end.found, "stopped at {} s: {lines:?}", end.seconds);
    let most = Serve::<Peer>::TIMES * raw.len().div_ceil(PIECE) as u32;
    let asked = &end.asked[before.len()..][..honest.len()];
    assert!(
        asked.iter().all(|asked| *asked <= most),
        "{asked:?}: {lines:?}"
    );
    end.seconds
}

/// With so few pieces missing they always look like the ones that are ready
/// first, and there are enough of them to fill all the memory.
#[test]
fn liars_that_stop_short_and_rest_do_not_shut_honest_peers_out() {
    // 489, 245 and 999 pieces.
    let searches = [
        (400_000, 4, 1, 10, &[0, 1, 4][..]),
        (400_000, 4, 3, 50, &[0, 4]),
        (200_000, 8, 3, 10, &[0, 1, 4]),
        (818_000, 2, 3, 50, &[1]),
    ];
    let check = |pieces: usize, liars: usize, honest: usize, stops: usize, rests: &[u32]| {
        let raw = info(pieces, 13);
        let alone = raw.len() as f64 / 1_000_000.0;
        // The honest ones come first, or when the liars have taken the memory.
        let from = if stops == 10 { 0 } else { 30 };
        for &rejects in rests {
            let line = Line {
                from,
                ..line(1_000_000)
            };
            let liars = vec![stopper(stops, rejects, 0); liars];
            let time = found_after(&raw, &liars, &vec![line; honest]);
            // Those that send a piece every 9 seconds can keep their turns with
            // that, one each. The others lose the turn as soon as somebody is
            // faster.
            let mut most = f64::from(from) + 3.0 * alone;
            if rejects == 0 {
                most += (liars.len() * stops * 9) as f64;
            }
            assert!(time < most, "{stops}, {rejects}, {from}: {time} s");
        }
    };
    std::thread::scope(|scope| {
        for (pieces, liars, honest, stops, rests) in searches {
            scope.spawn(move || check(pieces, liars, honest, stops, rests));
        }
    });
}

/// The most seconds until a peer has everything that needs `alone` seconds for
/// it by itself, if these liars were there before it. Each has one turn, and
/// keeps it for as long as something comes from it every 90 seconds.
fn after_turns_of(liars: &[Line], raw: &[u8], from: u32, alone: f64) -> f64 {
    let turns = liars.iter().filter(|liar| liar.from <= from).map(|liar| {
        let each = match liar.rejects {
            0 => 9,
            1 => 30,
            // After the second rest it is over.
            _ => 0,
        };
        let fast = raw.len() as f64 / f64::from(liar.speed);
        fast + (liar.stops * each) as f64 + 90.0
    });
    f64::from(from) + 3.0 * alone + turns.sum::<f64>()
}

/// Each wave is faster than the honest peer and finds the memory full.
#[test]
fn waves_of_fast_liars_do_not_shut_an_honest_peer_out() {
    let raw = info(400_000, 14);
    let check = |every: u32, small: bool, stops: usize, rejects: u32, from: u32| {
        let speed = if every < 60 { 1_000_000 } else { 100_000 };
        let liars = (0..40).map(|n| Line {
            // Smaller sizes go first, each with a copy of its own.
            claims: small.then(|| raw.len() as u32 - (n + 1) * 20_000),
            ..stopper(stops, rejects, n / 4 * every)
        });
        let liars: Vec<Line> = liars.collect();
        let honest = Line {
            from,
            ..line(speed)
        };
        let time = found_after(&raw, &liars, &[honest]);
        let alone = raw.len() as f64 / f64::from(speed);
        let most = after_turns_of(&liars, &raw, from, alone);
        assert!(time < most, "{every}, {honest:?}: {time} s, not {most} s");
    };
    let searches = [
        (5, false, 0, 0, 0),
        (5, true, 50, 1, 30),
        (60, false, 50, 1, 0),
        (60, true, 25, 4, 30),
    ];
    std::thread::scope(|scope| {
        for (every, small, stops, rejects, from) in searches {
            scope.spawn(move || check(every, small, stops, rejects, from));
        }
    });
}

/// It needs its turn, as it is never among the fastest. For 300 bytes a second
/// each piece is a silence of nearly a minute.
#[test]
fn liars_that_stop_short_do_not_shut_a_slow_peer_out() {
    let raw = info(400_000, 16);
    for (speed, stops, rejects) in [(300, 10, 0), (5_000, 25, 1)] {
        let liars = [stopper(stops, rejects, 0); 6];
        let time = found_after(&raw, &liars, &[line(speed)]);
        let alone = raw.len() as f64 / f64::from(speed);
        let most = after_turns_of(&liars, &raw, 0, alone);
        assert!(time < most, "{speed}: {time} s, not {most} s");
    }
}

/// How many bytes a second it takes to send a piece in this many seconds.
fn piece_every(seconds: u32) -> u32 {
    (PIECE as u32).div_ceil(seconds)
}

/// The liars lie once and then send a piece just often enough to keep a turn,
/// or nearly, and never stop short. The honest one is so slow that it is silent
/// before each piece, and there is no memory for all the copies.
#[test]
fn liars_as_slow_as_an_honest_peer_do_not_shut_it_out() {
    let check = |raw: &[u8], every: u32, speed: u32, number: usize| {
        let count = raw.len().div_ceil(PIECE);
        let liars = vec![liar(piece_every(every)); number];
        let time = found_after(raw, &liars, &[line(speed)]);
        assert!(time < bound(raw, number), "{speed}, {number}: {time} s");
        // Every liar has a turn and sends all of it, at worst.
        let alone = raw.len() as f64 / f64::from(speed);
        let turns = (number * count) as f64 * f64::from(every.max(70));
        assert!(
            time < 3.0 * alone + turns,
            "{speed}, {number}, {every}: {time} s"
        );
    };
    // Four copies of the first fit, and two of the second.
    let raws = [info(400_000, 17), info(818_000, 17)];
    let searches = [
        (0, 30, 240, 8),
        (0, 69, 300, 4),
        (0, 85, 500, 8),
        (1, 30, 500, 3),
        (1, 69, 240, 3),
        (1, 85, 300, 8),
    ];
    std::thread::scope(|scope| {
        for (raw, every, speed, number) in searches {
            let raw = &raws[raw];
            scope.spawn(move || check(raw, every, speed, number));
        }
    });
}

/// The most seconds that a search may take once the last peer has come, by the
/// documentation of the module, if so many others are there before the honest
/// one is through.
fn bound(raw: &[u8], others: usize) -> f64 {
    let pieces = raw.len().div_ceil(PIECE);
    ((3 * others + 2) * 90 * (pieces + 9)) as f64
}

/// Most dictionaries have only a few pieces. Then all that is missing is soon
/// in the queue of a slow peer, and what it is asked for after a silence is a
/// repeat. It answers those too, but it gives out everything only four times.
#[test]
fn repeats_do_not_use_up_a_slow_peer_that_has_a_small_dictionary() {
    let raws = [(1_600, 2), (2_400, 3), (4_000, 5)].map(|(hashes, pieces)| {
        let raw = info(hashes, 17);
        assert_eq!(raw.len().div_ceil(PIECE), pieces);
        raw
    });
    let every = |seconds: f64| (PIECE as f64 / seconds).ceil() as u32;
    // Liars that begin at once with all but one piece, and others.
    let rushing = |raw: &[u8], speed: u32| Line {
        rushes: raw.len().div_ceil(PIECE) as u32 - 1,
        ..liar(speed)
    };
    let raw = &raws[1];
    let liars = [rushing(raw, every(69.0)), liar(every(89.5))];
    found_after(raw, &liars, &[line(389)]);
    found_after(&raws[0], &[liar(655), liar(237)], &[line(410)]);
    found_after(raw, &[liar(1_365), liar(218)], &[line(496)]);
    std::thread::scope(|scope| {
        for (part, raw) in raws.iter().enumerate() {
            scope.spawn(move || {
                for seed in 0..300 {
                    let mut random = Random::new(3 * seed + part as u64);
                    let mut speed = |from: usize, to: usize| {
                        every((from * 10 + random.below((to - from) * 10)) as f64 / 10.0)
                    };
                    let honest = line(speed(23, 69));
                    let speeds: [u32; 4] = std::array::from_fn(|_| speed(12, 89));
                    let liars: Vec<Line> = speeds[..2 + random.below(3)]
                        .iter()
                        .map(|speed| match random.below(3) {
                            0 => liar(*speed),
                            _ => rushing(raw, *speed),
                        })
                        .collect();
                    // In each place among them, as the first is asked first.
                    let (before, after) = liars.split_at(random.below(liars.len() + 1));
                    let time = found_between(raw, before, &[honest], after);
                    let most = bound(raw, liars.len());
                    assert!(time < most, "{seed}: {time} s, not {most} s");
                }
            });
        }
    });
}

/// While all share a copy, an honest peer that is slow often sends what a liar
/// has sent before it. When that liar is named, the piece has to be there
/// still, or the honest one is asked for it over and over.
#[test]
fn what_an_honest_peer_sends_second_is_not_asked_for_again() {
    let raw = info(1_560, 17);
    assert_eq!(raw.len().div_ceil(PIECE), 2);
    let rushing = |speed: u32| Line {
        rushes: 1,
        ..liar(speed)
    };
    let late = Line {
        from: 149,
        ..liar(230)
    };
    found_between(
        &raw,
        &[liar(745)],
        &[line(269)],
        &[rushing(700), late, liar(298)],
    );
    found_between(
        &raw,
        &[liar(296), rushing(740)],
        &[line(237)],
        &[rushing(185)],
    );

    // Piece by piece: 1 lies about both of them, and 2 is second with one.
    let half =
        |piece: u32| &raw[piece as usize * PIECE..raw.len().min((piece as usize + 1) * PIECE)];
    let size = raw.len() as u32;
    let mut fetch = Fetch::new(InfoHash::of(&raw));
    let mut faults = Vec::new();
    let now = Duration::ZERO;
    fetch.arrived(1, size);
    fetch.arrived(2, size);
    let requests = asked(&mut fetch, now, &mut faults);
    assert_eq!(requests, [(1, 0), (2, 1), (1, 1), (2, 0)]);
    assert_eq!(fetch.progress(), None);
    let mut lie = half(0).to_vec();
    lie[0] ^= 1;
    fetch.piece(1, 0, None, &lie, now);
    fetch.piece(2, 0, None, half(0), now);
    assert_eq!(fetch.memory(), 2 * PIECE);
    fetch.piece(1, 1, None, half(1), now);
    // It is in the shared copy now, and 2 owes only the other one.
    assert_eq!(asked(&mut fetch, now, &mut faults), []);
    assert_eq!(faults, [(1, Fault::WrongData)]);
    assert_eq!(fetch.memory(), PIECE);
    assert_eq!(fetch.progress(), Some((PIECE, size)));
    fetch.piece(2, 1, None, half(1), now);
    assert!(matches!(fetch.poll(now), Some(Action::Done(_))));
}

/// Without an honest peer all of them are asked as often as they may be, and
/// then the search says that it needs others.
#[test]
fn liars_that_stop_short_do_not_keep_a_search_going() {
    let check = |pieces: usize, liars: u32, (stops, rejects, every): (usize, u32, u32)| {
        let raw = info(pieces, 15);
        let count = raw.len().div_ceil(PIECE) as u32;
        let lines = (0..liars).map(|n| stopper(stops, rejects, n * every));
        let lines: Vec<Line> = lines.collect();
        // `search` checks what `needs_peers` says.
        let end = search(&raw, &lines);
        assert!(!end.found);
        // Outside of its turns, and in those before and after the shared copy
        // turned out to be wrong.
        let most = 2 * count + 2 * (4 * count + 16);
        assert!(end.asked.iter().all(|asked| *asked <= most));
        assert!(end.seconds < 86_400.0, "{} s", end.seconds);
    };
    std::thread::scope(|scope| {
        for (pieces, liars) in [(400_000, 8), (818_000, 4)] {
            for how in [(10, 0, 60), (25, 4, 0)] {
                scope.spawn(move || check(pieces, liars, how));
            }
        }
    });
}

/// A peer that says nothing for more than a minute is given up, but what it
/// has sent is not lost when it goes on.
#[test]
fn peers_that_are_silent_for_long_get_through_beside_a_liar() {
    let raw = info(20_000, 9);
    for speed in [100, 150, 200, 240] {
        let best = raw.len() as f64 / f64::from(speed);
        for lines in [
            &[line(speed), liar(speed)][..],
            &[liar(speed), line(speed)],
            &[line(speed), liar(50_000)],
        ] {
            let (time, _) = on_lines(&raw, lines);
            // What both were asked for at the end counted only once, so the
            // honest one has to send that again.
            assert!(time < 1.35 * best, "{lines:?}: {time} s, not {best} s");
        }
    }
    let pauses = Line {
        pauses: true,
        ..line(2_000)
    };
    let (time, _) = on_lines(&raw, &[pauses, liar(2_000)]);
    let best = 3.0 * raw.len() as f64 / 2_000.0;
    assert!(time < 1.1 * best, "{time} s, not {best} s");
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
        fetch.piece(peer, 0, None, b"hello", Duration::ZERO);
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
    fetch.piece(4, 0, None, &[1; PIECE], Duration::ZERO);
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
        fetch.piece(1, 0, Some(size), &raw[..PIECE], Duration::ZERO);
        assert_eq!(fetch.memory(), PIECE);
        if in_handshake {
            fetch.arrived(1, u32::MAX);
        } else {
            fetch.piece(1, 1, Some(u32::MAX), &raw[PIECE..2 * PIECE], Duration::ZERO);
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
    fetch.piece(1, 1, None, &[0; 3_617], Duration::ZERO);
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
    // Another peer is asked for the same pieces meanwhile, once there are no
    // others.
    fetch.arrived(2, 100_000);
    let other = asked(&mut fetch, at(11), &mut faults);
    assert_eq!(other, [(2, 5), (2, 6), (2, 0), (2, 1)]);
    fetch.left(2);
    assert_eq!(asked(&mut fetch, at(30), &mut faults).len(), 1);
    assert_eq!(fetch.deadline(), Some(at(70)));
    assert!(!fetch.needs_peers());
    assert_eq!(asked(&mut fetch, at(70), &mut faults), []);
    assert_eq!(fetch.deadline(), None);
    assert!(fetch.needs_peers());
    // An answer after all: it counts, and the peer is asked again. It passed
    // over pieces 0 to 2, but may still send the two that it was asked for
    // last.
    fetch.piece(1, 3, None, &[1; PIECE], at(71));
    assert_eq!(fetch.memory(), PIECE);
    assert_eq!(asked(&mut fetch, at(71), &mut faults), [(1, 6), (1, 0)]);
    assert_eq!(faults, []);
}

/// It answers one request every 31 seconds, so it is silent twice before each
/// answer. Then it says nothing more, with as much in its queue as it may owe.
#[test]
fn a_slow_peer_owes_a_few_requests_at_most_and_is_given_up_all_the_same() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    let mut now = Duration::ZERO;
    let mut queue = VecDeque::new();
    fetch.arrived(1, 100 * PIECE as u32);
    // Until `end`, or until there is nothing to wait for.
    let mut wait = |fetch: &mut Fetch<Peer>, queue: &mut VecDeque<u32>, end: Duration| {
        loop {
            queue.extend(
                asked(fetch, now, &mut faults)
                    .iter()
                    .map(|(_, piece)| piece),
            );
            assert!(queue.len() <= 8, "{queue:?} at {now:?}");
            match fetch.deadline().filter(|time| *time < end) {
                Some(time) => now = time,
                None => break now,
            }
        }
    };
    for round in 1..=60 {
        let answer = Duration::from_secs(31 * round);
        wait(&mut fetch, &mut queue, answer);
        let piece = queue.pop_front().expect("it is asked again and again");
        fetch.piece(1, piece, None, &[1; PIECE], answer);
    }
    // Nothing was asked for twice.
    assert_eq!(fetch.memory(), 60 * PIECE);
    let given_up = wait(&mut fetch, &mut queue, Duration::MAX);
    assert_eq!(queue.len(), 8);
    assert_eq!(given_up, Duration::from_secs(31 * 60 + 70));
    assert!(fetch.needs_peers());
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

/// Forty peers take the last pieces upon them, two at a time, and send nothing.
/// The honest one comes last by its number, but need not wait for them all.
#[test]
fn silent_peers_do_not_hold_the_last_pieces_one_after_the_other() {
    let mut fetch = Fetch::new(InfoHash::of(b""));
    let mut faults = Vec::new();
    for peer in 1..=41 {
        fetch.arrived(peer, 50_000);
    }
    let now = Duration::ZERO;
    let first = asked(&mut fetch, now, &mut faults);
    assert!(first.iter().all(|(peer, _)| *peer != 41));
    let now = fetch.deadline().expect("it waits for them");
    assert_eq!(now, Duration::from_secs(10));
    let mut pieces: Vec<u32> = asked(&mut fetch, now, &mut faults)
        .iter()
        .filter(|(peer, _)| *peer == 41)
        .map(|(_, piece)| *piece)
        .collect();
    pieces.sort_unstable();
    assert_eq!(pieces, [0, 1, 2, 3]);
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
                fetch.piece(peer, piece, Some(size), &full, now);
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
                fetch.piece(100, piece, None, data, now);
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
                        } => fetch.piece(peer, piece, total_size, data, now),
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
    fetch.piece(1, 0, None, raw, Duration::ZERO);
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
    for seed in 0..400 {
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
                    fetch.piece(peer, random.next() as u32, total, &vec![1; length], now);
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
                        fetch.piece(peer, piece, total_size, data, now);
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
    assert!(finished > 100 && faults > 400, "{finished} {faults}");
}
