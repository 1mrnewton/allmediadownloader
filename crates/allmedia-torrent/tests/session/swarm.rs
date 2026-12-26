//! Peers that know each other's address from the caller.

use std::time::Duration;

use allmedia_torrent::InfoHash;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::session::{Error, PeerSource, TorrentRequest, TorrentState};
use allmedia_torrent::storage::{DiskStorage, MemoryStorage, Selection, Storage};
use tokio::time::Instant;

use crate::storage_support::{Folder, Torrent};
use crate::stranger::{FAST, Stranger};
use crate::support::*;

/// Files of all sizes in pieces of 32 KiB: none in one, two in one piece,
/// and padding.
pub(crate) fn album() -> Torrent {
    Torrent::new(
        "album",
        32 * KIB,
        &[
            ("one.flac", 300 * KIB + 1),
            ("empty.txt", 0),
            ("notes/tiny.txt", 5),
            ("notes/small.txt", 700),
            ("art/cover.jpg", 64 * KIB),
            ("a.pad", 9 * KIB),
            ("two.flac", 200 * KIB + 77),
            ("last/empty.log", 0),
        ],
    )
}

#[tokio::test]
async fn two_sessions_swap_a_torrent() {
    let torrent = album();
    let (giver, given, _folder) = seed(&torrent, |_| {}).await;
    assert!(matches!(given.stats().state, TorrentState::Seeding));

    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    let taken = taker.add(request).unwrap();
    downloaded(&taken).await;

    let total = torrent.data.len() as u64;
    let stats = taken.stats();
    assert_eq!((stats.downloaded, stats.wasted), (total, 0));
    assert_eq!((stats.bytes_have, stats.bytes_wanted), (total, total));
    assert_eq!(stats.pieces_have, stats.pieces);
    let stats = until(&given, "all sent", |stats| stats.uploaded >= total).await;
    assert_eq!(stats.uploaded, total);
    // Two that have everything have nothing to say to each other.
    until(&given, "alone", |stats| stats.peers == 0).await;
    until(&taken, "alone", |stats| stats.peers == 0).await;

    stop([giver, taker]).await;
    assert!(matches!(taken.stats().state, TorrentState::Stopped));
    assert_same(&torrent, &folder);
}

#[tokio::test]
async fn each_gives_what_the_other_lacks() {
    let torrent = album();
    let sessions = [session().await, session().await];
    let mut torrents = Vec::new();
    for (number, session) in sessions.iter().enumerate() {
        let storage = MemoryStorage::new(&torrent.info, Selection::all()).unwrap();
        for piece in torrent
            .pieces()
            .filter(|piece| *piece as usize % 2 == number)
        {
            torrent.fetch(&storage, piece);
        }
        let storage = std::sync::Arc::new(storage);
        let request = TorrentRequest::new(metainfo(&torrent, &[]), storage.clone());
        torrents.push((session.add(request).unwrap(), storage));
    }
    // Only the one is told of the other.
    let other = [address(&sessions[1])];
    torrents[0]
        .0
        .add_peers(PeerSource::Caller, other)
        .await
        .unwrap();
    for (handle, storage) in &torrents {
        downloaded(handle).await;
        assert!(storage.have().is_all());
        assert_eq!(handle.stats().wasted, 0);
        for (file, data) in torrent.files.iter().enumerate() {
            // Padding is not kept.
            if torrent.info.safe_path(file).is_some() {
                assert!(storage.file(file).unwrap() == *data);
            }
        }
    }
    stop(sessions).await;
}

#[tokio::test]
async fn a_seed_and_four_downloaders() {
    let torrent = Torrent::single("film.mkv", 64 * KIB, 12 * 1024 * KIB);
    // Over localhost the seed could serve everybody before they have
    // anything to swap. It is the slowest one here, as in real life.
    let (giver, given, _folder) = seed(&torrent, |request| {
        request.up = rate(2 * 1024 * KIB);
    })
    .await;
    let start = Instant::now();
    let mut addresses = vec![address(&giver)];
    let mut takers = Vec::new();
    for _ in 0..4 {
        let folder = Folder::new();
        let session = session().await;
        let mut request = request(&torrent, &folder);
        request.peers.clone_from(&addresses);
        addresses.push(address(&session));
        let handle = session.add(request).unwrap();
        takers.push((session, handle, folder));
    }
    for (_, handle, _) in &takers {
        downloaded(handle).await;
    }
    let copies = given.stats().uploaded as f64 / torrent.data.len() as f64;
    println!("the seed sent {copies:.2} copies in {:?}", start.elapsed());
    assert!((0.99..3.0).contains(&copies), "{copies} copies");
    let mut sessions = vec![giver];
    let mut folders = Vec::new();
    for (session, _, folder) in takers {
        sessions.push(session);
        folders.push(folder);
    }
    stop(sessions).await;
    for folder in &folders {
        assert_same(&torrent, folder);
    }
}

