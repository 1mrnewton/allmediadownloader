//! Which tracker is told what, and when.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use allmedia_torrent::tracker::udp::Request;
use allmedia_torrent::tracker::{Announcer, Error, Event};

use crate::servers::{HttpTracker, UdpTracker, ok, parameter, proper, response};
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
async fn the_next_tiers_are_asked_for_more_peers_each_at_its_own_time() {
    let mut trackers = Vec::new();
    for _ in 0..3 {
        trackers.push(HttpTracker::saying(REPLY).await);
    }
    let links: Vec<_> = trackers.iter().map(|t| [t.link("/announce")]).collect();
    let tiers: Vec<&[String]> = links.iter().map(|tier| &tier[..]).collect();
    let mut announcer = announcer(&tiers);
    let asked = || trackers.iter().map(HttpTracker::events).collect::<Vec<_>>();
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    // Nobody is asked who has not been asked before, unless it is for peers.
    assert_eq!(announcer.more_in(false), None);
    assert_eq!(asked(), [vec!["started"], vec![], vec![]]);
    for more in [&trackers[1], &trackers[2]] {
        assert_eq!(announcer.more_in(true), Some(Duration::ZERO));
        let named = announcer.announce_more(UNFINISHED, true, LIMIT).await;
        let named = named.unwrap().tracker.to_string();
        assert_eq!(named, format!("http://{}", more.address));
    }
    // All of them have answered, and want to be left alone for a while.
    let error = announcer.announce_more(UNFINISHED, true, LIMIT).await;
    assert!(matches!(error, Err(Error::TooSoon(_))), "{error:?}");
    assert_about(announcer.more_in(true).unwrap(), 300);
    assert_about(announcer.more_in(false).unwrap(), 1_800);
    // The regular one is still the first.
    announcer.announce(FINISHED, LIMIT).await.unwrap();
    let one = || vec!["started"];
    assert_eq!(asked(), [vec!["started", "completed"], one(), one()]);

    announcer.stop(FINISHED, LIMIT).await.unwrap();
    let ends = asked().into_iter().map(|events| events.last().cloned());
    assert!(
        ends.into_iter()
            .all(|end| end.as_deref() == Some("stopped"))
    );
    assert_eq!(announcer.more_in(true), Some(Duration::ZERO), "anew");
}

