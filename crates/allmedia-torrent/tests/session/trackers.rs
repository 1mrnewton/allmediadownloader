//! Peers that have nothing but a tracker to find each other.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use allmedia_torrent::bencode::Item;
use allmedia_torrent::session::{
    Session, TorrentHandle, TorrentRequest, TrackerInfo, TrackerState,
};
use allmedia_torrent::storage::{MemoryStorage, Selection};
use allmedia_torrent::tracker::udp::{Request, Response};
use allmedia_torrent::tracker::{Announce, Event};
use allmedia_torrent::{InfoHash, Metainfo, PeerId};
use tokio::time::{sleep, timeout};

use crate::servers::{HttpTracker, UdpTracker, ok, parameter, proper, response};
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
        sleep(Duration::from_millis(5)).await;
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
        sleep(Duration::from_millis(5)).await;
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

/// One of three bytes, with a tier for each of these trackers.
fn tiny(trackers: &[&HttpTracker], is_private: bool) -> Metainfo {
    let info = Item::dict([
        ("length", Item::from(3)),
        ("name", Item::from("a")),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(InfoHash::of(b"abc").as_bytes())),
        ("private", Item::from(i64::from(is_private))),
    ]);
    let tier = |tracker: &&HttpTracker| Item::list([Item::from(tracker.link("/announce"))]);
    let tiers = Item::list(trackers.iter().map(tier));
    let bytes = Item::dict([("announce-list", tiers), ("info", info)]).encode();
    Metainfo::from_bytes(&bytes).unwrap()
}

