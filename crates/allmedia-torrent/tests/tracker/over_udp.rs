//! UDP trackers.

use std::net::SocketAddr;
use std::time::Duration;

use allmedia_torrent::tracker::udp::{Request, Response};
use allmedia_torrent::tracker::{AnnouncerOptions, Error, Swarm};
use tokio::net::UdpSocket;

use crate::servers::{CONNECTION, HttpTracker, UdpTracker, proper};
use crate::{INFO_HASH, LIMIT, UNFINISHED, announcer, quick};

const PEER: &str = "192.0.2.1:6881";

/// The peers one announce to `tracker` gives.
async fn peers_from(tracker: &UdpTracker) -> Vec<SocketAddr> {
    let mut announcer = quick(&[&[tracker.link("/announce")]]);
    let announced = announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    announced
        .reply
        .peers
        .iter()
        .map(|peer| peer.address)
        .collect()
}

fn transaction_id(request: &Request) -> u32 {
    match request {
        Request::Connect { transaction_id }
        | Request::Announce { transaction_id, .. }
        | Request::Scrape { transaction_id, .. } => *transaction_id,
    }
}

#[tokio::test]
async fn an_announce_connects_first() {
    let tracker = UdpTracker::start(|_, request| vec![proper(request, &[PEER]).to_bytes()]).await;
    let mut announcer = quick(&[&[tracker.link("/a?b=c")]]);
    let reply = announcer.announce(UNFINISHED, LIMIT).await.unwrap().reply;
    assert_eq!(reply.peers[0].address.to_string(), PEER);
    assert_eq!((reply.complete, reply.incomplete), (Some(1), Some(2)));
    // BEP 15 wants the whole interval respected.
    assert!(announcer.allowed_in() > Duration::from_secs(800));

    let asked = tracker.asked();
    let [
        Request::Connect { .. },
        Request::Announce {
            announce, url_data, ..
        },
    ] = &asked[..]
    else {
        panic!("a connect and an announce, not {asked:?}");
    };
    assert_eq!(announce.info_hash, INFO_HASH);
    assert_eq!(
        (announce.uploaded, announce.downloaded, announce.left),
        (1, 2, 3)
    );
    assert_eq!(url_data.as_bytes(), b"/a?b=c");
}

#[tokio::test]
async fn an_answer_after_two_lost_packets_is_accepted() {
    // First both are connect requests, then the announce is lost twice.
    let tracker = UdpTracker::start(|number, request| match number {
        0 | 1 => Vec::new(),
        _ => vec![proper(request, &[PEER]).to_bytes()],
    })
    .await;
    assert_eq!(peers_from(&tracker).await, [PEER.parse().unwrap()]);
    assert_eq!(tracker.kinds(), "ccca");

    let tracker = UdpTracker::start(|number, request| match number {
        1 | 2 => Vec::new(),
        _ => vec![proper(request, &[PEER]).to_bytes()],
    })
    .await;
    assert_eq!(peers_from(&tracker).await, [PEER.parse().unwrap()]);
    assert_eq!(tracker.kinds(), "caaa");
    // It is the same request each time, so a late answer still counts.
    let asked = tracker.asked();
    assert_eq!(asked[1], asked[3]);
}

/// While something blocks, a clock that is paused does not go on by itself.
/// Nothing does any more when this is dropped.
struct StandingClock {
    _end: std::sync::mpsc::Sender<()>,
}

impl StandingClock {
    fn new() -> Self {
        let (end, blocked) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || blocked.recv());
        Self { _end: end }
    }
}

/// Waits for something that takes none of the time on the runtime's clock.
async fn until(what: &str, is_so: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !is_so() {
        assert!(start.elapsed() < LIMIT, "not in time: {what}");
        tokio::task::yield_now().await;
    }
}

