//! The DHT on real sockets: a dozen nodes on 127.0.0.1, and one ignored test
//! that visits the public network.
//!
//! All these nodes share one IP address, which the default address rules
//! forbid twice over: the address is a local one, and it may have two places
//! in a routing table. `AddressRules::Local` switches both off, and lets the
//! other limits count for each port instead of each address. Nothing but a
//! test or a private network should ask for it.

#![cfg(feature = "net")]
// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::NonZeroU16;
use std::time::Duration;

use allmedia_torrent::InfoHash;
use allmedia_torrent::dht::{
    AddressRules, Contact, Dht, DhtConfig, NodeId, Saved, Stopped, WELL_KNOWN_BOOTSTRAP,
};
use tokio::net::UdpSocket;
use tokio::time::{Instant, sleep, timeout};

/// More than any test needs on a busy machine.
const LIMIT: Duration = Duration::from_secs(30);

const TORRENT: InfoHash = InfoHash::new(*b"mnopqrstuvwxyz123456");

fn port(port: u16) -> NonZeroU16 {
    port.try_into().unwrap()
}

/// A node on 127.0.0.1 that knows one other, or none.
fn local(bootstrap: Option<&Dht>) -> DhtConfig {
    let mut config = DhtConfig::default();
    config.bind = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    config.bootstrap = bootstrap
        .map(|dht| dht.local_addr().to_string())
        .into_iter()
        .collect();
    config.rules = AddressRules::Local;
    config
}

/// Waits until each node knows `count` good ones.
async fn settled(nodes: &[Dht], count: usize) {
    let deadline = Instant::now() + LIMIT;
    for node in nodes {
        while node.stats().await.unwrap().good_nodes < count {
            assert!(Instant::now() < deadline, "{:?}", node.stats().await);
            sleep(Duration::from_millis(5)).await;
        }
    }
}

async fn network(count: usize) -> Vec<Dht> {
    let mut nodes = vec![Dht::start(local(None)).await.unwrap()];
    for _ in 1..count {
        nodes.push(Dht::start(local(nodes.first())).await.unwrap());
    }
    nodes
}

/// All peers a search on this node gives.
async fn peers(node: &Dht) -> Vec<SocketAddr> {
    let mut search = node.peers(TORRENT).await.unwrap();
    let mut found = Vec::new();
    while let Some(peer) = timeout(LIMIT, search.next()).await.unwrap() {
        found.push(peer);
    }
    let report = search.finish().await.unwrap();
    assert_eq!(report.peers, found.len());
    found
}

#[tokio::test]
async fn one_of_a_dozen_nodes_announces_and_another_finds_it() {
    let nodes = network(12).await;
    settled(&nodes, 8).await;
    assert!(peers(&nodes[7]).await.is_empty());

    let search = nodes[3].announce(TORRENT, port(7003)).await.unwrap();
    let report = timeout(LIMIT, search.finish()).await.unwrap().unwrap();
    assert_eq!((report.announced_to, report.accepted), (8, 8));
    let peer: SocketAddr = "127.0.0.1:7003".parse().unwrap();
    for node in &nodes {
        assert_eq!(peers(node).await, [peer]);
    }

    // A new node can ask before it has joined.
    let late = Dht::start(local(nodes.first())).await.unwrap();
    assert_eq!(peers(&late).await, [peer]);
}

#[tokio::test]
async fn a_node_comes_back_with_its_id_and_its_nodes() {
    let nodes = network(10).await;
    settled(&nodes, 8).await;
    let search = nodes[2].announce(TORRENT, port(7002)).await.unwrap();
    search.finish().await.unwrap();

    let address = nodes[9].local_addr();
    let state = nodes[9].stop().await.unwrap();
    // No bootstrap node this time, and the same port, which is free again.
    let mut config = local(None);
    config.bind.set_port(address.port());
    config.saved = Some(state.clone());
    let back = Dht::start(config).await.unwrap();
    assert_eq!(back.local_addr(), address);
    assert_eq!(peers(&back).await.len(), 1);
    // The id stands behind the mark and the version.
    assert_eq!(back.state().await.unwrap()[7..27], state[7..27]);

    // Damaged state is as good as none, and no reason not to start.
    let mut config = local(None);
    config.saved = Some(state[1..].to_vec());
    let fresh = Dht::start(config).await.unwrap();
    assert_eq!(fresh.stats().await.unwrap().nodes, 0);
    assert_ne!(fresh.state().await.unwrap()[7..27], state[7..27]);
}

#[tokio::test]
async fn the_first_search_finds_a_peer_though_all_saved_nodes_are_gone() {
    let nodes = network(10).await;
    settled(&nodes, 8).await;
    let search = nodes[2].announce(TORRENT, port(7002)).await.unwrap();
    search.finish().await.unwrap();

    // Sockets that never answer, so nobody else can get their ports.
    let own = [0x55; 20];
    let mut silent = Vec::new();
    let mut gone = Vec::new();
    for n in 0..30_u8 {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(address) = socket.local_addr().unwrap() else {
            panic!("not an IPv4 address");
        };
        // Four in each of the first buckets.
        let mut id = own;
        id[0] ^= 0x80 >> (n / 4);
        id[19] = n;
        silent.push(socket);
        gone.push(Contact {
            id: NodeId::new(id),
            address,
        });
    }
    let saved = Saved {
        id: NodeId::new(own),
        nodes: gone,
    };
    let mut config = local(nodes.first());
    config.saved = Some(saved.to_bytes());
    let started = Instant::now();
    let back = Dht::start(config).await.unwrap();
    assert!(back.stats().await.unwrap().nodes >= 30);
    let mut search = back.peers(TORRENT).await.unwrap();
    let peer = timeout(LIMIT, search.next()).await.unwrap();
    assert_eq!(peer, Some("127.0.0.1:7002".parse().unwrap()));
    println!("found after {:?}", started.elapsed());
}