/// The next one would be asked after the interval of the first, which is a
/// quarter of an hour.
#[tokio::test]
async fn others_are_asked_if_the_first_tracker_names_too_few() {
    for is_private in [false, true] {
        let first = HttpTracker::saying(b"d8:intervali900e5:peers0:e").await;
        // Somebody at a port where nobody is.
        let second = HttpTracker::saying(b"d8:intervali900e5:peers6:\x7f\0\0\x01\0\x01e").await;
        let third = HttpTracker::saying(b"d8:intervali900e5:peers0:e").await;
        let metainfo = tiny(&[&first, &second, &third], is_private);
        let storage = MemoryStorage::new(metainfo.info(), Selection::all()).unwrap();
        let mut config = config();
        config.timing.next_tier = Duration::from_millis(20);
        let session = Session::start(config).await.unwrap();
        let request = TorrentRequest::new(metainfo, Arc::new(storage));
        let handle = session.add(request).unwrap();
        let asked = || [&first, &second, &third].map(|tracker| tracker.asked().len());
        if is_private {
            // It uses one at a time, and that one works.
            until_asked(&first).await;
            sleep(Duration::from_millis(400)).await;
            assert_eq!(asked(), [1, 0, 0]);
        } else {
            until(&handle, "a peer", |stats| stats.addresses == 1).await;
            until_asked(&third).await;
            let working = |tracker: &TrackerInfo| {
                let TrackerState::Working { peers, .. } = tracker.state else {
                    return None;
                };
                Some(peers)
            };
            let known = async {
                loop {
                    let trackers = handle.trackers().await.unwrap();
                    let peers = trackers.iter().map(working).collect::<Option<Vec<_>>>();
                    if let Some(peers) = peers {
                        return peers;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            };
            assert_eq!(timeout(LIMIT, known).await.unwrap(), [0, 1, 0]);
            // It still has nobody, and none of them is asked before its time.
            sleep(Duration::from_millis(400)).await;
            assert_eq!(asked(), [1, 1, 1]);
        }
        session.stop().await;
    }
}

/// A torrent without any peers that has heard from all of its trackers, on a
/// clock that the test moves on.
struct Hungry {
    session: Session,
    handle: TorrentHandle,
    trackers: Vec<HttpTracker>,
    is_offline: Arc<AtomicBool>,
}

impl Hungry {
    /// With trackers that say so, each a tier of its own.
    async fn new(replies: &[&'static [u8]]) -> Self {
        let is_offline = Arc::new(AtomicBool::new(false));
        let mut trackers = Vec::new();
        for reply in replies {
            let (reply, is_offline) = (*reply, is_offline.clone());
            let answer = move |_: &str| match is_offline.load(Ordering::Relaxed) {
                true => response("500 Oops", b""),
                false => ok(reply),
            };
            trackers.push(HttpTracker::start(answer).await);
        }
        let metainfo = tiny(&trackers.iter().collect::<Vec<_>>(), false);
        let storage = MemoryStorage::new(metainfo.info(), Selection::all()).unwrap();
        let session = session().await;
        let request = TorrentRequest::new(metainfo, Arc::new(storage));
        let handle = session.add(request).unwrap();
        let hungry = Self {
            session,
            handle,
            trackers,
            is_offline,
        };
        for at in 0..replies.len() {
            hungry.until(at, 1, true).await;
            hungry.pass(10).await;
        }
        hungry
    }

    /// The clock runs again when the trackers are asked, or the limits for
    /// that would pass at once.
    async fn pass(&self, seconds: u64) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
    }

    /// Waits until a tracker was asked so many times and that had an answer, or
    /// had none.
    async fn until(&self, at: usize, times: usize, is_answered: bool) {
        let asked = async {
            loop {
                let state = &self.handle.trackers().await.unwrap()[at].state;
                let is_so = match state {
                    TrackerState::Working { .. } => is_answered,
                    TrackerState::Failed { .. } => !is_answered,
                    _ => false,
                };
                if is_so && self.trackers[at].asked().len() >= times {
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        };
        let asked = timeout(LIMIT, asked).await;
        assert!(asked.is_ok(), "tracker {at} was not asked {times} times");
    }
}

/// The others have answered and rest for half an hour. The first one has to be
/// asked again after half a minute all the same.
#[tokio::test]
async fn a_short_failure_of_the_network_does_not_silence_the_trackers() {
    const REST: &[u8] = b"d8:intervali1800e5:peers0:e";
    let first = b"d8:intervali1800e12:min intervali300e5:peers0:e";
    let hungry = Hungry::new(&[first, REST, REST, REST]).await;
    hungry.is_offline.store(true, Ordering::Relaxed);
    hungry.pass(300).await;
    hungry.until(0, 2, false).await;
    hungry.is_offline.store(false, Ordering::Relaxed);
    hungry.pass(30).await;
    hungry.until(0, 3, true).await;
    let others = hungry.trackers[1..].iter();
    let asked: Vec<usize> = others.map(|tracker| tracker.asked().len()).collect();
    assert_eq!(asked, [1, 1, 1]);
    hungry.session.stop().await;
}

/// The first one fails, the second rests for two hours, and the third may be
/// asked every five minutes.
#[tokio::test]
async fn another_tier_is_asked_for_more_peers_while_the_first_fails() {
    const OFTEN: &[u8] = b"d8:intervali1800e12:min intervali300e5:peers0:e";
    let hungry = Hungry::new(&[OFTEN, b"d8:intervali7200e5:peers0:e", OFTEN]).await;
    hungry.is_offline.store(true, Ordering::Relaxed);
    hungry.pass(300).await;
    hungry.until(0, 2, false).await;
    hungry.pass(10).await;
    hungry.until(2, 2, false).await;
    assert_eq!(hungry.trackers[1].asked().len(), 1);
    hungry.session.stop().await;
}

async fn until_asked(tracker: &HttpTracker) {
    let asked = async {
        while tracker.asked().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(LIMIT, asked).await.unwrap();
}

/// Longer than any test takes: whoever waits for it is noticed.
const FOR_EVER: Duration = Duration::from_secs(3_600);

#[tokio::test]
async fn a_tracker_that_never_answers_holds_up_nobody() {
    let torrent = album();
    let silent = UdpTracker::start(|_, _| Vec::new()).await;
    let trackers = [silent.link("/announce")];
    let folder = Folder::new();
    for goodbye in [FOR_EVER, Duration::from_millis(100)] {
        let mut config = config();
        config.timing.goodbye = goodbye;
        let session = Session::start(config).await.unwrap();
        let request = request_with(&torrent, &folder, &trackers);
        let handle = session.add(request).unwrap();
        let asked = silent.asked().len();
        while silent.asked().len() == asked {
            sleep(Duration::from_millis(5)).await;
        }
        // It is being asked. A pause does not wait for that, however long
        // the tracker may take, and a stop as long as it was told.
        timeout(LIMIT, handle.pause()).await.unwrap().unwrap();
        if goodbye < LIMIT {
            timeout(LIMIT, handle.stop()).await.unwrap().unwrap();
        }
        // The first one is dropped with all it has.
    }
    assert_no_tasks(1).await;
}

#[tokio::test]
async fn a_tracker_that_refuses_is_told_from_one_that_is_not_there() {
    let torrent = album();
    let tracker = HttpTracker::saying(b"d14:failure reason9:not yourse").await;
    let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let gone = format!("http://{}/announce", nobody.local_addr().unwrap());
    drop(nobody);
    let trackers = [tracker.link("/announce"), gone];
    let folder = Folder::new();
    let session = session().await;
    let handle = session
        .add(request_with(&torrent, &folder, &trackers))
        .unwrap();
    let refused = async {
        loop {
            let asked = handle.trackers().await.unwrap();
            let refused = |tracker: &TrackerInfo| match &tracker.state {
                TrackerState::Failed { is_refusal, .. } => Some(*is_refusal),
                _ => None,
            };
            if let Some(refused) = asked.iter().map(refused).collect::<Option<Vec<_>>>() {
                return refused;
            }
            sleep(Duration::from_millis(5)).await;
        }
    };
    let refused = timeout(LIMIT, refused).await.unwrap();
    let trackers = handle.trackers().await.unwrap();
    assert_eq!(refused, [true, false], "{trackers:?}");
    session.stop().await;
}