/// The clock of the runtime stands still, and the test moves it.
#[tokio::test(start_paused = true)]
async fn every_wait_is_twice_as_long_as_the_one_before() {
    let _clock = StandingClock::new();
    // It answers nobody but the test.
    let ours = Request::Connect {
        transaction_id: 0x7e57,
    };
    let tracker = UdpTracker::start({
        let ours = ours.clone();
        move |_, request| {
            if *request == ours {
                vec![vec![0]]
            } else {
                Vec::new()
            }
        }
    })
    .await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    // The tracker notes packets in the order they were sent in, so with its
    // answer to the test it has noted all that the announcer sent before. When
    // the clock was moved, the test is the first to run again, and the announcer
    // has yet to send. So the test lets it go first.
    let sent = async || {
        tokio::task::yield_now().await;
        socket
            .send_to(&ours.to_bytes(), tracker.address)
            .await
            .unwrap();
        socket.recv(&mut [0]).await.unwrap();
        tracker
            .asked()
            .iter()
            .filter(|request| **request != ours)
            .count()
    };

    let mut announcer = quick(&[&[tracker.link("")]]);
    let announcing = tokio::spawn(async move { announcer.announce(UNFINISHED, LIMIT).await });
    let mut looks = 0;
    while sent().await == 0 {
        looks += 1;
        assert!(looks < 10_000, "it asks nobody");
    }
    for (number, wait) in [50, 100, 200, 400].into_iter().enumerate() {
        tokio::time::advance(Duration::from_millis(wait - 2)).await;
        assert_eq!(sent().await, number + 1, "before {wait} ms");
        tokio::time::advance(Duration::from_millis(4)).await;
        assert_eq!(sent().await, number + 2, "after {wait} ms");
    }
    announcing.abort();
}

#[tokio::test]
async fn an_answer_to_another_transaction_does_not_end_the_wait() {
    let tracker = UdpTracker::start(|_, request| {
        let right = proper(request, &[PEER]).to_bytes();
        let mut wrong = proper(request, &["198.51.100.66:66"]).to_bytes();
        wrong[7] ^= 1;
        let mut refusal = Response::Error {
            transaction_id: !transaction_id(request),
            message: "not for you".to_owned(),
        }
        .to_bytes();
        refusal.truncate(12);
        // The right id, but the answer to something else.
        let other = Response::Scrape {
            transaction_id: transaction_id(request),
            swarms: Vec::new(),
        };
        vec![
            wrong,
            refusal,
            Vec::new(),
            vec![1; 5],
            other.to_bytes(),
            right,
        ]
    })
    .await;
    assert_eq!(peers_from(&tracker).await, [PEER.parse().unwrap()]);
    // Nothing was sent twice: the wait went on.
    assert_eq!(tracker.kinds(), "ca");
}

#[tokio::test]
async fn an_answer_from_another_address_is_not_heard() {
    // A tracker of two sockets: the wrong one always speaks first.
    let tracker = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let link = format!("udp://{}", tracker.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut buffer = [0; 2_048];
        for _ in 0..2 {
            let (length, client) = tracker.recv_from(&mut buffer).await.unwrap();
            let request = Request::read(&buffer[..length]).unwrap();
            let mut forged = proper(&request, &["198.51.100.66:66"]);
            if let Response::Connect { connection_id, .. } = &mut forged {
                *connection_id = 0xbad;
            }
            stranger.send_to(&forged.to_bytes(), client).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            // This checks that the request carries the right connection id.
            let answer = proper(&request, &[PEER]).to_bytes();
            tracker.send_to(&answer, client).await.unwrap();
        }
    });
    // The usual long wait, so that nothing is repeated.
    let mut announcer = announcer(&[&[link]]);
    let reply = announcer.announce(UNFINISHED, LIMIT).await.unwrap().reply;
    assert_eq!(reply.peers[0].address.to_string(), PEER);
    server.await.unwrap();
}

#[tokio::test]
async fn a_connection_id_serves_more_than_one_request() {
    let tracker = UdpTracker::start(|_, request| vec![proper(request, &[]).to_bytes()]).await;
    let mut announcer = quick(&[&[tracker.link("")]]);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    let swarms = announcer.scrape(&[INFO_HASH], LIMIT).await.unwrap();
    assert_eq!(swarms, [(INFO_HASH, Swarm::default())]);
    announcer.stop(UNFINISHED, LIMIT).await.unwrap();
    assert_eq!(tracker.kinds(), "casa");
}

