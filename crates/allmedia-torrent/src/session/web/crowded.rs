//! Web seeds that hold what others could give, on a clock of its own.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::*;
use crate::bencode::Item;
use crate::peer::{BLOCK_SIZE, Bitfield, Block, Decoder, Handshake, Message, Reserved};
use crate::picker::Priority;
use crate::session::addresses::PeerSource;
use crate::session::swarm::{Link, Newcomer, Rules};
use crate::session::wire::Packet;
use crate::{Info, PeerId};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;

/// The time between two looks at what everybody does.
const STEP: Duration = Duration::from_millis(500);

/// What a server does with every request.
#[derive(Debug, Clone, Copy)]
enum Server {
    Good,
    /// So many good bytes, and then one more after each pause.
    Trickle(u64, Duration),
    /// So many good bytes with every step.
    Steady(u64),
    /// The same, but of the last 4 KiB only one with every pause.
    Almost(u64, Duration),
    /// It cannot be reached before that time. From then on it is good.
    Down(Duration),
    /// Good, but each request has to wait so long for a connection.
    Queue(Duration),
    /// The same, but until that time.
    Busy(Duration),
}

/// One right head, and then a good byte twice a second.
const TRICKLE: Server = Server::Trickle(0, STEP);

/// A request that a server answers.
struct Answer {
    order: Order,
    server: Server,
    since: Duration,
    /// When the last byte came.
    latest: Duration,
    sent: u64,
    /// It is known that it waits for a connection.
    is_queued: bool,
}

/// A peer that has everything and serves us.
struct Guest {
    key: PeerKey,
    is_honest: bool,
    packets: mpsc::Receiver<Packet>,
    /// How many blocks it was asked for.
    asks: usize,
}

struct Scene {
    seeds: WebSeeds,
    swarm: Swarm,
    now: Duration,
    keys: u64,
    servers: Vec<Server>,
    answers: Vec<Answer>,
    /// How many requests each server has got.
    asks: Vec<usize>,
    guests: Vec<Guest>,
    places: Arc<Semaphore>,
    tasks: JoinSet<()>,
}

impl Scene {
    /// A torrent of zeros. Of its files, those with a `true` are wanted.
    fn new(piece: u64, files: &[(u64, bool)], servers: &[Server]) -> Self {
        let length: u64 = files.iter().map(|(length, _)| length).sum();
        let file = |(at, (length, _)): (usize, &(u64, bool))| {
            Item::dict([
                ("length", Item::from(*length as i64)),
                ("path", Item::list([Item::from(at.to_string())])),
            ])
        };
        let count = length.div_ceil(piece) as usize;
        let info = Item::dict([
            ("files", Item::list(files.iter().enumerate().map(file))),
            ("name", Item::from("t")),
            ("piece length", Item::from(piece as i64)),
            ("pieces", Item::from(vec![0; count * 20])),
        ]);
        let info = Info::from_bytes(&info.encode()).expect("a torrent");
        let timing = Timing::default();
        let rules = Rules {
            timing,
            upload_slots: 0,
            port: 1,
            node_port: None,
        };
        let wanted = files.iter().map(|(_, is_wanted)| match is_wanted {
            true => Priority::Normal,
            false => Priority::Skip,
        });
        let wanted: Vec<Priority> = wanted.collect();
        let none = Bitfield::none(count as u32);
        let swarm = Swarm::new(info, &none, &wanted, rules, 1).expect("a swarm");
        let links = (0..servers.len()).map(|at| format!("http://{at}.example/"));
        let links: Vec<String> = links.collect();
        let rule = Rule::new(false, [""; 0]);
        Self {
            seeds: WebSeeds::new(&links, &rule, timing),
            swarm,
            now: Duration::ZERO,
            keys: 1000,
            servers: servers.to_vec(),
            answers: Vec::new(),
            asks: vec![0; servers.len()],
            guests: Vec::new(),
            places: Arc::new(Semaphore::new(100)),
            tasks: JoinSet::new(),
        }
    }

