//! Peers that make things up, and addresses that are named bad.

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use allmedia_torrent::dht::Dht;
use allmedia_torrent::peer::{Message, MetadataMessage};
use allmedia_torrent::pex::PexMessage;
use allmedia_torrent::session::{PeerSource, Session, TorrentRequest, TorrentState};
use allmedia_torrent::storage::{DiskStorage, Selection};
use allmedia_torrent::{InfoHash, Magnet, PeerId};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};

use crate::magnets::album;
use crate::network::{end, found, name, network, with_dht};
use crate::servers::{HttpTracker, ok};
use crate::storage_support::{Folder, Torrent};
use crate::stranger::{EXTENDED, FAST, Stranger, Strangers, THEIR_METADATA, lies};
use crate::support::*;

/// Answers up to `most` requests for details, with what `piece` gives, and
/// then says nothing any more. Counts its answers.
async fn gives_details(
    mut peer: Stranger,
    size: usize,
    most: usize,
    answers: Arc<AtomicUsize>,
    piece: impl Fn(usize) -> Vec<u8>,
) {
    let Some(hello) = peer.introduce(None, Some(size as u32)).await else {
        return;
    };
    let id = hello.extensions.id(MetadataMessage::NAME).unwrap();
    for _ in 0..most {
        let request = |message: Message<'_>| match message {
            Message::Extended {
                id: THEIR_METADATA,
                payload,
            } => match MetadataMessage::from_bytes(payload).unwrap() {
                Some(MetadataMessage::Request { piece }) => Some(piece),
                _ => None,
            },
            _ => None,
        };
        let Some(asked) = peer.hear(request).await else {
            return;
        };
        let data = piece(asked as usize);
        let answer = MetadataMessage::Data {
            piece: asked,
            total_size: Some(size as u32),
            data: &data,
        };
        let payload = &answer.to_bytes();
        if !peer.say(Message::Extended { id, payload }).await {
            return;
        }
        answers.fetch_add(1, Ordering::Relaxed);
    }
    peer.hear(|_| None::<()>).await;
}

/// Names 10,000 peers that are not there, in one message and then in many.
/// Counts how many it has named.
async fn makes_up_peers(mut peer: Stranger, number: u8, named: Arc<AtomicUsize>) {
    let Some(hello) = peer.introduce(None, None).await else {
        return;
    };
    let id = hello.extensions.id(PexMessage::NAME).unwrap();
    // Nobody listens at these, and all of them are on this machine.
    let made_up = |at: u16| {
        let [high, low] = at.to_be_bytes();
        ([127, 100 + number, high, low], 1)
    };
    let addresses = (0..10_000).flat_map(|at| {
        let (ip, port): ([u8; 4], u16) = made_up(at);
        [&ip[..], &port.to_be_bytes()].concat()
    });
    let addresses: Vec<u8> = addresses.collect();
    let mut payload = format!("d5:added{}:", addresses.len()).into_bytes();
    payload.extend(addresses);
    payload.push(b'e');
    let payload = &payload;
    peer.say(Message::Extended { id, payload }).await;
    for round in 0..200 {
        let some: Vec<SocketAddr> = (round * 50..(round + 1) * 50)
            .map(|at| made_up(at).into())
            .collect();
        if !peer.exchange(id, &some).await {
            return;
        }
        named.fetch_add(some.len(), Ordering::Relaxed);
    }
    peer.hear(|_| None::<()>).await;
}

/// Five of them, all behind one IP address.
async fn gossips(info_hash: InfoHash, named: &Arc<AtomicUsize>) -> Vec<Strangers> {
    let mut gossips = Vec::new();
    for number in 0..5 {
        let named = named.clone();
        let gossip = Strangers::start(info_hash, EXTENDED, move |peer| {
            makes_up_peers(peer, number, named.clone())
        });
        gossips.push(gossip.await);
    }
    gossips
}

/// The most attempts to reach made-up addresses that one IP address can cause:
/// 50 that lead nowhere, 20 that are under way when it is found out, and 20
/// that are broken off and made again when the details are here.
const MADE_UP: u64 = 50 + 20 + 20;

