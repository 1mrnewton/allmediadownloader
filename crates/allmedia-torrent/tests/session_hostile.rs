//! Sessions among peers that lie, say nothing, or want too much.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod storage_support;
#[path = "session/stranger.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod stranger;
#[path = "session/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use allmedia_torrent::peer::{Bitfield, Block, ExtendedHandshake, Handshake, Message, Reserved};
use allmedia_torrent::session::{
    PeerSource, Session, SessionConfig, TorrentHandle, TorrentRequest, TorrentState, TorrentStats,
};
use allmedia_torrent::storage::{CheckProgress, Error, Layout, MemoryStorage, Selection, Storage};
use allmedia_torrent::{InfoHash, PeerId};
use storage_support::{Folder, Torrent};
use stranger::{FAST, Stranger, Strangers, babbles, lies, never_answers};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};

const MIB: usize = 1024 * KIB;

/// Long enough for whatever has to happen soon.
const SOON: Duration = LIMIT;

fn impatient() -> SessionConfig {
    let mut config = config();
    config.timing.request = Duration::from_millis(500);
    config.timing.useless = Duration::from_millis(500);
    config
}

/// Stops one of several sessions.
async fn stop_one(session: Session) {
    timeout(LIMIT, session.stop()).await.unwrap();
}

/// What the process has in memory, as the system sees it.
#[cfg(unix)]
fn resident() -> usize {
    let id = std::process::id().to_string();
    let mut ps = std::process::Command::new("ps");
    let output = ps.args(["-o", "rss=", "-p", &id]).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    text.trim().parse::<usize>().unwrap() * KIB
}

#[tokio::test]
async fn a_download_among_bad_peers() {
    let torrent = Torrent::single("film.mkv", 64 * KIB, 8 * MIB);
    let info_hash = torrent.info.info_hash();
    let (giver, _, _folder) = seed(&torrent, |request| request.up = rate(3 * MIB)).await;
    let liar = Strangers::start(info_hash, FAST, lies).await;
    let silent = Strangers::start(info_hash, FAST, never_answers).await;
    let babbler = Strangers::start(info_hash, FAST, babbles).await;

    let folder = Folder::new();
    // Not less, or a busy machine makes the good one look silent, and then its
    // pieces are not asked for again for half a minute.
    let mut config = impatient();
    config.timing.request = Duration::from_secs(5);
    let taker = Session::start(config).await.unwrap();
    let mut request = request(&torrent, &folder);
    request.peers = vec![
        liar.address,
        silent.address,
        babbler.address,
        address(&giver),
    ];
    let taken = taker.add(request).unwrap();

    // One that opens 200 connections, and does so again when they are closed.
    let mut crowd = JoinSet::new();
    let there = address(&taker);
    for number in 0..200 {
        crowd.spawn(async move {
            loop {
                if let Some(peer) = Stranger::connect(there, info_hash, FAST).await {
                    match number % 3 {
                        0 => never_answers(peer).await,
                        1 => babbles(peer).await,
                        _ => lies(peer).await,
                    }
                }
                sleep(Duration::from_millis(20)).await;
            }
        });
    }

    let mut most = (0, 0, 0);
    loop {
        let stats = taken.stats();
        #[cfg(unix)]
        let resident = resident();
        #[cfg(not(unix))]
        let resident = 0;
        most = (
            most.0.max(stats.buffered),
            most.1.max(resident),
            most.2.max(stats.peers),
        );
        if stats.is_complete {
            break;
        }
        let failed = matches!(
            timeout(Duration::from_millis(50), taken.wait()).await,
            Ok(Err(_))
        );
        assert!(!failed, "{stats:?}");
    }
    downloaded(&taken).await;
    let stats = taken.stats();
    println!(
        "{} KiB buffered, {} MiB resident, {} peers at most; {} KiB wasted",
        most.0 / KIB,
        most.1 / MIB,
        most.2,
        stats.wasted / 1024
    );
    assert!(most.0 < 32 * MIB && most.1 < 400 * MIB);
    // Eight that came from the one address, and those we dialled.
    assert!(most.2 <= 12, "{}", most.2);
    // Whoever is found out is not dialled again.
    assert_eq!((liar.connections(), babbler.connections()), (1, 1));
    crowd.shutdown().await;
    drop((liar, silent, babbler));
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

/// A session with a torrent in memory of which it has every piece, or none.
async fn host(torrent: &Torrent, is_full: bool, config: SessionConfig) -> Session {
    let storage = MemoryStorage::new(&torrent.info, Selection::all()).unwrap();
    if is_full {
        torrent.fetch_wanted(&storage);
    }
    let session = Session::start(config).await.unwrap();
    let request = TorrentRequest::new(metainfo(torrent, &[]), Arc::new(storage));
    let handle = session.add(request).unwrap();
    // The door opens after the check.
    until(&handle, "checked", |stats| stats.bytes_wanted > 0).await;
    session
}

fn stats(session: &Session) -> TorrentStats {
    session.torrents()[0].stats()
}

#[tokio::test]
async fn whoever_asks_for_something_else_gets_no_answer() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let session = host(&torrent, true, config()).await;
    let handshake = Handshake {
        reserved: Reserved::NONE,
        info_hash: InfoHash::of(b"unknown"),
        peer_id: allmedia_torrent::PeerId::random().unwrap(),
    };
    let unknown = handshake.to_bytes();
    let nonsense = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec();
    // The hash is enough to be turned away.
    for bytes in [unknown.to_vec(), unknown[..48].to_vec(), nonsense] {
        let mut socket = TcpStream::connect(address(&session)).await.unwrap();
        socket.write_all(&bytes).await.unwrap();
        let mut answer = Vec::new();
        let end = timeout(SOON, socket.read_to_end(&mut answer)).await;
        // The end can be a reset: not all that was sent has been read.
        let _ = end.unwrap();
        assert!(answer.is_empty());
    }
    // A paused torrent is not there for others.
    let handle = &session.torrents()[0];
    handle.pause().await.unwrap();
    let info_hash = torrent.info.info_hash();
    let there = address(&session);
    assert!(Stranger::connect(there, info_hash, FAST).await.is_none());
    handle.resume().await.unwrap();
    assert!(Stranger::connect(there, info_hash, FAST).await.is_some());
    stop([session]).await;
}