    /// Somebody joins who says that all is there, and serves us.
    fn join(&mut self, is_honest: bool) {
        let number = self.guests.len() as u8 + 1;
        let key = PeerKey(u64::from(number));
        let (packets, end) = mpsc::channel(10_000);
        let place = self.places.clone().try_acquire_owned();
        let newcomer = Newcomer {
            address: SocketAddr::from(([10, 0, 0, number], 1)),
            source: PeerSource::Tracker,
            is_incoming: false,
            handshake: Handshake {
                reserved: Reserved::NONE.with_fast(),
                info_hash: self.swarm.info().info_hash(),
                peer_id: PeerId::new([number; 20]),
            },
            link: Link {
                packets,
                tasks: [(); 2].map(|()| self.tasks.spawn(async {})),
                held: Arc::default(),
                _permit: place.expect("a place"),
            },
        };
        self.swarm.join(key, newcomer, self.now);
        self.guests.push(Guest {
            key,
            is_honest,
            packets: end,
            asks: 0,
        });
        self.hear(key, &[Message::HaveAll, Message::Unchoke]);
    }

    fn hear(&mut self, key: PeerKey, messages: &[Message<'_>]) {
        let mut bytes = Vec::new();
        for message in messages {
            message.encode_into(&mut bytes);
        }
        self.swarm.bytes(key, &bytes, self.now);
    }

    fn step(&mut self) {
        self.now += STEP;
        self.serve();
        self.give();
        for (block, _, is_last) in std::mem::take(&mut self.swarm.output.writes) {
            if is_last {
                self.swarm.verified(block.index, self.now);
            }
        }
        if self.now.subsec_millis() == 0 {
            if self.now.as_secs().is_multiple_of(60) {
                // Or the connections would be closed.
                let keys: Vec<PeerKey> = self.guests.iter().map(|guest| guest.key).collect();
                for key in keys {
                    self.hear(key, &[Message::KeepAlive]);
                }
            }
            self.swarm.tick(self.now);
        }
        // In this order, as the owner of a torrent does it.
        let new_key = || {
            self.keys += 1;
            PeerKey(self.keys)
        };
        let orders = self.seeds.settle(&mut self.swarm, true, new_key, self.now);
        for order in orders {
            let host = order.url.host_str().expect("a host");
            let at = host.split('.').next().and_then(|at| at.parse().ok());
            let at: usize = at.expect("one of ours");
            self.asks[at] += 1;
            self.answers.push(Answer {
                order,
                server: self.servers[at],
                since: self.now,
                latest: self.now,
                sent: 0,
                is_queued: false,
            });
        }
        self.swarm.settle(self.now);
    }

    /// What the web servers send.
    fn serve(&mut self) {
        for mut answer in std::mem::take(&mut self.answers) {
            let number = answer.order.number;
            if self.seeds.load(number).is_none() {
                continue;
            }
            let is_free = match answer.server {
                Server::Queue(time) => self.now - answer.since >= time,
                Server::Busy(until) => self.now >= until,
                _ => true,
            };
            if !is_free {
                if !answer.is_queued {
                    answer.is_queued = true;
                    let host = server(&answer.order.url).expect("a host");
                    let what = What::Queued(host);
                    let news = News { number, what };
                    self.seeds.take(news, &mut self.swarm, self.now);
                }
                self.answers.push(answer);
                continue;
            }
            if std::mem::take(&mut answer.is_queued) {
                // That was not the server's time.
                answer.latest = self.now;
                let what = What::Connected;
                let news = News { number, what };
                self.seeds.take(news, &mut self.swarm, self.now);
            }
            let range = &answer.order.part.range;
            let left = range.end - range.start - answer.sent;
            let some = match answer.server {
                Server::Down(until) if self.now < until => {
                    let what = What::Failed(Fault::Unreachable, None);
                    let news = News { number, what };
                    self.seeds.take(news, &mut self.swarm, self.now);
                    continue;
                }
                Server::Good | Server::Down(_) | Server::Queue(_) | Server::Busy(_) => left,
                Server::Steady(bytes) => bytes.min(left),
                Server::Almost(bytes, _) if left > 4 * KIB => bytes.min(left - 4 * KIB),
                Server::Trickle(first, _) if answer.sent < first => (first - answer.sent).min(left),
                Server::Trickle(_, pause) | Server::Almost(_, pause)
                    if self.now - answer.latest >= pause =>
                {
                    1
                }
                Server::Trickle(..) | Server::Almost(..) => {
                    self.answers.push(answer);
                    continue;
                }
            };
            let waited = self.now - answer.latest.max(answer.since);
            answer.latest = self.now;
            answer.sent += some;
            let what = What::Bytes(vec![0; some as usize], waited);
            let news = News { number, what };
            self.seeds.take(news, &mut self.swarm, self.now);
            if some == left {
                let what = What::Done;
                let news = News { number, what };
                self.seeds.take(news, &mut self.swarm, self.now);
            } else {
                self.answers.push(answer);
            }
        }
    }

    /// What the peers send.
    fn give(&mut self) {
        let mut sent: BTreeMap<PeerKey, Vec<Block>> = BTreeMap::new();
        let pieces = self.swarm.info().piece_count() as u32;
        for guest in &mut self.guests {
            let mut decoder = Decoder::new(Some(pieces));
            while let Ok(packet) = guest.packets.try_recv() {
                let mut input = &packet.bytes[..];
                while let Some(message) = decoder.decode(&mut input).expect("a message") {
                    if let Message::Request(block) = message {
                        guest.asks += 1;
                        if guest.is_honest {
                            sent.entry(guest.key).or_default().push(block);
                        }
                    }
                }
            }
        }
        for (key, blocks) in sent {
            for block in blocks {
                let zeros = [0; BLOCK_SIZE as usize];
                let message = Message::Piece {
                    index: block.index,
                    begin: block.begin,
                    data: &zeros[..block.length as usize],
                };
                self.hear(key, &[message]);
            }
        }
    }

    /// Lets that much time go by.
    fn pass(&mut self, time: Duration) {
        let until = self.now + time;
        while self.now < until {
            self.step();
        }
    }

    /// Goes on until all that is wanted is here, and says when that was.
    fn finish(&mut self, limit: Duration) -> Duration {
        while !self.swarm.is_complete() {
            assert!(
                self.now < limit,
                "not after {limit:?}: requests {:?}, peers {:?}, {:#?}",
                self.asks,
                self.guests.iter().map(|g| g.asks).collect::<Vec<_>>(),
                self.seeds.infos(self.now)
            );
            self.step();
        }
        self.now
    }
}

/// What the README says: so long somebody who has nothing to do waits at
/// most because of web seeds that send next to nothing.
fn bound(slow: u32) -> Duration {
    Timing::default().request * 2 * slow
}

/// For good servers and peers to do their part.
const MOMENT: Duration = Duration::from_secs(20);

#[test]
fn two_that_trickle_do_not_keep_a_good_one_from_the_only_piece() {
    for piece in [64 * KIB, 4 * MIB] {
        let servers = [TRICKLE, TRICKLE, Server::Good];
        let mut scene = Scene::new(piece, &[(piece, true)], &servers);
        scene.finish(bound(2) + MOMENT);
        assert!(scene.asks[2] > 0);
    }
}

#[tokio::test]
async fn two_that_trickle_do_not_keep_a_peer_from_the_only_piece() {
    for piece in [64 * KIB, 4 * MIB] {
        for after in [0, 25] {
            let mut scene = Scene::new(piece, &[(piece, true)], &[TRICKLE; 2]);
            scene.pass(Duration::from_secs(after));
            scene.join(true);
            scene.finish(bound(2) + MOMENT);
            assert!(scene.guests[0].asks > 0);
        }
    }
}

const HOUR: Duration = Duration::from_secs(60 * 60);

#[tokio::test]
async fn a_peer_that_comes_after_a_long_time_does_not_wait_for_longer() {
    let quiet = Server::Trickle(0, Duration::from_secs(29));
    // The last one sends so much that it may keep a piece for longer, but not
    // from a peer.
    for (server, piece) in [
        (TRICKLE, 4 * MIB),
        (quiet, 4 * MIB),
        (Server::Steady(150), 64 * MIB),
    ] {
        for hours in [1, 6, 48] {
            let servers = [server, server];
            let mut scene = Scene::new(piece, &[(piece, true)], &servers);
            scene.pass(HOUR * hours);
            assert!(!scene.swarm.is_complete());
            scene.join(true);
            scene.finish(HOUR * hours + bound(2) + MOMENT);
        }
    }
}

#[test]
fn a_web_seed_that_was_away_for_a_long_time_does_not_wait_for_longer() {
    let quiet = Server::Trickle(0, Duration::from_secs(29));
    for server in [TRICKLE, quiet] {
        for hours in [1, 6, 24] {
            let servers = [server, server, Server::Down(HOUR * hours)];
            let mut scene = Scene::new(4 * MIB, &[(4 * MIB, true)], &servers);
            scene.pass(HOUR * hours);
            // Until then nobody knows that it is back.
            while let WebSeedState::Resting { .. } = scene.seeds.infos(scene.now)[2].state {
                scene.step();
            }
            assert!(scene.now <= HOUR * (hours + 1));
            scene.finish(scene.now + bound(2) + MOMENT);
        }
    }
}

/// What the README says of web seeds that send 16 KiB a minute and more, but
/// less than 64: so long each keeps a megabyte at most, after others have had
/// it for nothing.
const LONGEST: Duration = Duration::from_secs(128 * 60);

#[tokio::test]
async fn the_longer_turns_have_an_end_as_well() {
    let almost = Server::Almost(150, Duration::from_secs(29));
    // Peers that never send, one after another.
    let mut scene = Scene::new(MIB, &[(MIB, true)], &[almost; 2]);
    for _ in 0..200 {
        scene.join(false);
        scene.pass(Duration::from_secs(600));
    }
    assert!(!scene.swarm.is_complete());
    scene.join(true);
    let since = scene.now;
    scene.finish(since + LONGEST * 2 + MOMENT);

    // The same with a web seed that fails again and again.
    for hours in [6, 48] {
        let servers = [almost, almost, Server::Down(HOUR * hours)];
        let mut scene = Scene::new(MIB, &[(MIB, true)], &servers);
        scene.pass(HOUR * hours);
        assert!(!scene.swarm.is_complete());
        scene.finish(HOUR * (hours + 1) + LONGEST * 2 + MOMENT);
    }
}

#[tokio::test]
async fn one_small_file_of_a_large_torrent_is_not_held_up() {
    let files = [(5 * MIB, false), (100 * KIB, true), (7 * MIB, false)];
    for (servers, has_peer) in [
        (&[TRICKLE, TRICKLE, Server::Good][..], true),
        (&[TRICKLE, TRICKLE, Server::Good], false),
        (&[TRICKLE, TRICKLE], true),
    ] {
        let mut scene = Scene::new(2 * MIB, &files, servers);
        if has_peer {
            scene.join(true);
        }
        scene.finish(bound(2) + MOMENT);
    }
}

#[tokio::test]
async fn however_many_trickle_the_bound_holds() {
    let quiet = Duration::from_secs(29);
    let burst = 48 * KIB;
    for server in [
        TRICKLE,
        // Silent for nearly as long as the client allows.
        Server::Trickle(0, quiet),
        // Fast at first, so that the picker takes it for better than others.
        Server::Trickle(burst, STEP),
    ] {
        for (slow, has_peer) in [(3, false), (31, false), (3, true), (31, true)] {
            let mut servers = vec![server; slow as usize];
            if !has_peer {
                servers.push(Server::Good);
            }
            let mut scene = Scene::new(MIB, &[(MIB, true)], &servers);
            if has_peer {
                scene.join(true);
            }
            scene.finish(bound(slow) + MOMENT);
        }
    }
}

#[test]
fn one_that_begins_with_a_burst_has_a_stretch_more() {
    let quiet = Duration::from_secs(29);
    for (slow, burst) in [(31, LEAST - 1), (8, 1020 * KIB)] {
        let mut servers = vec![Server::Trickle(burst, quiet); slow as usize];
        servers.push(Server::Good);
        let mut scene = Scene::new(MIB, &[(MIB, true)], &servers);
        scene.finish(bound(slow) * 2 + MOMENT);
    }
}

#[test]
fn web_seeds_at_busy_hosts_do_not_take_the_connection_from_one_another() {
    // Any two that take turns would begin to wait anew each time.
    for wait in [1, 10, 100] {
        let wait = Duration::from_secs(wait);
        for count in [1, 2, 6] {
            let servers = vec![Server::Queue(wait); count as usize];
            let mut scene = Scene::new(64 * KIB, &[(64 * KIB, true)], &servers);
            // Each time they wait twice as long, and each of them does.
            scene.finish(wait * 4 * count + MOMENT);
        }
    }
}

/// So many files of the same length, all of them wanted.
fn files(count: u64, length: u64) -> Vec<(u64, bool)> {
    vec![(length, true); count as usize]
}

#[test]
fn web_seeds_at_busy_hosts_get_a_piece_of_several_files_done() {
    // Each file is a request of its own, and so it has to wait anew for each.
    for wait in [1, 2, 60] {
        let wait = Duration::from_secs(wait);
        for (count, parts) in [(1, 2), (2, 2), (2, 8), (3, 2), (2, 32)] {
            let servers = vec![Server::Queue(wait); count as usize];
            let files = files(parts, 512 * KIB / parts);
            let mut scene = Scene::new(512 * KIB, &files, &servers);
            // Until each may wait for long enough, and then once for each
            // file.
            let limit = wait * 4 * count + wait * parts as u32;
            scene.finish(limit + MOMENT);
        }
    }
}

#[test]
fn a_torrent_of_many_files_gets_done_at_two_busy_hosts() {
    let wait = Duration::from_secs(1);
    let mut scene = Scene::new(256 * KIB, &files(40, 300 * KIB), &[Server::Queue(wait); 2]);
    // As if all began anew with each piece.
    scene.finish((wait * 8 + wait * 2) * 47 + MOMENT);
}

#[test]
fn one_whose_host_is_never_free_does_not_stop_one_that_only_has_to_wait() {
    let wait = Duration::from_secs(1);
    let servers = [Server::Busy(HOUR * 1000), Server::Queue(wait)];
    for parts in [1, 2, 8] {
        let files = files(parts, 512 * KIB / parts);
        let mut scene = Scene::new(512 * KIB, &files, &servers);
        scene.finish(wait * 8 + wait * parts as u32 + MOMENT);
        assert_eq!(scene.seeds.infos(scene.now)[0].downloaded, 0);
    }
}

#[test]
fn one_whose_host_is_free_again_does_not_wait_for_one_whose_host_is_not() {
    let forever = Server::Busy(HOUR * 1000);
    for minutes in [1, 30, 600] {
        let busy = Duration::from_secs(minutes * 60);
        for others in [1, 4] {
            let mut servers = vec![forever; others];
            servers.push(Server::Busy(busy));
            let mut scene = Scene::new(64 * KIB, &[(64 * KIB, true)], &servers);
            // The others can all have their turn before it.
            let turn = busy.min(LONGEST_QUEUE);
            scene.finish(busy + turn * others as u32 + MOMENT);
        }
    }
}

#[test]
fn whoever_waits_for_long_but_not_for_ever_keeps_another_for_so_long_per_file() {
    let long = Server::Queue(LONGEST_QUEUE - MOMENT);
    for minutes in [1, 20, 40, 60, 90] {
        let busy = Duration::from_secs(minutes * 60);
        for (others, parts) in [(1, 1), (1, 4), (3, 4)] {
            let mut servers = vec![long; others];
            servers.push(Server::Busy(busy));
            let files = files(parts, 64 * KIB);
            let mut scene = Scene::new(64 * KIB * parts, &files, &servers);
            let turn = LONGEST_QUEUE * parts as u32;
            scene.finish(busy + turn * others as u32 + MOMENT);
        }
    }
}

#[test]
fn a_megabyte_from_one_that_is_just_not_slow_takes_half_an_hour_at_most() {
    // Sixteen times what has to come in a minute, a little at a time.
    let mut answers = vec![Server::Steady(LEAST / 120 + 1); 2];
    answers.push(Server::Good);
    let mut scene = Scene::new(MIB, &[(MIB, true)], &answers);
    scene.finish(Timing::default().request * 32);
    // Nobody was sent away.
    let infos = scene.seeds.infos(scene.now);
    let is_resting = |info: &WebSeedInfo| matches!(info.state, WebSeedState::Resting { .. });
    assert!(!infos.iter().any(is_resting), "{infos:#?}");
}

/// A little less than has to come in a minute.
const SLOW: Server = Server::Steady(500);

/// How long one of those needs for a megabyte.
const ALONE: Duration = Duration::from_secs(1049);

#[test]
fn web_seeds_that_are_all_slow_get_a_piece_done() {
    // Longer than they ever rest, so they do take it from one another.
    let mut scene = Scene::new(4 * MIB, &[(4 * MIB, true)], &[SLOW; 3]);
    scene.finish(20 * 4 * ALONE);
}

#[tokio::test]
async fn a_slow_web_seed_is_not_stopped_by_peers_that_never_send() {
    let mut scene = Scene::new(MIB, &[(MIB, true)], &[SLOW]);
    for _ in 0..200 {
        // Each is sent away when it has not answered three times.
        scene.join(false);
        for _ in 0..240 {
            scene.step();
        }
        if scene.swarm.is_complete() {
            assert!(scene.now < 20 * ALONE, "{:?}", scene.now);
            return;
        }
    }
    panic!("not done: {:#?}", scene.seeds.infos(scene.now));
}

#[tokio::test]
async fn nobody_has_nothing_to_do_for_longer_in_a_torrent_of_many_pieces() {
    let quiet = Server::Trickle(0, Duration::from_secs(29));
    for server in [TRICKLE, quiet, Server::Trickle(17 * KIB, STEP)] {
        for (slow, piece, pieces) in [(2, 16, 200), (8, 256, 40), (31, 16, 200), (31, 256, 40)] {
            for has_peer in [false, true] {
                let mut servers = vec![server; slow as usize];
                if !has_peer {
                    servers.push(Server::Good);
                }
                let length = piece * KIB * pieces;
                let mut scene = Scene::new(piece * KIB, &[(length, true)], &servers);
                if has_peer {
                    scene.join(true);
                }
                let (mut asks, mut since) = (0, scene.now);
                while !scene.swarm.is_complete() {
                    scene.step();
                    let now = match has_peer {
                        true => scene.guests[0].asks,
                        false => scene.asks[slow as usize],
                    };
                    if now != asks {
                        (asks, since) = (now, scene.now);
                    }
                    assert!(
                        scene.now - since <= bound(slow) + MOMENT,
                        "{server:?}, {slow} slow, {pieces} of {piece} KiB: {:#?}",
                        scene.seeds.infos(scene.now)
                    );
                }
                // They had one turn before the good one, and no other.
                assert!(scene.now <= bound(slow) / 2, "{:?}", scene.now);
            }
        }
    }
}