#[tokio::test]
async fn the_details_of_a_download() {
    let torrent = album();
    let (giver, given, _folder) = seed(&torrent, |request| request.up = rate(100 * KIB)).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    let taken = taker.add(request).unwrap();
    until(&taken, "started", |stats| stats.pieces_have > 2).await;

    let peers = taken.peers().await.unwrap();
    let [peer] = peers.as_slice() else {
        panic!("{peers:?}");
    };
    assert_eq!(
        (peer.address, peer.source),
        (address(&giver), PeerSource::Caller)
    );
    assert!(peer.is_seed && peer.is_interesting && peer.is_serving_us);
    assert!(!peer.is_incoming && !peer.is_interested && !peer.is_snubbed);
    assert!(peer.downloaded > 0 && peer.uploaded == 0);
    let client = peer.client.as_deref().unwrap();
    assert!(client.starts_with("All Media Downloader "), "{client}");

    let peers = given.peers().await.unwrap();
    assert!(peers[0].is_incoming && peers[0].is_served && peers[0].is_interested);
    assert_eq!(peers[0].source, PeerSource::Incoming);

    let stats = taken.stats();
    assert!(matches!(stats.state, TorrentState::Downloading));
    assert_eq!((stats.peers, stats.seeds, stats.addresses), (1, 1, 1));
    assert!(stats.down_speed > 0);
    let pieces = taken.pieces().await.unwrap().unwrap();
    assert!(pieces.count() >= stats.pieces_have);
    assert!(taken.trackers().await.unwrap().is_empty());
    assert_eq!(
        taker.get(torrent.info.info_hash()).unwrap().stats().peers,
        1
    );
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_torrent_is_there_once_and_ends_once() {
    let torrent = album();
    let folder = Folder::new();
    let session = session().await;
    let handle = session.add(request(&torrent, &folder)).unwrap();
    let again = session.add(request(&torrent, &folder));
    assert!(matches!(again, Err(Error::AlreadyAdded(_))), "{again:?}");

    let other = Torrent::single("other", 32 * KIB, 5);
    let storage = DiskStorage::open(folder.root(), &other.info, Selection::all()).unwrap();
    let third = Torrent::single("third", 32 * KIB, 6);
    let wrong = TorrentRequest::new(metainfo(&third, &[]), storage);
    assert!(matches!(session.add(wrong), Err(Error::OtherStorage)));

    let state = handle.stop().await.unwrap();
    assert_eq!(handle.stop().await.unwrap(), state);
    assert_eq!(handle.resume_state().await.unwrap(), state);
    assert!(matches!(handle.pause().await, Err(Error::Stopped)));
    assert!(matches!(handle.downloaded().await, Err(Error::Stopped)));
    handle.wait().await.unwrap();
    // Its place is free at once.
    let handle = session.add(request(&torrent, &folder)).unwrap();
    assert_eq!(session.stop().await.torrents.len(), 1);
    handle.wait().await.unwrap();
    let late = session.add(request(&torrent, &folder));
    assert!(matches!(late, Err(Error::Stopped)));
    assert!(session.stop().await.torrents.is_empty());
    assert_no_tasks(0).await;
}

#[tokio::test]
async fn a_session_does_not_talk_to_itself_or_twice_to_another() {
    let torrent = album();
    let (giver, given, _folder) = seed(&torrent, |request| request.up = rate(100 * KIB)).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers = vec![address(&taker), address(&giver)];
    let taken = taker.add(request).unwrap();
    until(&taken, "connected", |stats| stats.peers == 1).await;
    // Now the other one dials as well.
    given
        .add_peers(PeerSource::Tracker, [address(&taker), address(&giver)])
        .await
        .unwrap();
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(taken.stats().peers <= 1 && given.stats().peers <= 1);
    }
    downloaded(&taken).await;
    // Neither knows itself as a peer.
    assert_eq!((taken.stats().addresses, given.stats().addresses), (1, 1));
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

#[tokio::test]
async fn both_dial_at_the_same_moment() {
    let torrent = album();
    for _ in 0..10 {
        let sessions = [session().await, session().await];
        let mut handles = Vec::new();
        let mut folders = Vec::new();
        for number in 0..2 {
            let folder = Folder::new();
            if number == 0 {
                torrent.save(&folder.root());
            }
            let mut request = request(&torrent, &folder);
            request.peers.push(address(&sessions[1 - number]));
            handles.push(sessions[number].add(request).unwrap());
            folders.push(folder);
        }
        downloaded(&handles[1]).await;
        stop(sessions).await;
        assert_same(&torrent, &folders[1]);
    }
}

#[tokio::test]
async fn dropping_a_session_leaves_nothing_behind() {
    let torrent = Torrent::single("dropped", 64 * KIB, 4 * 1024 * KIB);
    let (giver, _, _folder) = seed(&torrent, |request| request.up = rate(1024 * KIB)).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    let handle = taker.add(request).unwrap();
    until(&handle, "started", |stats| stats.pieces_have > 3).await;
    let addresses = [address(&giver), address(&taker)];
    drop((giver, taker));
    assert_no_tasks(0).await;
    assert!(matches!(handle.downloaded().await, Err(Error::Stopped)));
    assert!(matches!(handle.stop().await, Err(Error::Stopped)));
    // Another test may have one of the ports by now, but not this torrent.
    for address in addresses {
        let info_hash = torrent.info.info_hash();
        assert!(Stranger::connect(address, info_hash, FAST).await.is_none());
    }
}

#[tokio::test]
async fn several_torrents_share_a_port() {
    let torrents: Vec<Torrent> = (1..=4)
        .map(|number| Torrent::single(&format!("file {number}"), 32 * KIB, number * 200 * KIB))
        .collect();
    let (giver, taker) = (session().await, session().await);
    let (there, here) = (Folder::new(), Folder::new());
    let mut handles = Vec::new();
    for torrent in &torrents {
        torrent.save(&there.root());
        giver.add(request(torrent, &there)).unwrap();
        let mut request = request(torrent, &here);
        request.peers.push(address(&giver));
        handles.push(taker.add(request).unwrap());
    }
    assert_eq!(taker.torrents().len(), 4);
    for (handle, torrent) in handles.iter().zip(&torrents) {
        downloaded(handle).await;
        assert_eq!(handle.info_hash(), torrent.info.info_hash());
    }
    assert_eq!(taker.stop().await.torrents.len(), 4);
    stop([giver]).await;
    for torrent in &torrents {
        let path = here.root().join(torrent.info.name());
        assert!(std::fs::read(path).unwrap() == torrent.data);
    }
}

#[tokio::test]
async fn a_private_torrent_takes_no_address_from_strangers() {
    let info = Item::dict([
        ("length", Item::from(3)),
        ("name", Item::from("a")),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(InfoHash::of(b"abc").as_bytes())),
        ("private", Item::from(1)),
    ]);
    let tracker = Item::from("http://127.0.0.1:9/announce");
    let bytes = Item::dict([("announce", tracker), ("info", info)]).encode();
    let metainfo = allmedia_torrent::Metainfo::from_bytes(&bytes).unwrap();
    let storage = MemoryStorage::new(metainfo.info(), Selection::all()).unwrap();
    let session = session().await;
    let request = TorrentRequest::new(metainfo, std::sync::Arc::new(storage));
    let handle = session.add(request).unwrap();
    let nobody = |port: u16| [std::net::SocketAddr::from(([127, 0, 0, 1], port))];
    for source in [PeerSource::Dht, PeerSource::PeerExchange] {
        handle.add_peers(source, nobody(1)).await.unwrap();
    }
    handle.peers().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(handle.stats().addresses, 0);
    handle
        .add_peers(PeerSource::Tracker, nobody(1))
        .await
        .unwrap();
    until(&handle, "known", |stats| stats.addresses == 1).await;
    stop([session]).await;
}
