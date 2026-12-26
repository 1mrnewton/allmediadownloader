//! Torrents without a tracker, and a DHT made of nodes in this test.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use allmedia_torrent::dht::{AddressRules, Dht, DhtConfig};
use allmedia_torrent::session::{
    DhtSettings, PeerFinder, PeerSource, Session, SessionConfig, TorrentRequest, TrackerState,
};
use allmedia_torrent::{Magnet, Metainfo};
use tokio::net::UdpSocket;
use tokio::time::{Instant, sleep, timeout};

use crate::magnets::album;
use crate::storage_support::Folder;
use crate::support::*;

/// So many nodes that a saved list of them is enough to join without help.
const NODES: usize = 12;

/// A DHT on this machine.
pub(crate) async fn network() -> Vec<Dht> {
    let mut nodes: Vec<Dht> = Vec::new();
    for _ in 0..NODES {
        let mut config = DhtConfig::default();
        config.bind = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        config.bootstrap = nodes
            .iter()
            .take(1)
            .map(|dht| dht.local_addr().to_string())
            .collect();
        config.rules = AddressRules::Local;
        nodes.push(Dht::start(config).await.unwrap());
    }
    let end = Instant::now() + LIMIT;
    for node in &nodes {
        while node.stats().await.unwrap().good_nodes < 8 {
            assert!(Instant::now() < end, "{:?}", node.stats().await);
            sleep(Duration::from_millis(5)).await;
        }
    }
    nodes
}

/// A config with a node of the DHT that asks these to join, and with little
/// patience.
pub(crate) fn with_dht(bootstrap: &[String], saved: Option<Vec<u8>>) -> SessionConfig {
    let mut dht = DhtSettings::default();
    dht.bootstrap = bootstrap.to_vec();
    dht.saved = saved;
    dht.rules = AddressRules::Local;
    let mut config = config();
    config.dht = Some(dht);
    config.timing.dht_retry = Duration::from_millis(200);
    config
}

pub(crate) fn name(node: &Dht) -> Vec<String> {
    vec![node.local_addr().to_string()]
}

/// Ends the nodes, so that no task is left.
pub(crate) async fn end(nodes: Vec<Dht>) {
    for node in nodes {
        node.stop().await.unwrap();
    }
}

/// How many peers the DHT has given, by the line in the list of trackers.
pub(crate) async fn found(handle: &allmedia_torrent::session::TorrentHandle) -> Option<usize> {
    let lines = handle.trackers().await.unwrap();
    let [line] = &lines[..] else {
        panic!("{lines:?}");
    };
    assert_eq!(
        (&line.name, line.name.to_string()),
        (&PeerFinder::Dht, "DHT".to_owned())
    );
    match line.state {
        TrackerState::Working { peers, .. } => Some(peers),
        _ => None,
    }
}

#[tokio::test]
async fn four_sessions_find_each_other_through_the_dht_alone() {
    let torrent = album();
    let nodes = network().await;
    let link = Magnet::new(torrent.info.info_hash());
    let folders: Vec<Folder> = (0..4).map(|_| Folder::new()).collect();
    torrent.save(&folders[0].root());
    let (mut sessions, mut handles) = (Vec::new(), Vec::new());
    for (number, folder) in folders.iter().enumerate() {
        // Each knows another node of the network.
        let session = Session::start(with_dht(&name(&nodes[number]), None))
            .await
            .unwrap();
        // Everyone has the link, and the first has the files as well.
        let request = match number {
            0 => request(&torrent, folder),
            _ => TorrentRequest::magnet_into(link.clone(), folder.root()),
        };
        handles.push(session.add(request).unwrap());
        sessions.push(session);
    }
    for (handle, folder) in handles.iter().zip(&folders) {
        downloaded(handle).await;
        assert_same(&torrent, folder);
    }
    let end_of_wait = Instant::now() + LIMIT;
    for handle in &handles[1..] {
        while found(handle).await.is_none_or(|peers| peers == 0) {
            assert!(Instant::now() < end_of_wait);
            sleep(Duration::from_millis(5)).await;
        }
    }
    for session in &sessions {
        assert!(session.dht_stats().await.unwrap().queries_sent > 0);
    }
    end(nodes).await;
    stop(sessions).await;
}

