//! Torrents that come as a magnet link.

use std::fs;
use std::time::Duration;

use allmedia_torrent::picker::Priority;
use allmedia_torrent::session::{DetailsSearch, Error, Session, TorrentRequest, TorrentState};
use allmedia_torrent::storage::{DiskStorage, Selection};
use allmedia_torrent::{Magnet, Metainfo};
use tokio::time::sleep;

use crate::storage_support::{Folder, Torrent};
use crate::support::*;

/// Three files, and details of more than one piece.
pub(crate) fn album() -> Torrent {
    let files = [("one", 300 * KIB), ("two", 200 * KIB), ("three", 260 * KIB)];
    Torrent::new("album", 512, &files)
}

/// A link that names the torrent and these peers.
pub(crate) fn link(torrent: &Torrent, peers: &[&Session]) -> Magnet {
    let mut link = Magnet::new(torrent.info.info_hash());
    for peer in peers {
        link = link.with_peer(&peer.local_addr().to_string());
    }
    link
}

fn is_waiting(state: &TorrentState) -> bool {
    matches!(state, TorrentState::WaitingForChoice)
}

#[tokio::test]
async fn a_link_is_enough_and_nothing_is_written_before_the_choice() {
    let torrent = album();
    assert!(torrent.info.as_bytes().len() > 16 * KIB);
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let taker = session().await;
    let folder = Folder::new();
    let handle = taker
        .add(TorrentRequest::magnet(link(&torrent, &[&giver])))
        .unwrap();
    let metainfo = tokio::time::timeout(LIMIT, handle.details())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(metainfo.info(), &torrent.info);
    let stats = until(&handle, "waiting", |stats| is_waiting(&stats.state)).await;
    assert_eq!(stats.pieces as usize, torrent.info.piece_count());
    assert!(handle.metainfo().is_some() && handle.peers().await.unwrap().is_empty());
    let early = handle.set_files(vec![Priority::Normal; 3]).await;
    assert!(matches!(early, Err(Error::NoDetails)), "{early:?}");

    // What does not fit is refused, and it goes on waiting.
    let other = Torrent::single("other", 32 * KIB, 5);
    let open = |torrent: &Torrent| {
        DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap()
    };
    let wrong = handle.choose(open(&other), Vec::new()).await;
    assert!(matches!(wrong, Err(Error::OtherStorage)), "{wrong:?}");
    let wrong = handle.choose(open(&torrent), vec![Priority::Normal]).await;
    assert!(matches!(wrong, Err(Error::Picker(_))), "{wrong:?}");
    assert!(is_waiting(&handle.stats().state));
    assert!(folder.files().is_empty(), "{:?}", folder.files());

    let files = vec![Priority::Skip, Priority::Normal, Priority::Skip];
    handle.choose(open(&torrent), files).await.unwrap();
    downloaded(&handle).await;
    let again = handle.choose(open(&torrent), Vec::new()).await;
    assert!(matches!(again, Err(Error::AlreadyStarted)), "{again:?}");
    handle.stop().await.unwrap();
    let path = folder.root().join(torrent.info.safe_path(1).unwrap());
    assert_eq!(fs::read(path).unwrap(), torrent.files[1]);
    for file in [0, 2] {
        assert!(
            !folder
                .root()
                .join(torrent.info.safe_path(file).unwrap())
                .exists()
        );
    }

    // What the caller keeps is as good as the file.
    let kept = Metainfo::from_bytes(&handle.metainfo().unwrap().to_bytes()).unwrap();
    assert_eq!(kept.info().as_bytes(), torrent.info.as_bytes());
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_link_with_a_folder_starts_by_itself() {
    let torrent = album();
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let taker = session().await;
    let folder = Folder::new();
    // Peers in a link can have names, and nonsense does no harm.
    let there = format!("localhost:{}", giver.local_addr().port());
    let link_by_name = link(&torrent, &[]).with_peer("nonsense").with_peer(&there);
    let request = TorrentRequest::magnet_into(link_by_name, folder.root());
    let handle = taker.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    // It gives the details to the next one, which has no other peer.
    giver.stop().await;
    let third = session().await;
    let second = Folder::new();
    let mut request = TorrentRequest::magnet_into(link(&torrent, &[&taker]), second.root());
    // This choice does not fit, so there is something to be asked.
    request.files = vec![Priority::Normal];
    let handle = third.add(request).unwrap();
    until(&handle, "waiting", |stats| is_waiting(&stats.state)).await;
    let storage = DiskStorage::open(second.root(), &torrent.info, Selection::all()).unwrap();
    handle.choose(storage, Vec::new()).await.unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &second);
    stop([giver, taker, third]).await;
}