#[tokio::test]
async fn those_who_say_nothing_do_not_keep_others_out() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let mut config = config();
    config.timing.connect = Duration::from_millis(500);
    let session = host(&torrent, true, config).await;
    let there = address(&session);
    let mut silent = Vec::new();
    for _ in 0..200 {
        silent.push(TcpStream::connect(there).await.unwrap());
    }
    // Their time is up at some point.
    let info_hash = torrent.info.info_hash();
    let get_in = async { while Stranger::connect(there, info_hash, FAST).await.is_none() {} };
    timeout(LIMIT, get_in).await.unwrap();
    stop([session]).await;
}

#[tokio::test]
async fn two_hundred_idle_connections_get_eight_places() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let session = host(&torrent, true, impatient()).await;
    let (there, info_hash) = (address(&session), torrent.info.info_hash());
    let mut crowd = JoinSet::new();
    for _ in 0..200 {
        crowd.spawn(async move {
            if let Some(peer) = Stranger::connect(there, info_hash, FAST).await {
                never_answers(peer).await;
            }
        });
    }
    // They all have everything, as we do. So none of them stays for long.
    let mut most = 0;
    while !crowd.is_empty() {
        most = most.max(stats(&session).peers);
        while crowd.try_join_next().is_some() {}
        sleep(Duration::from_millis(1)).await;
    }
    assert!(most <= 8, "{most}");

    stop([session]).await;

    // These want something, one day, and ask for nothing. As long as they
    // have their chance they stay; after that the oldest makes room.
    for useless in [Duration::from_secs(3_600), Duration::ZERO] {
        let mut config = config();
        config.timing.useless = useless;
        let session = host(&torrent, true, config).await;
        let there = address(&session);
        let mut idle = Vec::new();
        for number in 1..=8 {
            let mut peer = Stranger::connect(there, info_hash, FAST).await.unwrap();
            peer.say(Message::HaveNone).await;
            idle.push(peer);
            let handle = &session.torrents()[0];
            until(handle, "one more", |stats| stats.peers == number).await;
        }
        let mut late = Stranger::connect(there, info_hash, FAST).await.unwrap();
        let loser = match useless.is_zero() {
            true => &mut idle[0],
            false => &mut late,
        };
        assert!(loser.is_closed_within(LIMIT).await);
        until(&session.torrents()[0], "full", |stats| stats.peers == 8).await;
        stop([session]).await;
    }
}