#[tokio::test]
async fn after_a_restart_nobody_is_asked_for_what_was_known() {
    let torrent = album();
    let nodes = network().await;
    let folders = [Folder::new(), Folder::new()];
    torrent.save(&folders[0].root());
    let giver = Session::start(with_dht(&name(&nodes[0]), None))
        .await
        .unwrap();
    let given = giver.add(request(&torrent, &folders[0])).unwrap();
    downloaded(&given).await;

    // The first run: only the details, and then it ends.
    let first = Session::start(with_dht(&name(&nodes[1]), None))
        .await
        .unwrap();
    let link = Magnet::new(torrent.info.info_hash());
    let handle = first.add(TorrentRequest::magnet(link)).unwrap();
    let details = timeout(LIMIT, handle.details()).await.unwrap().unwrap();
    let kept = details.to_bytes();
    let enough = Instant::now() + LIMIT;
    while first.dht_stats().await.unwrap().good_nodes < 8 {
        assert!(Instant::now() < enough);
        sleep(Duration::from_millis(5)).await;
    }
    assert!(first.dht_state().await.is_some());
    let state = timeout(LIMIT, first.stop()).await.unwrap();
    assert!(first.dht_state().await.is_none() && first.dht_stats().await.is_none());

    // The second: whoever is asked to help to join would notice.
    let helper = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let bootstrap = [helper.local_addr().unwrap().to_string()];
    let second = Session::start(with_dht(&bootstrap, state.dht))
        .await
        .unwrap();
    let metainfo = Metainfo::from_bytes(&kept).unwrap();
    let storage = allmedia_torrent::storage::DiskStorage::open(
        folders[1].root(),
        metainfo.info(),
        allmedia_torrent::storage::Selection::all(),
    );
    let handle = second
        .add(TorrentRequest::new(metainfo, storage.unwrap()))
        .unwrap();
    // It is known at once, so there is nothing to be asked for.
    assert!(handle.metainfo().is_some());
    downloaded(&handle).await;
    assert_same(&torrent, &folders[1]);
    let peers = handle.peers().await.unwrap();
    assert!(
        peers
            .iter()
            .all(|peer| peer.source == PeerSource::Dht || peer.is_incoming)
    );
    let mut packet = [0; 1_500];
    // What was sent on this machine is there already.
    let asked = timeout(Duration::from_millis(100), helper.recv_from(&mut packet)).await;
    assert!(asked.is_err(), "the bootstrap node was asked");
    end(nodes).await;
    stop([giver, second]).await;
}

#[tokio::test]
async fn the_node_shares_the_port_and_can_be_off() {
    let first = Session::start(with_dht(&[], None)).await.unwrap();
    let port = first.local_addr();
    let taken = UdpSocket::bind(port).await;
    assert_eq!(taken.unwrap_err().kind(), std::io::ErrorKind::AddrInUse);
    stop([first]).await;

    // Somebody else has the UDP port: it is not a reason to do without.
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = with_dht(&[], None);
    config.listen = socket.local_addr().unwrap();
    let second = Session::start(config).await.unwrap();
    assert_eq!(second.local_addr(), socket.local_addr().unwrap());
    assert!(second.dht_stats().await.is_some());
    stop([second]).await;

    let torrent = album();
    let without = session().await;
    let folder = Folder::new();
    let handle = without.add(request(&torrent, &folder)).unwrap();
    assert!(handle.trackers().await.unwrap().is_empty());
    assert!(without.dht_state().await.is_none());
    assert_eq!(without.stop().await.dht, None);
    stop([without]).await;

    // Dropping it ends the node as well.
    drop(Session::start(with_dht(&[], None)).await.unwrap());
    assert_no_tasks(0).await;
}
