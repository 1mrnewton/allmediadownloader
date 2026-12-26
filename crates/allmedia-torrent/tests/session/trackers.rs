//! Peers that have nothing but a tracker to find each other.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use allmedia_torrent::PeerId;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::session::{TorrentHandle, TrackerState};
use allmedia_torrent::tracker::udp::{Request, Response};
use allmedia_torrent::tracker::{Announce, Event};

use crate::servers::{HttpTracker, UdpTracker, ok, parameter, proper};
use crate::storage_support::{Folder, Torrent};
use crate::support::*;
use crate::swarm::album;

/// Who is there, as a tracker knows it.
#[derive(Clone, Default)]
struct Members(Arc<Mutex<BTreeMap<u16, String>>>);

impl Members {
    /// Notes somebody at this port, and names all others.
    fn announce(&self, port: u16, event: &str) -> Vec<String> {
        let mut members = self.0.lock().unwrap();
        if event == "stopped" {
            members.remove(&port);
        } else {
            members.insert(port, format!("127.0.0.1:{port}"));
        }
        let others = members.iter().filter(|(other, _)| **other != port);
        others.map(|(_, address)| address.clone()).collect()
    }
}

/// A seed and a downloader with nothing but these trackers.
async fn meet(torrent: &Torrent, trackers: &[String]) -> [TorrentHandle; 2] {
    let (first, second) = (Folder::new(), Folder::new());
    torrent.save(&first.root());
    let (giver, taker) = (session().await, session().await);
    let given = giver.add(request_with(torrent, &first, trackers)).unwrap();
    let working = |state: &TrackerState| matches!(state, TrackerState::Working { .. });
    while !working(&given.trackers().await.unwrap()[0].state) {
        tokio::task::yield_now().await;
    }
    let taken = taker.add(request_with(torrent, &second, trackers)).unwrap();
    downloaded(&taken).await;
    let trackers = taken.trackers().await.unwrap();
    assert!(
        matches!(trackers[0].state, TrackerState::Working { peers: 1, .. }),
        "{trackers:?}"
    );
    // The seed has sent the last byte, but may not have counted it yet.
    let total = torrent.data.len() as u64;
    until(&given, "all sent", |stats| stats.uploaded == total).await;
    taker.stop().await;
    giver.stop().await;
    assert_same(torrent, &second);
    [given, taken]
}

/// A tracker that knows its members, and nothing else.
async fn over_http() -> HttpTracker {
    let members = Members::default();
    HttpTracker::start(move |target| {
        let port: u16 = parameter(target, "port").unwrap().parse().unwrap();
        let others = members.announce(port, parameter(target, "event").unwrap_or(""));
        let peers = others.iter().flat_map(|address| {
            let address: SocketAddr = address.parse().unwrap();
            [&[127, 0, 0, 1][..], &address.port().to_be_bytes()].concat()
        });
        let reply = Item::dict([
            ("interval", Item::from(900)),
            ("complete", Item::from(1)),
            ("peers", Item::from(peers.collect::<Vec<u8>>())),
        ]);
        ok(&reply.encode())
    })
    .await
}

#[tokio::test]
async fn over_an_http_tracker() {
    let torrent = album();
    let tracker = over_http().await;
    meet(&torrent, &[tracker.link("/announce")]).await;

    // Both in turn: ours comes, theirs comes and is complete, theirs goes,
    // ours goes.
    let events = tracker.events();
    assert_eq!(
        events,
        ["started", "started", "completed", "stopped", "stopped"]
    );
    let total = torrent.data.len().to_string();
    let counters = |at: usize| {
        let target = &tracker.asked()[at];
        ["uploaded", "downloaded", "left"].map(|name| parameter(target, name).unwrap().to_owned())
    };
    let none = || "0".to_owned();
    assert_eq!(counters(0), [none(), none(), none()]);
    assert_eq!(counters(1), [none(), none(), total.clone()]);
    assert_eq!(counters(2), [none(), total.clone(), none()]);
    assert_eq!(counters(3), [none(), total.clone(), none()]);
    assert_eq!(counters(4), [total, none(), none()]);
    // The server is the test's own.
    assert_no_tasks(1).await;
}

#[tokio::test]
async fn whoever_leaves_at_once_has_completed_all_the_same() {
    let torrent = album();
    let tracker = over_http().await;
    let trackers = [tracker.link("/announce")];
    let (giver, given, _folder) = seed(&torrent, |_| {}).await;
    given.stop().await.unwrap();
    let folder = Folder::new();
    torrent.save(&folder.root());
    let given = giver
        .add(request_with(&torrent, &folder, &trackers))
        .unwrap();
    while tracker.asked().is_empty() || given.trackers().await.unwrap().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    for round in 0..5 {
        let folder = Folder::new();
        let taker = session().await;
        let taken = taker
            .add(request_with(&torrent, &folder, &trackers))
            .unwrap();
        downloaded(&taken).await;
        taker.stop().await;
        let events = tracker.events();
        let last = &events[events.len() - 3..];
        assert_eq!(last, ["started", "completed", "stopped"], "round {round}");
    }
    // Another start is a new beginning.
    given.pause().await.unwrap();
    given.resume().await.unwrap();
    while !tracker
        .events()
        .ends_with(&["stopped".to_owned(), "started".to_owned()])
    {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    giver.stop().await;
    assert_no_tasks(1).await;
}

#[tokio::test]
async fn over_a_udp_tracker() {
    let torrent = album();
    let members = Members::default();
    let tracker = UdpTracker::start(move |_, request| {
        let peers = match request {
            Request::Announce { announce, .. } => {
                members.announce(announce.port, announce.event.as_str().unwrap_or(""))
            }
            _ => Vec::new(),
        };
        let peers: Vec<&str> = peers.iter().map(String::as_str).collect();
        let response: Response = proper(request, &peers);
        vec![response.to_bytes()]
    })
    .await;
    let [_, taken] = meet(&torrent, &[tracker.link("/announce")]).await;

    let announces: Vec<Announce> = tracker
        .asked()
        .into_iter()
        .filter_map(|request| match request {
            Request::Announce { announce, .. } => Some(announce),
            _ => None,
        })
        .collect();
    let events: Vec<Event> = announces.iter().map(|announce| announce.event).collect();
    use Event::{Completed, Started, Stopped};
    assert_eq!(events, [Started, Started, Completed, Stopped, Stopped]);
    let total = torrent.data.len() as u64;
    let last = &announces[3];
    assert_eq!((last.downloaded, last.left), (total, 0));
    assert_eq!(announces[4].uploaded, total);
    assert_eq!(taken.stats().downloaded, total);
    let ids: Vec<PeerId> = announces.iter().map(|announce| announce.peer_id).collect();
    assert!(ids[0] != ids[1] && ids[1] == ids[3] && ids[0] == ids[4]);
    assert_no_tasks(1).await;
}

#[tokio::test]
async fn a_tracker_that_never_answers_holds_up_nobody() {
    let torrent = album();
    let silent = UdpTracker::start(|_, _| Vec::new()).await;
    let trackers = [silent.link("/announce")];
    let folder = Folder::new();
    let session = session().await;
    let handle = session
        .add(request_with(&torrent, &folder, &trackers))
        .unwrap();
    until(&handle, "there", |stats| stats.bytes_wanted > 0).await;
    while silent.asked().is_empty() {
        tokio::task::yield_now().await;
    }
    let start = tokio::time::Instant::now();
    handle.pause().await.unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
    handle.stop().await.unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    session.stop().await;
    assert_no_tasks(1).await;
}