#[tokio::test]
async fn it_says_how_the_search_is_going() {
    let torrent = album();
    let taker = session().await;
    let handle = taker
        .add(TorrentRequest::magnet(link(&torrent, &[])))
        .unwrap();
    let is = |search| move |stats: &allmedia_torrent::session::TorrentStats| matches!(stats.state, TorrentState::GettingDetails(now) if now == search);
    until(&handle, "alone", is(DetailsSearch::NoPeers)).await;
    assert!(handle.metainfo().is_none());

    // Somebody who has the same link and nothing else.
    let other = session().await;
    let beside = other
        .add(TorrentRequest::magnet(link(&torrent, &[&taker])))
        .unwrap();
    let nothing = DetailsSearch::PeersWithoutDetails { peers: 1 };
    until(&handle, "with a peer", is(nothing)).await;
    until(&beside, "with a peer", is(nothing)).await;

    // A pause ends the search, and it can go on.
    handle.pause().await.unwrap();
    assert!(matches!(handle.stats().state, TorrentState::Paused));
    until(&beside, "alone", is(DetailsSearch::NoPeers)).await;
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let peers = [giver.local_addr()];
    let source = allmedia_torrent::session::PeerSource::Caller;
    handle.add_peers(source, peers).await.unwrap();
    handle.resume().await.unwrap();
    until(&handle, "waiting", |stats| is_waiting(&stats.state)).await;

    // The end, in the middle of it.
    assert!(beside.stop().await.unwrap().is_empty());
    assert!(matches!(beside.stats().state, TorrentState::Stopped));
    assert!(matches!(beside.details().await, Err(Error::Stopped)));
    stop([giver, taker, other]).await;
}

#[tokio::test]
async fn a_pause_before_the_start_holds() {
    let torrent = album();
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let taker = session().await;
    let link = link(&torrent, &[&giver]);
    let is_paused = |state: &TorrentState| matches!(state, TorrentState::Paused);
    for has_folder in [true, false] {
        let folder = Folder::new();
        let request = match has_folder {
            true => TorrentRequest::magnet_into(link.clone(), folder.root()),
            false => TorrentRequest::magnet(link.clone()),
        };
        let handle = taker.add(request).unwrap();
        let details = tokio::time::timeout(LIMIT, handle.details()).await;
        details.unwrap().unwrap();
        // With a folder the files are being opened at this moment, or the
        // torrent has just begun.
        handle.pause().await.unwrap();
        if !has_folder {
            assert!(is_waiting(&handle.stats().state));
            // It was only a thought.
            handle.resume().await.unwrap();
            handle.pause().await.unwrap();
            let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all());
            handle.choose(storage.unwrap(), Vec::new()).await.unwrap();
            until(&handle, "paused", |stats| is_paused(&stats.state)).await;
        }
        // Time enough to start all the same.
        for _ in 0..40 {
            sleep(Duration::from_millis(10)).await;
            let stats = handle.stats();
            assert!(
                is_paused(&stats.state) && (has_folder || stats.bytes_have == 0),
                "{stats:?}"
            );
        }
        handle.resume().await.unwrap();
        downloaded(&handle).await;
        assert_same(&torrent, &folder);
        handle.stop().await.unwrap();
    }

    // A pause that is over does not hold.
    let folder = Folder::new();
    let handle = taker.add(TorrentRequest::magnet(link)).unwrap();
    let details = tokio::time::timeout(LIMIT, handle.details()).await;
    details.unwrap().unwrap();
    handle.pause().await.unwrap();
    handle.resume().await.unwrap();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all());
    handle.choose(storage.unwrap(), Vec::new()).await.unwrap();
    downloaded(&handle).await;
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_folder_that_is_none_is_a_failure_that_can_be_mended() {
    let torrent = album();
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let taker = session().await;
    let folder = Folder::new();
    let place = folder.root().join("place");
    fs::write(&place, b"in the way").unwrap();
    let request = TorrentRequest::magnet_into(link(&torrent, &[&giver]), &place);
    let handle = taker.add(request).unwrap();
    let failed = tokio::time::timeout(LIMIT, handle.downloaded())
        .await
        .unwrap();
    assert!(matches!(failed, Err(Error::Storage(_))), "{failed:?}");
    // What is in it is known all the same.
    assert!(handle.metainfo().is_some());
    fs::remove_file(&place).unwrap();
    handle.resume().await.unwrap();
    downloaded(&handle).await;
    let first = place.join(torrent.info.safe_path(0).unwrap());
    assert_eq!(fs::read(first).unwrap(), torrent.files[0]);
    stop([giver, taker]).await;
}