#[tokio::test]
async fn breaking_the_protocol_ends_the_connection() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let block = |index, begin, length| Block {
        index,
        begin,
        length,
    };
    let bad: Vec<Vec<Message<'static>>> = vec![
        // Past the end of a piece, of the last piece, and of the torrent.
        vec![
            Message::Interested,
            Message::Request(block(0, 24 * 1024, 16 * 1024)),
        ],
        vec![
            Message::Interested,
            Message::Request(block(3, 0, 16 * 1024)),
        ],
        vec![
            Message::Interested,
            Message::Request(block(9, 0, 16 * 1024)),
        ],
        // A block nobody asked for.
        vec![Message::Piece {
            index: 0,
            begin: 0,
            data: &[1; 16 * 1024],
        }],
        // Pieces twice, or of another torrent.
        vec![Message::HaveAll, Message::HaveNone],
        vec![Message::Bitfield(&[255; 40])],
        vec![Message::Have(4)],
    ];
    for messages in bad {
        // A new one each time, or the address would be kept out.
        let session = host(&torrent, true, config()).await;
        let there = address(&session);
        let mut peer = Stranger::connect(there, torrent.info.info_hash(), FAST)
            .await
            .unwrap();
        for message in &messages {
            peer.say(*message).await;
        }
        assert!(peer.is_closed_within(SOON).await, "{messages:?}");
        assert_eq!(stats(&session).uploaded, 0);
        stop([session]).await;
    }
    // A length no message has.
    let session = host(&torrent, true, config()).await;
    let mut peer = Stranger::connect(address(&session), torrent.info.info_hash(), FAST)
        .await
        .unwrap();
    peer.socket.write_all(&[255; 64]).await.unwrap();
    assert!(peer.is_closed_within(SOON).await);
    stop([session]).await;
}

#[tokio::test]
async fn an_address_with_too_many_offences_is_kept_out() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let session = host(&torrent, true, config()).await;
    let (there, info_hash) = (address(&session), torrent.info.info_hash());
    // It is answered, because the listener does not know, and cut off though
    // it has done nothing yet. How often it takes depends on how much time
    // passes in between.
    let mut offences = 0;
    loop {
        if let Some(mut peer) = Stranger::connect(there, info_hash, FAST).await {
            peer.say(Message::HaveNone).await;
            if peer.is_closed_within(Duration::from_millis(300)).await {
                break;
            }
            peer.socket.write_all(&[255; 64]).await.unwrap();
            assert!(peer.is_closed_within(LIMIT).await);
            offences += 1;
        }
        assert!(offences < 10);
    }
    assert!(offences >= 3, "{offences}");
    stop([session]).await;
}

#[tokio::test]
async fn whoever_connects_and_breaks_the_protocol_is_not_dialled_again() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let info_hash = torrent.info.info_hash();
    let id = allmedia_torrent::PeerId::random().unwrap();
    let mut config = config();
    // Nothing is dialled a second time while the test runs.
    config.timing.redial = LIMIT * 60;
    let session = host(&torrent, false, config).await;
    let handle = session.torrents().remove(0);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let there = [listener.local_addr().unwrap()];
    let greet = |socket| Stranger::greet_as(id, socket, info_hash, FAST);
    let offend = async |session: &Session| {
        let socket = TcpStream::connect(address(session)).await.unwrap();
        let mut peer = greet(socket).await.unwrap();
        peer.socket.write_all(&[255; 64]).await.unwrap();
        assert!(peer.is_closed_within(LIMIT).await);
    };

    // The caller knows where it is, and it was found there.
    handle.add_peers(PeerSource::Caller, there).await.unwrap();
    let peer = greet(listener.accept().await.unwrap().0).await.unwrap();
    until(&handle, "connected", |stats| stats.peers == 1).await;
    drop(peer);
    let stats = until(&handle, "gone", |stats| stats.peers == 0).await;
    assert_eq!(stats.addresses, 1);
    offend(&session).await;
    // Banned addresses do not count.
    until(&handle, "banned", |stats| stats.addresses == 0).await;
    stop([session]).await;

    // Or it is found there afterwards.
    let session = host(&torrent, false, self::config()).await;
    let handle = session.torrents().remove(0);
    offend(&session).await;
    handle.add_peers(PeerSource::Tracker, there).await.unwrap();
    let mut peer = greet(listener.accept().await.unwrap().0).await.unwrap();
    assert!(peer.is_closed_within(LIMIT).await);
    until(&handle, "banned", |stats| stats.addresses == 0).await;
    stop([session]).await;
}