#[tokio::test]
async fn a_stopped_node_says_so_and_ends_its_searches() {
    // This socket never answers, so the search would take two seconds.
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = local(None);
    config.bootstrap = vec![silent.local_addr().unwrap().to_string()];
    let dht = Dht::start(config).await.unwrap();
    let mut search = dht.peers(TORRENT).await.unwrap();
    let other = dht.clone();
    other.stop().await.unwrap();
    assert_eq!(search.next().await, None);
    assert_eq!(search.finish().await, Err(Stopped));
    assert_eq!(dht.stop().await, Err(Stopped));
    assert_eq!(dht.stats().await, Err(Stopped));
    assert!(matches!(dht.peers(TORRENT).await, Err(Stopped)));
    UdpSocket::bind(dht.local_addr()).await.unwrap();
}

#[tokio::test]
async fn a_node_ends_with_its_last_handle_and_a_search_with_its_reader() {
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = local(None);
    config.bootstrap = vec![silent.local_addr().unwrap().to_string()];
    let dht = Dht::start(config).await.unwrap();
    let address = dht.local_addr();
    let search = dht.peers(TORRENT).await.unwrap();
    let lookups = async || dht.stats().await.unwrap().lookups;
    // The search, and the one that joins the network.
    while lookups().await < 2 {
        sleep(Duration::from_millis(1)).await;
    }
    drop(search);
    // Two requests, because the first can come before the task looks.
    lookups().await;
    assert!(lookups().await < 2);

    drop(dht);
    let deadline = Instant::now() + LIMIT;
    while UdpSocket::bind(address).await.is_err() {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_search_without_anybody_to_ask_ends_at_once() {
    let dht = Dht::start(local(None)).await.unwrap();
    let report = dht.peers(TORRENT).await.unwrap().finish().await.unwrap();
    assert_eq!((report.queries, report.peers), (0, 0));

    // Under the default rules a node on this machine is nobody.
    let mut config = local(Some(&dht));
    config.rules = AddressRules::default();
    let strict = Dht::start(config).await.unwrap();
    let report = strict.peers(TORRENT).await.unwrap().finish().await.unwrap();
    assert_eq!(report.queries, 0);
    strict
        .add_node("127.0.0.1:6881".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(strict.stats().await.unwrap().queries_sent, 0);
}

#[tokio::test]
async fn a_node_that_is_named_is_asked_and_known() {
    let first = Dht::start(local(None)).await.unwrap();
    let second = Dht::start(local(None)).await.unwrap();
    let SocketAddr::V4(address) = first.local_addr() else {
        panic!("not an IPv4 address");
    };
    second.add_node(address).await.unwrap();
    settled(&[first, second], 1).await;
}

#[tokio::test]
async fn junk_does_not_disturb_a_node() {
    let nodes = network(2).await;
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for length in [0, 1, 100, 2_048, 2_049, 9_000] {
        let junk = vec![b'l'; length];
        stranger
            .send_to(&junk, nodes[0].local_addr())
            .await
            .unwrap();
    }
    let deadline = Instant::now() + LIMIT;
    while nodes[0].stats().await.unwrap().ignored < 6 {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(5)).await;
    }
    settled(&nodes, 1).await;
}

/// Visits the public DHT: joins it, looks for the peers of one torrent until
/// there are some, and leaves. It announces nothing and takes a few dozen
/// queries.
///
/// ```text
/// cargo test -p allmedia-torrent --test dht_net -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "talks to the public DHT"]
async fn live_the_peers_of_a_linux_iso_are_found() {
    // ubuntu-26.04-desktop-amd64.iso, from the torrent file on
    // https://releases.ubuntu.com/26.04/
    let ubuntu: InfoHash = "dafc8c076ca2f3ed376eeae7c76a0d6be2415c45".parse().unwrap();
    let mut config = DhtConfig::default();
    config.bootstrap = WELL_KNOWN_BOOTSTRAP.map(String::from).to_vec();
    let started = Instant::now();
    let dht = Dht::start(config).await.unwrap();
    let mut search = dht.peers(ubuntu).await.unwrap();
    let mut found = 0;
    while found < 10
        && let Some(peer) = timeout(4 * LIMIT, search.next()).await.unwrap()
    {
        assert!(peer.is_ipv4());
        found += 1;
    }
    let stats = dht.stats().await.unwrap();
    dht.stop().await.unwrap();
    println!("{found} peers after {:?}; {stats:?}", started.elapsed());
    assert!(found > 0 && stats.good_nodes > 0);
    assert!(stats.queries_sent < 100);
}