#[tokio::test]
async fn a_connection_id_the_tracker_forgot_is_replaced() {
    // The third packet comes with an id from before a restart. One tracker
    // says that it does not know it, the other says nothing.
    for silent in [false, true] {
        let tracker = UdpTracker::start(move |number, request| match number {
            2 if silent => Vec::new(),
            2 => vec![
                Response::Error {
                    transaction_id: transaction_id(request),
                    message: "Connection ID mismatch".to_owned(),
                }
                .to_bytes(),
            ],
            _ => vec![proper(request, &[]).to_bytes()],
        })
        .await;
        let mut announcer = quick(&[&[tracker.link("")]]);
        announcer.announce(UNFINISHED, LIMIT).await.unwrap();
        announcer.scrape(&[INFO_HASH], LIMIT).await.unwrap();
        assert_eq!(tracker.kinds(), "cascs", "silent: {silent}");
    }
}

#[tokio::test]
async fn a_tracker_on_ipv6_gives_ipv6_peers() {
    let peer = "[2001:db8::1]:6881";
    let answer = move |_, request: &Request| vec![proper(request, &[peer]).to_bytes()];
    let Ok(tracker) = UdpTracker::start_on("[::1]:0", answer).await else {
        eprintln!("skipped: this machine has no IPv6");
        return;
    };
    assert_eq!(peers_from(&tracker).await, [peer.parse().unwrap()]);
}

#[tokio::test]
async fn a_refusal_ends_the_wait() {
    let tracker = UdpTracker::start(|_, request| {
        let refusal = Response::Error {
            transaction_id: transaction_id(request),
            message: "unregistered torrent".to_owned(),
        };
        vec![match request {
            Request::Connect { transaction_id } => Response::Connect {
                transaction_id: *transaction_id,
                connection_id: CONNECTION,
            }
            .to_bytes(),
            _ => refusal.to_bytes(),
        }]
    })
    .await;
    let mut announcer = announcer(&[&[tracker.link("")]]);
    let Err(Error::AllFailed(errors)) = announcer.announce(UNFINISHED, LIMIT).await else {
        panic!("the tracker refused");
    };
    assert_eq!(
        errors[0].1,
        Error::Failure("unregistered torrent".to_owned())
    );
    assert_eq!(tracker.kinds(), "ca");
}

/// The clock of the runtime stands still, and the test moves it.
#[tokio::test(start_paused = true)]
async fn a_silent_tracker_leaves_time_for_the_next_even_if_there_is_little() {
    let _clock = StandingClock::new();
    let plenty = Duration::from_secs(600);
    for (tracker_limit, limit, turn) in [
        (Duration::from_millis(100), plenty, 100),
        // Less than one tracker may take when there is plenty: half of it.
        (plenty, Duration::from_secs(2), 1_000),
    ] {
        let silent = UdpTracker::start(|_, _| Vec::new()).await;
        let backup = HttpTracker::saying(b"d5:peers0:e").await;
        let tiers: [&[String]; 2] = [&[silent.link("")], &[backup.link("/announce")]];
        let mut options = AnnouncerOptions::default();
        options.tracker_limit = tracker_limit;
        let mut announcer = announcer(&tiers).with_options(options);
        let announcing = tokio::spawn(async move { announcer.announce(UNFINISHED, limit).await });
        until("the first one is asked", || !silent.asked().is_empty()).await;
        tokio::time::advance(Duration::from_millis(turn - 2)).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(backup.asked().is_empty(), "before {turn} ms");
        tokio::time::advance(Duration::from_millis(4)).await;
        until("the next one has answered", || announcing.is_finished()).await;
        let announced = announcing.await.unwrap().unwrap();
        assert_eq!(
            announced.tracker.to_string(),
            format!("http://{}", backup.address)
        );
        assert_eq!(silent.kinds(), "c");
    }
}

#[tokio::test]
async fn trackers_there_was_no_time_for_are_named_as_not_asked() {
    let silent = UdpTracker::start(|_, _| Vec::new()).await;
    let backup = HttpTracker::saying(b"d5:peers0:e").await;
    let tiers: [&[String]; 2] = [&[silent.link("")], &[backup.link("/announce")]];
    let limit = Duration::from_millis(70);
    let result = announcer(&tiers).announce(UNFINISHED, limit).await;
    let Err(Error::AllFailed(errors)) = result else {
        panic!("nobody had the time to answer");
    };
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[1].1, Error::NotAsked);
    assert!(backup.asked().is_empty());
}