#[tokio::test]
async fn one_that_asks_for_everything_and_reads_nothing() {
    let torrent = Torrent::single("a", 256 * KIB, 16 * MIB);
    let session = host(&torrent, true, config()).await;
    let info_hash = torrent.info.info_hash();
    let mut peers = Vec::new();
    for _ in 0..6 {
        let mut peer = Stranger::connect(address(&session), info_hash, FAST)
            .await
            .unwrap();
        peer.say(Message::HaveNone).await;
        peer.say(Message::Interested).await;
        peer.hear(|message| matches!(message, Message::Unchoke).then_some(()))
            .await
            .unwrap();
        for index in 0..64 {
            for number in 0..16 {
                let length = 16 * 1024;
                let begin = number * length;
                let block = Block {
                    index,
                    begin,
                    length,
                };
                peer.say(Message::Request(block)).await;
            }
        }
        peers.push(peer);
        if peers.len() == 5 {
            // The slots are full: four, and one on trial.
            break;
        }
    }
    let mut most = 0;
    for _ in 0..40 {
        sleep(Duration::from_millis(50)).await;
        most = most.max(stats(&session).buffered);
    }
    println!("{} KiB buffered for {} peers", most / KIB, peers.len());
    assert!(most < 5 * 512 * KIB, "{most}");
    // Those who read get what they asked for.
    let mut last = peers.pop().unwrap();
    let mut left = 64 * 16;
    let all = last.hear(|message| match message {
        Message::Piece { index, begin, data } => {
            let length = data.len() as u32;
            let block = Block {
                index,
                begin,
                length,
            };
            assert!(data == torrent.data_of(block));
            left -= 1;
            (left == 0).then_some(())
        }
        Message::Choke | Message::Reject(_) => panic!("{message:?}"),
        _ => None,
    });
    timeout(LIMIT, all).await.unwrap().unwrap();
    stop([session]).await;
}

/// A storage that takes its time.
#[derive(Debug)]
struct Slow(MemoryStorage);

impl Storage for Slow {
    fn layout(&self) -> &Layout {
        self.0.layout()
    }

    fn have(&self) -> Bitfield {
        self.0.have()
    }

    fn wanted(&self) -> Bitfield {
        self.0.wanted()
    }

    fn set_selection(&self, selection: Selection) -> Result<(), Error> {
        self.0.set_selection(selection)
    }

    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), Error> {
        std::thread::sleep(Duration::from_millis(4));
        self.0.write_block(block, data)
    }

    fn read_block(&self, block: Block) -> Result<Vec<u8>, Error> {
        self.0.read_block(block)
    }

    fn verify(&self, piece: u32) -> Result<bool, Error> {
        self.0.verify(piece)
    }

    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        self.0.check(progress, cancel)
    }
}

#[tokio::test]
async fn a_slow_disk_makes_the_peers_wait() {
    let torrent = Torrent::single("a", 64 * KIB, 12 * MIB);
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let mut config = config();
    config.disk_queue = 512 * KIB;
    let taker = Session::start(config).await.unwrap();
    let slow: Arc<dyn Storage> = Arc::new(Slow(
        MemoryStorage::new(&torrent.info, Selection::all()).unwrap(),
    ));
    let mut request = TorrentRequest::new(metainfo(&torrent, &[]), slow);
    request.peers.push(address(&giver));
    let taken = taker.add(request).unwrap();
    let mut most = 0;
    let end = Instant::now() + LIMIT;
    while !taken.stats().is_complete {
        most = most.max(taken.stats().buffered);
        sleep(Duration::from_millis(1)).await;
        assert!(Instant::now() < end, "{:?}", taken.stats());
    }
    println!("{} KiB buffered", most / KIB);
    // Twice the queue, what one look at the peers brings in, and the rest.
    assert!(most < 4 * MIB, "{most}");
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_peer_that_claims_to_listen_everywhere_keeps_nobody_out() {
    let torrent = Torrent::single("a", 32 * KIB, MIB);
    let info_hash = torrent.info.info_hash();
    let taker = host(&torrent, false, config()).await;
    let taken = taker.torrents().remove(0);
    let extended = FAST.with_extension_protocol();
    let mut hostile = Stranger::connect(address(&taker), info_hash, extended)
        .await
        .unwrap();
    // More ports than there are places in the book, in one packet.
    let mut bytes = Vec::new();
    for port in 20_000..22_100 {
        let hello = ExtendedHandshake {
            port: Some(port),
            ..ExtendedHandshake::default()
        };
        let payload = hello.to_bytes();
        let message = Message::Extended {
            id: 0,
            payload: &payload,
        };
        message.encode_into(&mut bytes);
    }
    // The answer to this comes when all that is read.
    Message::Interested.encode_into(&mut bytes);
    hostile.socket.write_all(&bytes).await.unwrap();
    hostile
        .hear(|message| matches!(message, Message::Unchoke).then_some(()))
        .await
        .unwrap();
    until(&taken, "known", |stats| stats.addresses > 0).await;
    assert_eq!(taken.stats().addresses, 1);

    // It is still there when a tracker names a good one.
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let good = [address(&giver)];
    taken.add_peers(PeerSource::Tracker, good).await.unwrap();
    downloaded(&taken).await;
    drop(hostile);
    stop([giver, taker]).await;
}

/// What somebody does who has claimed to be where a good peer is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fate {
    Stays,
    Leaves,
    BreaksTheRules,
}

