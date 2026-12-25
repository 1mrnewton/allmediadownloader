//! Which tracker is told what, and when.

use std::time::Duration;

use allmedia_torrent::tracker::udp::Request;
use allmedia_torrent::tracker::{Error, Event};

use crate::servers::{HttpTracker, UdpTracker, parameter, proper, response};
use crate::{FINISHED, LIMIT, UNFINISHED, announcer, dead_link, quick};

const REPLY: &[u8] = b"d8:intervali1800e12:min intervali300e5:peers0:10:tracker id4:a&%be";

/// Checks a wait that has only just begun.
fn assert_about(wait: Duration, seconds: u64) {
    let whole = Duration::from_secs(seconds);
    assert!(wait <= whole && wait + LIMIT > whole, "{wait:?}");
}

#[tokio::test]
async fn a_download_is_started_completed_and_stopped() {
    let tracker = HttpTracker::saying(REPLY).await;
    let mut announcer = announcer(&[&[tracker.link("/announce")]]);
    assert_eq!(announcer.due_in(), Duration::ZERO);

    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert_about(announcer.due_in(), 1_800);
    assert_about(announcer.allowed_in(), 300);

    // The tracker wants no regular announce yet, so none is sent.
    let error = announcer.announce(UNFINISHED, LIMIT).await.unwrap_err();
    assert!(matches!(error, Error::TooSoon(wait) if wait <= Duration::from_secs(300)));
    // But it wants to know of this at once, and only once.
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    let error = announcer.announce(FINISHED, LIMIT).await.unwrap_err();
    assert!(matches!(error, Error::TooSoon(_)));

    announcer.stop(FINISHED, LIMIT).await.unwrap();
    assert_eq!(tracker.events(), ["started", "completed", "stopped"]);

    let asked = tracker.asked();
    let values = |name| -> Vec<Option<&str>> {
        asked.iter().map(|target| parameter(target, name)).collect()
    };
    assert_eq!(values("left"), [Some("3"), Some("0"), Some("0")]);
    assert_eq!(values("numwant"), [None, None, Some("0")]);
    // What the tracker gave out comes back to it.
    assert_eq!(
        values("trackerid"),
        [None, Some("a%26%25b"), Some("a%26%25b")]
    );
    // One key for all.
    assert_eq!(values("key")[0], values("key")[2]);

    // After a stop there is nobody left to say goodbye to, and an announce
    // is a new start.
    announcer.stop(FINISHED, LIMIT).await.unwrap();
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    assert_eq!(tracker.events()[3..], ["started"]);
}

#[tokio::test]
async fn a_seed_from_the_start_never_completes() {
    let tracker = HttpTracker::saying(REPLY).await;
    let mut announcer = announcer(&[&[tracker.link("/announce")]]);
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    let error = announcer.announce(FINISHED, LIMIT).await.unwrap_err();
    assert!(matches!(error, Error::TooSoon(_)));
    assert_eq!(tracker.events(), ["started"]);
}

#[tokio::test]
async fn only_trackers_that_answered_hear_of_the_stop() {
    let broken = HttpTracker::start(|_| response("500 Oops", b"")).await;
    let refusing = HttpTracker::saying(b"d14:failure reason2:noe").await;
    let working = UdpTracker::start(|_, request| vec![proper(request, &[]).to_bytes()]).await;
    let unused = HttpTracker::saying(REPLY).await;
    let mut announcer = quick(&[
        &[broken.link("/announce"), refusing.link("/announce")],
        &[working.link("/announce"), unused.link("/announce")],
    ]);

    // Nobody has answered: nobody is told.
    announcer.stop(UNFINISHED, LIMIT).await.unwrap();
    assert!(broken.asked().is_empty());

    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    announcer.stop(UNFINISHED, LIMIT).await.unwrap();
    assert_eq!(broken.events(), ["started"]);
    assert_eq!(refusing.events(), ["started"]);
    assert!(unused.asked().is_empty());
    let events: Vec<Event> = working
        .asked()
        .iter()
        .filter_map(|request| match request {
            Request::Announce { announce, .. } => Some(announce.event),
            _ => None,
        })
        .collect();
    assert_eq!(events, [Event::Started, Event::Stopped]);
}

#[tokio::test]
async fn a_dead_first_tracker_gives_way_to_the_next_of_its_tier() {
    // The first refuses connections, the second answers but not usefully.
    let dead = dead_link("http").await;
    let broken = HttpTracker::start(|_| response("503 Busy", b"")).await;
    let working = HttpTracker::saying(REPLY).await;
    let backup = HttpTracker::saying(REPLY).await;
    let first = [
        dead.clone(),
        broken.link("/announce"),
        working.link("/announce"),
    ];
    let mut announcer = announcer(&[&first, &[backup.link("/announce")]]);

    let announced = announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert_eq!(
        announced.tracker.to_string(),
        format!("http://{}", working.address)
    );
    let order: Vec<&str> = announcer.tiers().iter().collect();
    assert_eq!(
        order,
        [&first[2], &dead, &first[1], &backup.link("/announce")]
    );

    // From now on the one that works is asked first.
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    assert_eq!(working.events(), ["started", "completed"]);
    assert_eq!(broken.asked().len(), 1);
    assert!(backup.asked().is_empty());
}

#[tokio::test]
async fn the_first_tier_is_asked_first_every_time() {
    let broken = HttpTracker::start(|_| response("500 Oops", b"")).await;
    let backup = HttpTracker::saying(REPLY).await;
    let mut announcer = announcer(&[&[broken.link("/announce")], &[backup.link("/announce")]]);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    // It never answered, so for it the download has yet to start.
    assert_eq!(broken.events(), ["started", "started"]);
    assert_eq!(backup.events(), ["started", "completed"]);
}

#[tokio::test]
async fn failures_are_all_named_and_put_off_the_next_try() {
    let broken = HttpTracker::start(|_| response("404 Not Found", b"<html>")).await;
    let refusing =
        HttpTracker::start(|_| response("400 Bad Request", b"d14:failure reason2:noe")).await;
    let mut announcer = announcer(&[
        &[broken.link("/announce"), refusing.link("/announce")],
        &["wss://t.example/announce".to_owned()],
    ]);
    let Err(Error::AllFailed(errors)) = announcer.announce(UNFINISHED, LIMIT).await else {
        panic!("no tracker can have answered");
    };
    let kinds: Vec<&Error> = errors.iter().map(|(_, error)| error).collect();
    assert!(matches!(
        kinds[..],
        [Error::Status(404), Error::Failure(reason), Error::UnsupportedLink(_)] if reason == "no"
    ));
    assert_about(announcer.due_in(), 30);
    // A try before that is up to the caller.
    assert_eq!(announcer.allowed_in(), Duration::ZERO);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap_err();
    assert_about(announcer.due_in(), 60);
}

#[tokio::test]
async fn a_torrent_without_trackers_says_so() {
    let mut announcer = announcer(&[]);
    let error = announcer.announce(UNFINISHED, LIMIT).await;
    assert_eq!(error, Err(Error::NoTrackers));
    announcer.stop(UNFINISHED, LIMIT).await.unwrap();
}
