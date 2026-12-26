//! Peers that hear of each other from a third one.

use std::time::Duration;

use allmedia_torrent::Magnet;
use allmedia_torrent::pex::PexMessage;
use allmedia_torrent::session::{PeerSource, TorrentHandle, TorrentRequest};
use tokio::time::{Instant, sleep};

use crate::magnets::album;
use crate::storage_support::Folder;
use crate::stranger::{EXTENDED, Strangers};
use crate::support::*;

/// The ports at which its peers are, and who named them.
async fn peers(handle: &TorrentHandle) -> Vec<(u16, PeerSource)> {
    let peers = handle.peers().await.unwrap();
    let known = peers.iter().map(|peer| (peer.address.port(), peer.source));
    known.collect()
}

#[tokio::test]
async fn the_two_ends_of_a_chain_find_each_other() {
    let torrent = album();
    let folders = [Folder::new(), Folder::new(), Folder::new()];
    let sessions = [session().await, session().await, session().await];
    let middle = sessions[1].local_addr();
    // Nobody has anything, so nobody leaves because all is done.
    let mut handles = Vec::new();
    for at in [1, 0, 2] {
        let mut request = request(&torrent, &folders[at]);
        request.peers = if at == 1 { Vec::new() } else { vec![middle] };
        handles.push(sessions[at].add(request).unwrap());
    }
    let [_, first, last] = &handles[..] else {
        panic!("three are three");
    };
    let end = Instant::now() + LIMIT;
    loop {
        let (firsts, lasts) = (peers(first).await, peers(last).await);
        // One of them has dialled the other.
        let by_first = (sessions[2].local_addr().port(), PeerSource::PeerExchange);
        let by_last = (sessions[0].local_addr().port(), PeerSource::PeerExchange);
        if firsts.len() == 2
            && lasts.len() == 2
            && (firsts.contains(&by_first) != lasts.contains(&by_last))
        {
            break;
        }
        assert!(Instant::now() < end, "{firsts:?} {lasts:?}");
        sleep(Duration::from_millis(10)).await;
    }

    // Now one end gets all of it, and the other one too, even when the
    // middle is gone.
    let [one, two, three] = sessions;
    two.stop().await;
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    let source = PeerSource::Caller;
    first.add_peers(source, [giver.local_addr()]).await.unwrap();
    downloaded(first).await;
    downloaded(last).await;
    assert_same(&torrent, &folders[2]);
    stop([one, two, three, giver]).await;
}

#[tokio::test]
async fn it_works_before_the_details_are_known() {
    let torrent = album();
    let info_hash = torrent.info.info_hash();
    let (giver, _, _given) = seed(&torrent, |_| {}).await;
    // It knows somebody who has everything, and nothing else.
    let there = giver.local_addr();
    let gossip = Strangers::start(info_hash, EXTENDED, move |mut peer| async move {
        let Some(hello) = peer.introduce(None, None).await else {
            return;
        };
        let id = hello.extensions.id(PexMessage::NAME).unwrap();
        peer.exchange(id, &[there]).await;
        peer.hear(|_| None::<()>).await;
    });
    let gossip = gossip.await;
    let link = Magnet::new(info_hash).with_peer(&gossip.address.to_string());
    let taker = session().await;
    let folder = Folder::new();
    let request = TorrentRequest::magnet_into(link, folder.root());
    let handle = taker.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    drop(gossip);
    stop([giver, taker]).await;
}