/// Connects, says that it listens at `port`, and waits until that was heard.
async fn claimant(session: &Session, info_hash: InfoHash, port: u16) -> Stranger {
    let extended = FAST.with_extension_protocol();
    let peer = Stranger::connect(address(session), info_hash, extended).await;
    let mut peer = peer.unwrap();
    let hello = ExtendedHandshake {
        port: Some(port),
        ..ExtendedHandshake::default()
    };
    let payload = hello.to_bytes();
    let hello = Message::Extended {
        id: 0,
        payload: &payload,
    };
    peer.say(hello).await;
    peer.say(Message::Interested).await;
    peer.hear(|message| matches!(message, Message::Unchoke).then_some(()))
        .await
        .unwrap();
    peer
}

/// Gives the stranger back if it is still there.
async fn meet(fate: Fate, mut peer: Stranger, taken: &TorrentHandle) -> Option<Stranger> {
    match fate {
        Fate::Stays => return Some(peer),
        Fate::Leaves => drop(peer),
        Fate::BreaksTheRules => {
            peer.socket.write_all(&[255; 64]).await.unwrap();
            assert!(peer.is_closed_within(LIMIT).await);
        }
    }
    until(taken, "alone", |stats| stats.peers == 0).await;
    None
}

const FATES: [Fate; 3] = [Fate::Stays, Fate::Leaves, Fate::BreaksTheRules];

#[tokio::test]
async fn a_claim_that_comes_first_does_not_keep_a_good_peer_out() {
    let torrent = Torrent::single("a", 32 * KIB, 200 * KIB);
    let info_hash = torrent.info.info_hash();
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let there = address(&giver);
    for source in [PeerSource::Tracker, PeerSource::Caller] {
        for fate in FATES {
            let mut config = config();
            // The good peer has one chance, and no luck later.
            config.timing.redial = LIMIT * 60;
            let taker = host(&torrent, false, config).await;
            let taken = taker.torrents().remove(0);
            let stranger = claimant(&taker, info_hash, there.port()).await;
            until(&taken, "claimed", |stats| stats.addresses == 1).await;
            let stranger = meet(fate, stranger, &taken).await;
            let known = usize::from(fate != Fate::BreaksTheRules);
            until(&taken, "settled", |stats| stats.addresses == known).await;

            println!("{source:?}, {fate:?}");
            taken.add_peers(source, [there]).await.unwrap();
            downloaded(&taken).await;
            // Now the stranger can do what it likes.
            if let Some(stranger) = stranger {
                meet(Fate::BreaksTheRules, stranger, &taken).await;
            }
            assert_eq!(taken.stats().addresses, 1);
            stop_one(taker).await;
        }
    }
    stop([giver]).await;
}

#[tokio::test]
async fn a_claim_that_comes_later_does_not_keep_a_good_peer_out() {
    let torrent = Torrent::single("a", 32 * KIB, 200 * KIB);
    let info_hash = torrent.info.info_hash();
    let (giver, given, _folder) = seed(&torrent, |_| {}).await;
    let there = address(&giver);
    for fate in FATES {
        // The good peer is not there yet when the tracker names it.
        given.pause().await.unwrap();
        let taker = host(&torrent, false, config()).await;
        let taken = taker.torrents().remove(0);
        let source = PeerSource::Tracker;
        taken.add_peers(source, [there]).await.unwrap();
        until(&taken, "known", |stats| stats.addresses == 1).await;
        let stranger = claimant(&taker, info_hash, there.port()).await;
        let stranger = meet(fate, stranger, &taken).await;
        assert_eq!(taken.stats().addresses, 1);

        println!("{fate:?}");
        given.resume().await.unwrap();
        downloaded(&taken).await;
        drop(stranger);
        stop_one(taker).await;
    }
    stop([giver]).await;
}

#[tokio::test]
async fn attempts_that_take_long_do_not_break_the_limit() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let info_hash = torrent.info.info_hash();
    let mut config = config();
    config.max_peers = 4;
    config.timing.connect = LIMIT;
    // Nobody has to make room for others.
    config.timing.useless = LIMIT * 10;
    let session = host(&torrent, false, config).await;
    let handle = session.torrents().remove(0);

    // Four that are dialled and take their time to answer,
    let mut slow = Vec::new();
    for _ in 0..4 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = [listener.local_addr().unwrap()];
        handle.add_peers(PeerSource::Tracker, there).await.unwrap();
        slow.push(listener.accept().await.unwrap().0);
    }
    // and meanwhile as many as may connect to us.
    let mut quick = Vec::new();
    for number in 1..=3 {
        let peer = Stranger::connect(address(&session), info_hash, FAST).await;
        quick.push(peer.unwrap());
        until(&handle, "one more", |stats| stats.peers == number).await;
    }
    let mut closed = JoinSet::new();
    for socket in slow {
        closed.spawn(async move {
            let mut peer = Stranger::greet(socket, info_hash, FAST).await.unwrap();
            peer.is_closed_within(LIMIT * 10).await
        });
    }
    // One of them finds a place.
    for _ in 0..3 {
        let is_closed = timeout(LIMIT, closed.join_next()).await.unwrap();
        assert!(is_closed.unwrap().unwrap());
    }
    let stats = until(&handle, "full", |stats| stats.peers >= 4).await;
    assert_eq!((stats.peers, stats.addresses), (4, 4));
    drop(quick);
    closed.shutdown().await;
    stop([session]).await;
}