#[tokio::test]
async fn liars_cost_little_and_change_nothing() {
    let torrent = album();
    let info_hash = torrent.info.info_hash();
    let raw = torrent.info.as_bytes().to_vec();
    let size = raw.len();
    let piece_of =
        |raw: &[u8], piece: usize| raw.chunks(16 * KIB).nth(piece).unwrap_or_default().to_vec();
    let (false_answers, half_answers) =
        (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let named = Arc::new(AtomicUsize::new(0));

    let count = false_answers.clone();
    let wrong = vec![b'x'; size];
    let liar = Strangers::start(info_hash, EXTENDED, move |peer| {
        let wrong = wrong.clone();
        gives_details(peer, size, usize::MAX, count.clone(), move |at| {
            piece_of(&wrong, at)
        })
    })
    .await;
    let count = half_answers.clone();
    let right = raw.clone();
    let half = Strangers::start(info_hash, EXTENDED, move |peer| {
        let right = right.clone();
        gives_details(peer, size, 1, count.clone(), move |at| piece_of(&right, at))
    })
    .await;
    let gossips = gossips(info_hash, &named).await;

    let mut config = config();
    config.timing.connect = Duration::from_millis(300);
    let taker = Session::start(config).await.unwrap();
    let folder = Folder::new();
    let mut request = TorrentRequest::magnet_into(Magnet::new(info_hash), folder.root());
    request.peers = vec![liar.address, half.address];
    request
        .peers
        .extend(gossips.iter().map(|gossip| gossip.address));
    let handle = taker.add(request).unwrap();

    // All of them have done what they can, and then somebody honest comes.
    let end = Instant::now() + LIMIT;
    let mut most_memory = 0;
    while false_answers.load(Ordering::Relaxed) == 0
        || half_answers.load(Ordering::Relaxed) == 0
        || named.load(Ordering::Relaxed) < 50_000
        || handle.stats().dials < 40
    {
        most_memory = most_memory.max(handle.stats().buffered);
        assert!(Instant::now() < end, "{:#?}", handle.stats());
        sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(
        handle.stats().state,
        TorrentState::GettingDetails(_)
    ));
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let source = PeerSource::Caller;
    handle
        .add_peers(source, [giver.local_addr()])
        .await
        .unwrap();
    until(&handle, "past the details", |stats| {
        most_memory.max(stats.buffered) < MOST_MEMORY && stats.pieces > 0
    })
    .await;
    downloaded(&handle).await;
    assert_same(&torrent, &folder);

    // What it has cost. The 8 peers with real addresses are dialled a few
    // times.
    let stats = handle.stats();
    assert!(most_memory < MOST_MEMORY, "{most_memory} bytes");
    assert!(stats.dials <= MADE_UP + 8 * 5, "{} dials", stats.dials);
    assert!(
        stats.addresses <= 50 + 20 + 8,
        "{} addresses",
        stats.addresses
    );
    // Its details were false, so it was dialled once.
    assert_eq!(liar.connections(), 1);
    drop((liar, half, gossips));
    stop([taker, giver]).await;
}

#[tokio::test]
async fn a_liar_is_not_forgiven_when_the_details_are_here() {
    let torrent = album();
    let info_hash = torrent.info.info_hash();
    let named = Arc::new(AtomicUsize::new(0));
    let gossips = gossips(info_hash, &named).await;
    let mut config = config();
    config.timing.connect = Duration::from_millis(300);
    let taker = Session::start(config).await.unwrap();
    let mut request = TorrentRequest::magnet(Magnet::new(info_hash));
    request.peers = gossips.iter().map(|gossip| gossip.address).collect();
    let handle = taker.add(request).unwrap();
    let all_heard = async |times: usize| {
        let end = Instant::now() + LIMIT;
        while named.load(Ordering::Relaxed) < times * 50_000 {
            assert!(Instant::now() < end, "{:#?}", handle.stats());
            sleep(Duration::from_millis(5)).await;
        }
    };
    all_heard(1).await;
    until(&handle, "through with them", |stats| stats.dials >= 5 + 50).await;

    // Somebody gives the details and is gone before the files are wanted.
    let (first, _, _given) = seed(&torrent, |_| {}).await;
    let source = PeerSource::Caller;
    let there = [first.local_addr()];
    handle.add_peers(source, there).await.unwrap();
    timeout(LIMIT, handle.details()).await.unwrap().unwrap();
    first.stop().await;
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    handle.choose(storage, Vec::new()).await.unwrap();

    // All five are dialled again and say it all again.
    all_heard(2).await;
    // Time enough for attempts that should not be made.
    sleep(Duration::from_secs(1)).await;
    let (second, _, _given) = seed(&torrent, |_| {}).await;
    let there = [second.local_addr()];
    handle.add_peers(source, there).await.unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    // The five and the two givers, and the one that has gone up to 10 times
    // more.
    let dials = handle.stats().dials;
    assert!(dials <= MADE_UP + 7 * 2 + 10, "{dials} dials");
    drop(gossips);
    stop([taker, first, second]).await;
}

/// For details that have 30 KiB, seven peers, and what they have sent.
const MOST_MEMORY: usize = 1024 * KIB;

/// Two peers at one address in a tracker's answer.
fn answer(peers: &[SocketAddr]) -> Vec<u8> {
    let mut body = b"d8:intervali900e5:peers".to_vec();
    body.extend(format!("{}:", peers.len() * 6).bytes());
    for peer in peers {
        body.extend([127, 0, 0, 1]);
        body.extend(peer.port().to_be_bytes());
    }
    body.push(b'e');
    ok(&body)
}

/// Somebody who can be found at an address, and stays.
async fn guest(torrent: &Torrent) -> Strangers {
    Strangers::start(torrent.info.info_hash(), FAST, |mut peer| async move {
        peer.hear(|_| None::<()>).await;
    })
    .await
}

/// Makes the DHT say that somebody at this address has the torrent.
async fn announce(node: &Dht, torrent: &Torrent, address: SocketAddr) {
    let port = NonZeroU16::new(address.port()).unwrap();
    let search = node.announce(torrent.info.info_hash(), port).await;
    let report = search.unwrap().finish().await.unwrap();
    assert!(report.accepted > 0);
}

async fn dialled(guest: &Strangers) {
    let end = Instant::now() + LIMIT;
    while guest.connections() == 0 {
        assert!(Instant::now() < end, "nobody has dialled the guest");
        sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn an_address_named_bad_stays_away_whoever_names_it() {
    let torrent = album();
    let info_hash = torrent.info.info_hash();
    let nodes = network().await;
    let session = Session::start(with_dht(&name(&nodes[0]), None))
        .await
        .unwrap();
    let folder = Folder::new();

    let bad = Strangers::start(info_hash, FAST, lies).await;
    let mut first = request(&torrent, &folder);
    first.peers = vec![bad.address];
    let handle = session.add(first).unwrap();
    until(&handle, "rid of it", |stats| {
        stats.wasted > 0 && stats.peers == 0
    })
    .await;
    assert_eq!(bad.connections(), 1);
    // It holds for the session, not for this torrent.
    handle.stop().await.unwrap();

    // Each of the four names a guest as well, to show that it was heard.
    let guests = [
        guest(&torrent).await,
        guest(&torrent).await,
        guest(&torrent).await,
    ];
    let peers = [bad.address, guests[0].address];
    let tracker = HttpTracker::start(move |_| answer(&peers)).await;
    for address in [bad.address, guests[1].address] {
        announce(&nodes[5], &torrent, address).await;
    }
    let trackers = [tracker.link("/announce")];
    let handle = session
        .add(request_with(&torrent, &folder, &trackers))
        .unwrap();
    dialled(&guests[0]).await;
    dialled(&guests[1]).await;

    let connect = || Stranger::connect(session.local_addr(), info_hash, EXTENDED);
    let mut gossip = connect().await.unwrap();
    let hello = gossip.introduce(None, None).await.unwrap();
    let pex = hello.extensions.id(PexMessage::NAME).unwrap();
    gossip
        .exchange(pex, &[bad.address, guests[2].address])
        .await;
    dialled(&guests[2]).await;

    // It comes itself and says where it listens, under a new name.
    let mut back = connect().await.unwrap();
    back.introduce(Some(bad.address.port()), None).await;
    assert!(back.is_closed_within(LIMIT).await);
    // Its neighbour behind the same IP address may stay.
    let mut neighbour = connect().await.unwrap();
    let other = bad.address.port() ^ 1;
    neighbour.introduce(Some(other), None).await.unwrap();
    let is_closed = neighbour.is_closed_within(Duration::from_millis(300)).await;
    assert!(!is_closed);

    // The caller has no more luck.
    for source in [PeerSource::Caller, PeerSource::Tracker, PeerSource::Dht] {
        handle.add_peers(source, [bad.address]).await.unwrap();
    }
    sleep(Duration::from_millis(600)).await;
    assert_eq!(bad.connections(), 1);
    let peers = handle.peers().await.unwrap();
    assert!(peers.iter().all(|peer| peer.address != bad.address));
    let sources: Vec<PeerSource> = peers.iter().map(|peer| peer.source).collect();
    for source in [
        PeerSource::Tracker,
        PeerSource::Dht,
        PeerSource::PeerExchange,
    ] {
        assert!(sources.contains(&source), "{sources:?}");
    }
    drop((gossip, neighbour));
    end(nodes).await;
    session.stop().await;
}

#[tokio::test]
async fn an_address_that_is_bad_elsewhere_does_not_end_the_search() {
    let nodes = network().await;
    let session = Session::start(with_dht(&name(&nodes[0]), None))
        .await
        .unwrap();
    let (first, second) = (album(), Torrent::single("second", 32 * KIB, 7));
    let bad = Strangers::start(first.info.info_hash(), FAST, lies).await;

    // Both torrents know the address, and nobody else.
    let folders = [Folder::new(), Folder::new()];
    let mut waits = request(&second, &folders[1]);
    (waits.peers, waits.paused) = (vec![bad.address], true);
    let waits = session.add(waits).unwrap();
    let mut finds_out = request(&first, &folders[0]);
    finds_out.peers = vec![bad.address];
    let finds_out = session.add(finds_out).unwrap();
    until(&finds_out, "rid of it", |stats| {
        stats.wasted > 0 && stats.peers == 0
    })
    .await;

    // The first search finds nobody.
    waits.resume().await.unwrap();
    let end_of_wait = Instant::now() + LIMIT;
    while found(&waits).await != Some(0) {
        assert!(Instant::now() < end_of_wait);
        sleep(Duration::from_millis(5)).await;
    }
    // Somebody comes who is in the DHT, but does not look there itself.
    let (giver, _, _given) = seed(&second, |_| {}).await;
    announce(&nodes[5], &second, giver.local_addr()).await;
    // The next one comes soon, and not after a quarter of an hour.
    downloaded(&waits).await;
    assert_same(&second, &folders[1]);
    assert_eq!(bad.connections(), 1);
    drop(bad);
    end(nodes).await;
    stop([session, giver]).await;
}

#[tokio::test]
async fn a_name_that_was_bad_does_not_come_in_again() {
    let torrent = album();
    let info_hash = torrent.info.info_hash();
    let session = session().await;
    let folder = Folder::new();
    let handle = session.add(request(&torrent, &folder)).unwrap();
    until(&handle, "ready", |stats| {
        matches!(stats.state, TorrentState::Downloading)
    })
    .await;
    let bad = PeerId::new(*b"-XX0000-abcdefghijkl");
    let address = session.local_addr();
    let come = |id| async move {
        let socket = TcpStream::connect(address).await.unwrap();
        Stranger::greet_as(id, socket, info_hash, FAST).await
    };
    let first = come(bad).await.unwrap();
    lies(first).await;
    until(&handle, "rid of it", |stats| {
        stats.wasted > 0 && stats.peers == 0
    })
    .await;
    // It may get an answer to its handshake, but no more than that.
    if let Some(mut again) = come(bad).await {
        assert!(again.is_closed_within(LIMIT).await);
    }
    let good = PeerId::new(*b"-XX0000-mnopqrstuvwx");
    let mut good = come(good).await.unwrap();
    assert!(!good.is_closed_within(Duration::from_millis(300)).await);
    drop(good);
    stop([session]).await;
}