/// Lets time pass for the announcer. The clock runs again when it talks to a
/// tracker, or its limits would pass while the answer is on its way.
async fn pass(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

/// For almost three hours nobody is found, and peers are wanted all the time.
#[tokio::test]
async fn a_tracker_that_names_no_least_interval_is_asked_for_more_at_its_interval() {
    const STEP: Duration = Duration::from_secs(20);
    let first = HttpTracker::saying(REPLY).await;
    let silent = HttpTracker::saying(b"d8:intervali1800e5:peers0:e").await;
    let short = HttpTracker::saying(b"d8:intervali1800e12:min intervali600e5:peers0:e").await;
    let links = [&first, &silent, &short].map(|tracker| [tracker.link("/announce")]);
    let mut announcer = announcer(&[&links[0], &links[1], &links[2]]);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    // Minutes before the next one would be due, so that it does not matter how
    // long the test takes itself.
    for _ in 0..(3 * 60 - 5) * 60 / STEP.as_secs() {
        while announcer.more_in(true) == Some(Duration::ZERO) {
            let more = announcer.announce_more(UNFINISHED, true, LIMIT).await;
            more.unwrap();
        }
        pass(STEP).await;
    }
    let asked = [&silent, &short].map(|tracker| tracker.asked().len());
    assert_eq!(asked, [6, 18]);
}

/// The first tracker fails once, so the second one serves for that time. What
/// it is asked then is no leave to ask it every minute later.
#[tokio::test]
async fn one_that_has_served_is_asked_for_more_at_its_interval_too() {
    let to_fail = Arc::new(AtomicBool::new(true));
    let is_broken = to_fail.clone();
    let first = HttpTracker::start(move |_| match is_broken.load(Ordering::Relaxed) {
        true => response("500 Oops", b""),
        false => ok(REPLY),
    })
    .await;
    let second = HttpTracker::saying(b"d8:intervali1800e5:peers0:e").await;
    let mut announcer = announcer(&[&[first.link("/announce")], &[second.link("/announce")]]);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    // It is the one in use.
    assert_about(announcer.allowed_in(), 60);
    to_fail.store(false, Ordering::Relaxed);
    pass(Duration::from_secs(60)).await;
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert_about(announcer.more_in(true).unwrap(), 1_740);
    assert_eq!((first.asked().len(), second.asked().len()), (2, 1));
}

#[tokio::test]
async fn one_that_gives_no_more_peers_is_left_alone() {
    let first = HttpTracker::saying(REPLY).await;
    let broken = HttpTracker::start(|_| response("500 Oops", b"")).await;
    let last = HttpTracker::saying(REPLY).await;
    let links = [&first, &broken, &last].map(|tracker| [tracker.link("/announce")]);
    let mut announcer = announcer(&[&links[0], &links[1], &links[2]]);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    let error = announcer.announce_more(UNFINISHED, true, LIMIT).await;
    assert!(matches!(&error, Err(Error::AllFailed(errors)) if errors.len() == 1));
    assert!(announcer.is_served(), "the first one still serves");
    announcer
        .announce_more(UNFINISHED, true, LIMIT)
        .await
        .unwrap();
    assert_about(announcer.more_in(true).unwrap(), 300);
    let asked = [&first, &broken, &last].map(|tracker| tracker.asked().len());
    assert_eq!(asked, [1, 1, 1]);
}

/// As when the program starts before there is a network.
#[tokio::test]
async fn one_that_failed_together_with_all_others_is_asked_as_soon_as_they_are() {
    let is_offline = Arc::new(AtomicBool::new(true));
    let mut trackers = Vec::new();
    for _ in 0..2 {
        let is_offline = is_offline.clone();
        let answer = move |_: &str| match is_offline.load(Ordering::Relaxed) {
            true => response("500 Oops", b""),
            false => ok(REPLY),
        };
        trackers.push(HttpTracker::start(answer).await);
    }
    let links = [0, 1].map(|at| [trackers[at].link("/announce")]);
    let mut announcer = announcer(&[&links[0], &links[1]]);
    let error = announcer.announce(UNFINISHED, LIMIT).await;
    assert!(matches!(&error, Err(Error::AllFailed(errors)) if errors.len() == 2));
    assert_about(announcer.due_in(), 30);

    is_offline.store(false, Ordering::Relaxed);
    pass(announcer.due_in()).await;
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert_eq!(announcer.more_in(true), Some(Duration::ZERO));
    let more = announcer.announce_more(UNFINISHED, true, LIMIT).await;
    let named = more.unwrap().tracker.to_string();
    assert_eq!(named, format!("http://{}", trackers[1].address));
}

/// Trackers that say so, each a tier of its own, and a switch that makes them
/// all fail.
async fn with_a_switch(replies: &[&'static [u8]]) -> (Vec<HttpTracker>, Arc<AtomicBool>) {
    let to_fail = Arc::new(AtomicBool::new(false));
    let mut trackers = Vec::new();
    for reply in replies {
        let (reply, is_broken) = (*reply, to_fail.clone());
        let answer = move |_: &str| match is_broken.load(Ordering::Relaxed) {
            true => response("500 Oops", b""),
            false => ok(reply),
        };
        trackers.push(HttpTracker::start(answer).await);
    }
    (trackers, to_fail)
}

/// An announcer for them that has heard from each.
async fn that_knows(trackers: &[HttpTracker]) -> Announcer {
    let links: Vec<_> = trackers.iter().map(|t| [t.link("/announce")]).collect();
    let tiers: Vec<&[String]> = links.iter().map(|tier| &tier[..]).collect();
    let mut announcer = announcer(&tiers);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    for _ in 1..trackers.len() {
        let more = announcer.announce_more(UNFINISHED, true, LIMIT).await;
        more.unwrap();
    }
    announcer
}

/// The second has named no least interval, and was asked for more peers only:
/// it is asked neither instead of the first nor every minute, and the first
/// does not wait for it.
#[tokio::test]
async fn a_first_tracker_that_fails_is_asked_again_soon_while_another_one_rests() {
    const PLAIN: &[u8] = b"d8:intervali1800e5:peers0:e";
    let (trackers, to_fail) = with_a_switch(&[PLAIN, PLAIN]).await;
    let mut announcer = that_knows(&trackers).await;
    let asked = || [&trackers[0], &trackers[1]].map(|tracker| tracker.asked().len());

    to_fail.store(true, Ordering::Relaxed);
    // More than the minute after which the one in use may be asked again.
    pass(Duration::from_secs(70)).await;
    for (round, pause) in [30, 60, 120].into_iter().enumerate() {
        let error = announcer.announce(UNFINISHED, LIMIT).await;
        assert!(matches!(&error, Err(Error::AllFailed(errors)) if errors.len() == 1));
        assert_eq!(asked(), [2 + round, 1]);
        assert!(!announcer.is_served() && announcer.has_answer());
        assert_about(announcer.due_in(), pause);
        pass(announcer.due_in()).await;
    }
    to_fail.store(false, Ordering::Relaxed);
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert!(announcer.is_served());
    assert_about(announcer.due_in(), 1_800);
    assert_eq!(asked(), [5, 1]);
}

/// The third may be asked for more peers while the first fails and the second
/// rests. That it fails too is no reason to leave it alone for longer.
#[tokio::test]
async fn one_that_fails_while_the_first_does_is_asked_as_soon_as_that_one() {
    let resting = b"d8:intervali7200e12:min intervali7200e5:peers0:e";
    let (trackers, to_fail) = with_a_switch(&[REPLY, resting, REPLY]).await;
    let mut announcer = that_knows(&trackers).await;

    to_fail.store(true, Ordering::Relaxed);
    pass(Duration::from_secs(300)).await;
    announcer.announce(UNFINISHED, LIMIT).await.unwrap_err();
    assert_eq!(announcer.more_in(true), Some(Duration::ZERO));
    let error = announcer.announce_more(UNFINISHED, true, LIMIT).await;
    assert!(matches!(&error, Err(Error::AllFailed(errors)) if errors.len() == 1));
    let more_in = announcer.more_in(true).unwrap();
    assert!(!more_in.is_zero() && more_in <= Duration::from_secs(30));

    to_fail.store(false, Ordering::Relaxed);
    pass(Duration::from_secs(30)).await;
    announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    let more = announcer.announce_more(UNFINISHED, true, LIMIT).await;
    let named = more.unwrap().tracker.to_string();
    assert_eq!(named, format!("http://{}", trackers[2].address));
    let asked = trackers.iter().map(|tracker| tracker.asked().len());
    assert_eq!(asked.collect::<Vec<_>>(), [3, 1, 3]);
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