#[tokio::test]
async fn attempts_that_take_long_count_for_their_ip_address() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let info_hash = torrent.info.info_hash();
    let mut config = config();
    config.max_peers_per_ip = 2;
    config.timing.connect = LIMIT * 10;
    config.timing.redial = LIMIT * 60;
    let session = host(&torrent, false, config).await;
    let handle = session.torrents().remove(0);

    // A tracker names many ports of one machine. All of them are open, and
    // nobody there says a word.
    let (to_us, mut accepted) = mpsc::channel(20);
    let mut listeners = JoinSet::new();
    let mut there = Vec::new();
    for _ in 0..20 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        there.push(listener.local_addr().unwrap());
        let to_us = to_us.clone();
        listeners.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let _ = to_us.send(socket).await;
            }
        });
    }
    let source = PeerSource::Tracker;
    handle.add_peers(source, there).await.unwrap();
    let mut two = Vec::new();
    for round in 0..3 {
        for _ in 0..2 {
            let socket = timeout(LIMIT, accepted.recv()).await.unwrap();
            two.push(socket.unwrap());
        }
        // The torrent looks for more four times a second.
        let third = timeout(Duration::from_secs(1), accepted.recv()).await;
        assert!(third.is_err(), "round {round}");
        if round < 2 {
            // They are gone, and others have their turn.
            two.clear();
        }
    }
    // Nor are there more when these two are connected.
    let mut peers = Vec::new();
    for socket in two {
        peers.push(Stranger::greet(socket, info_hash, FAST).await.unwrap());
    }
    until(&handle, "connected", |stats| stats.peers == 2).await;
    let third = timeout(Duration::from_secs(1), accepted.recv()).await;
    assert!(third.is_err());
    // Those that connect to us are counted for themselves.
    let peer = Stranger::connect(address(&session), info_hash, FAST).await;
    peers.push(peer.unwrap());
    until(&handle, "one more", |stats| stats.peers == 3).await;
    drop(peers);
    listeners.shutdown().await;
    stop([session]).await;
}

/// Has nothing and gives nothing, but is there.
async fn idles(mut peer: Stranger) {
    peer.say(Message::HaveNone).await;
    while peer.say(Message::KeepAlive).await {
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn useless_peers_at_an_address_make_room_for_a_good_one_there() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let info_hash = torrent.info.info_hash();
    let mut config = config();
    config.timing.useless = Duration::from_secs(1);
    let most = config.max_peers_per_ip;
    let session = host(&torrent, false, config).await;
    let handle = session.torrents().remove(0);
    let mut idle = Vec::new();
    for _ in 0..most {
        idle.push(Strangers::start(info_hash, FAST, idles).await);
    }
    let there = idle.iter().map(|peer| peer.address);
    handle.add_peers(PeerSource::Tracker, there).await.unwrap();
    until(&handle, "full", |stats| stats.peers == most).await;
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let good = [address(&giver)];
    handle.add_peers(PeerSource::Tracker, good).await.unwrap();
    until(&handle, "complete", |stats| stats.is_complete).await;
    drop(idle);
    stop([giver, session]).await;
}

/// Has a peer with the greater id dial us while we download from it. `ours`
/// changes our side, and so many others that do nothing have connected to us
/// from the same IP address before.
async fn the_better_of_two_connections_stays(ours: impl FnOnce(&mut SessionConfig), idle: usize) {
    let torrent = Torrent::single("film.mkv", 32 * KIB, 1024 * KIB);
    let mut config_of = [1, 2].map(|number| {
        let mut config = config();
        config.peer_id = Some(PeerId::new([number; 20]));
        config.timing.connect = LIMIT;
        // Nothing but that connection leads to the end.
        config.timing.redial = LIMIT * 60;
        config.timing.useless = LIMIT * 60;
        config
    });
    ours(&mut config_of[0]);
    let [ours, theirs] = config_of;
    // The seed has the greater id, and is slow enough to be still at it when
    // it is told of us.
    let folder = Folder::new();
    torrent.save(&folder.root());
    let giver = Session::start(theirs).await.unwrap();
    let mut giving = request(&torrent, &folder);
    giving.up = rate(256 * KIB);
    let given = giver.add(giving).unwrap();
    until(&given, "seeding", |stats| stats.is_complete).await;

    let taker = host(&torrent, false, ours).await;
    let taken = taker.torrents().remove(0);
    let mut others = JoinSet::new();
    for _ in 0..idle {
        let info_hash = torrent.info.info_hash();
        let peer = Stranger::connect(address(&taker), info_hash, FAST).await;
        others.spawn(idles(peer.unwrap()));
    }
    until(&taken, "crowded", |stats| stats.peers == idle).await;
    let there = [address(&giver)];
    taken.add_peers(PeerSource::Tracker, there).await.unwrap();
    until(&taken, "downloading", |stats| stats.downloaded > 0).await;
    let there = [address(&taker)];
    given.add_peers(PeerSource::Tracker, there).await.unwrap();
    until(&given, "dialling", |stats| stats.dials == 1).await;
    // The seed's own connection stays, and the download goes on over it.
    until(&taken, "complete", |stats| {
        assert!(stats.peers <= idle + 1);
        stats.is_complete
    })
    .await;
    let peers = given.peers().await.unwrap();
    assert!(peers.iter().all(|peer| !peer.is_incoming), "{peers:?}");
    others.shutdown().await;
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_full_torrent_takes_the_better_of_two_connections_to_a_peer() {
    the_better_of_two_connections_stays(|config| config.max_peers = 1, 0).await;
}

#[tokio::test]
async fn so_does_one_with_all_the_peers_that_an_address_may_have() {
    the_better_of_two_connections_stays(|config| config.max_peers_per_ip = 8, 8).await;
}

#[tokio::test]
async fn an_address_cannot_turn_all_we_dial_into_incoming_ones() {
    let torrent = Torrent::single("a", 32 * KIB, 100 * KIB);
    let info_hash = torrent.info.info_hash();
    let mut config = config();
    config.peer_id = Some(PeerId::new([1; 20]));
    config.max_peers_per_ip = 1;
    config.timing.connect = LIMIT * 60;
    config.timing.redial = LIMIT * 60;
    config.timing.useless = LIMIT * 60;
    let session = host(&torrent, false, config).await;
    let handle = session.torrents().remove(0);
    let mut open = Vec::new();
    for number in 1..=3 {
        // We dial somebody with a greater id, and it dials us.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let there = [listener.local_addr().unwrap()];
        let source = PeerSource::Tracker;
        handle.add_peers(source, there).await.unwrap();
        let (socket, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        let id = PeerId::new([number as u8 + 1; 20]);
        let first = Stranger::greet_as(id, socket, info_hash, FAST).await;
        let mut first = first.unwrap();
        until(&handle, "connected", |stats| stats.peers == number).await;
        let socket = TcpStream::connect(address(&session)).await.unwrap();
        let second = Stranger::greet_as(id, socket, info_hash, FAST).await;
        // One of the two goes: the first one, until there are twice as many
        // as there may be.
        if number <= 2 {
            assert!(first.is_closed_within(LIMIT).await);
            open.push(second.unwrap());
        } else {
            if let Some(mut second) = second {
                assert!(second.is_closed_within(LIMIT).await);
            }
            open.push(first);
        }
        let peers = handle.peers().await.unwrap();
        let incoming = peers.iter().filter(|peer| peer.is_incoming).count();
        assert_eq!((peers.len(), incoming), (number, number.min(2)));
    }
    drop(open);
    stop([session]).await;
}

/// A storage that looks at its files until nobody wants to know any more.
#[derive(Debug)]
struct Endless(MemoryStorage);

impl Storage for Endless {
    fn layout(&self) -> &Layout {
        self.0.layout()
    }

    fn have(&self) -> Bitfield {
        self.0.have()
    }

    fn wanted(&self) -> Bitfield {
        self.0.wanted()
    }

    fn set_selection(&self, selection: Selection) -> Result<(), Error> {
        self.0.set_selection(selection)
    }

    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), Error> {
        self.0.write_block(block, data)
    }

    fn read_block(&self, block: Block) -> Result<Vec<u8>, Error> {
        self.0.read_block(block)
    }

    fn verify(&self, piece: u32) -> Result<bool, Error> {
        self.0.verify(piece)
    }

    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        while !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.0.check(progress, cancel)
    }
}

#[tokio::test]
async fn torrents_that_are_checked_hold_up_no_others() {
    let torrent = Torrent::single("a", 64 * KIB, MIB);
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let taker = host(&torrent, false, config()).await;
    let taken = taker.torrents().remove(0);
    // More than there are threads for the disk.
    let mut checked = Vec::new();
    for number in 1..=20 {
        let other = Torrent::single(&format!("other {number}"), 32 * KIB, number * KIB);
        let storage = MemoryStorage::new(&other.info, Selection::all()).unwrap();
        let endless: Arc<dyn Storage> = Arc::new(Endless(storage));
        let request = TorrentRequest::new(metainfo(&other, &[]), endless);
        checked.push(taker.add(request).unwrap());
    }
    for handle in &checked {
        let is_checking =
            |stats: &TorrentStats| matches!(stats.state, TorrentState::Checking { .. });
        until(handle, "checking", is_checking).await;
    }
    let peers = [address(&giver)];
    taken.add_peers(PeerSource::Caller, peers).await.unwrap();
    downloaded(&taken).await;
    timeout(LIMIT, taken.resume_state()).await.unwrap().unwrap();
    timeout(LIMIT, taken.stop()).await.unwrap().unwrap();
    // Those whose turn has not come can end as well.
    for handle in checked.iter().rev() {
        timeout(LIMIT, handle.pause()).await.unwrap().unwrap();
        timeout(LIMIT, handle.stop()).await.unwrap().unwrap();
    }
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_seed_that_goes_silent_is_replaced() {
    let torrent = Torrent::single("a", 32 * KIB, MIB);
    let info_hash = torrent.info.info_hash();
    let silent = Strangers::start(info_hash, FAST, never_answers).await;
    let taker = host(&torrent, false, impatient()).await;
    let taken = taker.torrents().remove(0);
    let first = [silent.address];
    taken.add_peers(PeerSource::Tracker, first).await.unwrap();
    until(&taken, "connected", |stats| stats.peers == 1).await;
    // It has all the requests when the good one comes.
    let (giver, _, _folder) = seed(&torrent, |_| {}).await;
    let second = [address(&giver)];
    taken.add_peers(PeerSource::Tracker, second).await.unwrap();
    downloaded(&taken).await;
    drop(silent);
    stop([giver, taker]).await;
}

/// Peers that know nothing but the first version of the protocol, and keep
/// to it.
#[tokio::test]
async fn plain_old_peers_are_served_and_serve() {
    let torrent = Arc::new(Torrent::single("a", 64 * KIB, MIB + 5));
    let info_hash = torrent.info.info_hash();
    let whole = Bitfield::all(torrent.info.piece_count() as u32);

    let session = host(&torrent, true, config()).await;
    let mut peer = Stranger::connect(address(&session), info_hash, Reserved::NONE)
        .await
        .unwrap();
    let theirs = peer.hear(|message| match message {
        Message::Bitfield(bytes) => Some(bytes.to_vec()),
        other => panic!("{other:?}"),
    });
    assert_eq!(theirs.await.unwrap(), whole.as_bytes());
    peer.say(Message::Interested).await;
    peer.hear(|message| matches!(message, Message::Unchoke).then_some(()))
        .await
        .unwrap();
    for block in torrent.pieces().flat_map(|piece| torrent.blocks(piece)) {
        peer.say(Message::Request(block)).await;
        let data = peer.hear(|message| match message {
            Message::Piece { index, begin, data } => {
                assert_eq!((index, begin), (block.index, block.begin));
                Some(data.to_vec())
            }
            other => panic!("{other:?}"),
        });
        assert!(data.await.unwrap() == torrent.data_of(block));
    }
    stop([session]).await;

    let source = torrent.clone();
    let gives = move |mut peer: Stranger| {
        let (torrent, whole) = (source.clone(), whole.clone());
        async move {
            peer.say(Message::Bitfield(whole.as_bytes())).await;
            peer.hear(|message| matches!(message, Message::Interested).then_some(()))
                .await
                .unwrap();
            let mut given = 0;
            peer.say(Message::Unchoke).await;
            let request = |message: Message<'_>| match message {
                Message::Request(block) => Some(block),
                _ => None,
            };
            while let Some(block) = peer.hear(request).await {
                given += 1;
                // Now and then it has enough, and forgets what was asked.
                if given % 20 == 0 {
                    peer.say(Message::Choke).await;
                    peer.say(Message::Unchoke).await;
                    continue;
                }
                let piece = Message::Piece {
                    index: block.index,
                    begin: block.begin,
                    data: torrent.data_of(block),
                };
                peer.say(piece).await;
            }
        }
    };
    let giver = Strangers::start(info_hash, Reserved::NONE, gives).await;
    let taker = host(&torrent, false, impatient()).await;
    let taken = taker.torrents().remove(0);
    let peers = [giver.address];
    taken.add_peers(PeerSource::Caller, peers).await.unwrap();
    downloaded(&taken).await;
    println!("{} bytes wasted", taken.stats().wasted);
    drop(giver);
    stop([taker]).await;
}
