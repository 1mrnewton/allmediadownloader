//! A passkey in a tracker link must not reach an error, `Debug` output or
//! the log.

use std::fmt::{Debug, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use allmedia_torrent::tracker::Error;
use allmedia_torrent::tracker::udp::{Request, Response};
use tracing::field::{Field, Visit};
use tracing::{Event, Metadata, Subscriber, span};

use crate::servers::{HttpTracker, UdpTracker, ok, response};
use crate::{INFO_HASH, LIMIT, UNFINISHED, dead_link, quick};

const PATH_KEY: &str = "0123456789abcdef";
const QUERY_KEY: &str = "fedcba9876543210";

/// A message is cut at 300 characters. The key begins shortly before that.
#[tokio::test]
async fn a_key_across_the_end_of_a_long_message_is_not_shown() {
    let tail = format!("/{PATH_KEY}/announce");
    for before in [270, 284, 290, 296, 299] {
        let text = format!("{} {PATH_KEY} and more", "x".repeat(before - 1));
        let shown = format!("{} ***", "x".repeat(before - 1));
        let shown: String = shown.chars().take(300).collect();
        let shown = shown.trim_end();

        let body = format!("d14:failure reason{}:{text}e", text.len());
        let refuses = HttpTracker::start(move |_| ok(body.as_bytes())).await;
        let udp_text = text.clone();
        let udp_refuses = UdpTracker::start(move |_, request| {
            vec![refusal(request, udp_text.clone()).to_bytes()]
        })
        .await;
        for link in [refuses.link(&tail), udp_refuses.link(&tail)] {
            let mut announcer = quick(&[&[link]]);
            for error in [
                announcer.announce(UNFINISHED, LIMIT).await.unwrap_err(),
                announcer.scrape(&[INFO_HASH], LIMIT).await.unwrap_err(),
            ] {
                let Error::AllFailed(errors) = &error else {
                    panic!("{error:?}");
                };
                let Error::Failure(reason) = &errors[0].1 else {
                    panic!("{error:?}");
                };
                assert!(reason.starts_with(shown), "{reason}");
                assert!(!reason.contains(&PATH_KEY[..1]), "{reason}");
            }
        }

        let body = format!("d15:warning message{}:{text}e", text.len());
        let warns = HttpTracker::start(move |_| ok(body.as_bytes())).await;
        let mut announcer = quick(&[&[warns.link(&tail)]]);
        let announced = announcer.announce(UNFINISHED, LIMIT).await.unwrap();
        let warning = announced.reply.warning.unwrap();
        assert!(warning.starts_with(shown), "{warning}");
        assert!(!warning.contains(&PATH_KEY[..1]), "{warning}");
    }
}

/// Links of other shapes, over the network. The unit tests have more of them.
#[tokio::test]
async fn a_refusal_that_repeats_the_key_of_an_unusual_link_is_cleaned() {
    let refuses = HttpTracker::start(|_| ok(b"d14:failure reason15:bad sEcReTkEy !e")).await;
    let udp_refuses = UdpTracker::start(|_, request| {
        vec![refusal(request, "bad sEcReTkEy !".to_owned()).to_bytes()]
    })
    .await;
    for tail in [
        "/a?SECRETKEY=",
        "/a?passkey=announceSECRETKEY",
        "/announceSECRETKEY",
        "/a?a=1;passkey=SECRETKEY",
        "/announce?a=b=SECRETKEY",
        "/SECRETKEY.announce",
        "/announce.php/x:SECRETKEY",
        "/%53ECRETKEY/announce",
    ] {
        for link in [refuses.link(tail), udp_refuses.link(tail)] {
            let mut announcer = quick(&[&[link]]);
            let result = announcer.announce(UNFINISHED, LIMIT).await;
            let Err(Error::AllFailed(errors)) = result else {
                panic!("the tracker refused");
            };
            assert_eq!(
                errors[0].1,
                Error::Failure("bad *** !".to_owned()),
                "{tail}"
            );
        }
    }
}

/// The answer of a UDP tracker that refuses whatever it is asked.
fn refusal(request: &Request, message: String) -> Response {
    let (Request::Connect { transaction_id }
    | Request::Announce { transaction_id, .. }
    | Request::Scrape { transaction_id, .. }) = request;
    Response::Error {
        transaction_id: *transaction_id,
        message,
    }
}

/// Keeps every log line there is, of every crate and level.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {field}={value:?}");
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
        span.record(&mut Fields(&mut self.0.lock().unwrap()));
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, values: &span::Record<'_>) {
        values.record(&mut Fields(&mut self.0.lock().unwrap()));
    }

    fn event(&self, event: &Event<'_>) {
        let mut log = self.0.lock().unwrap();
        let _ = write!(log, "\n{}", event.metadata().target());
        event.record(&mut Fields(&mut log));
    }

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

fn assert_discreet(text: &str) {
    for secret in [PATH_KEY, QUERY_KEY, "/announce", "/scrape", "passkey="] {
        assert!(!text.contains(secret), "{secret} is in: {text}");
    }
}

#[tokio::test]
async fn no_failure_shows_the_path_or_the_query_of_a_link() {
    // For the whole process, so the lines of the other tests are in it too:
    // they must be as discreet. Lines that had no listener until now are off
    // for good unless they are looked at again.
    let log = Log::default();
    tracing::subscriber::set_global_default(log.clone()).unwrap();
    tracing::callsite::rebuild_interest_cache();
    let tail = format!("/{PATH_KEY}/announce?passkey={QUERY_KEY}");

    // Everything that can go wrong with a tracker, one after another.
    let status = HttpTracker::start(|_| response("404 Not Found", b"")).await;
    let busy = HttpTracker::start(|_| response("503 Busy", b"")).await;
    let page = HttpTracker::start(|_| ok(b"<html>")).await;
    let cut =
        HttpTracker::start(|_| b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nd".to_vec()).await;
    let hangs_up = HttpTracker::start(|_| Vec::new()).await;
    let nonsense = HttpTracker::start(|_| b"no HTTP at all\r\n\r\n".to_vec()).await;
    let circle = HttpTracker::start(|target| {
        format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n").into()
    })
    .await;
    let elsewhere = HttpTracker::start(|target| {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: ftp://t.example{target}\r\nContent-Length: 0\r\n\r\n"
        )
        .into()
    })
    .await;
    // These two repeat what they were asked.
    let echo = HttpTracker::start(|_| {
        let reason = format!("passkey {QUERY_KEY} of {PATH_KEY} is unknown");
        ok(format!("d14:failure reason{}:{reason}e", reason.len()).as_bytes())
    })
    .await;
    let udp_echo = UdpTracker::start(|_, request| {
        let text = format!("unknown: {PATH_KEY} {QUERY_KEY}");
        vec![refusal(request, text).to_bytes()]
    })
    .await;
    let silent = UdpTracker::start(|_, _| Vec::new()).await;
    let dead = |link: String| link.replace("/announce", &tail);

    let links = [
        status.link(&tail),
        busy.link(&tail),
        page.link(&tail),
        cut.link(&tail),
        hangs_up.link(&tail),
        nonsense.link(&tail),
        circle.link(&tail),
        elsewhere.link(&tail),
        echo.link(&tail),
        udp_echo.link(&tail),
        dead(dead_link("http").await),
        dead(dead_link("https").await),
        dead(dead_link("udp").await),
        format!("wss://t.example{tail}"),
        format!("udp://t.example{tail}"),
        format!("http://t.example:99999{tail}"),
        tail.clone(),
    ];
    for link in links {
        let mut announcer = quick(&[std::slice::from_ref(&link)]);
        let error = announcer.announce(UNFINISHED, LIMIT).await.unwrap_err();
        let Error::AllFailed(errors) = &error else {
            panic!("{error:?}");
        };
        assert_eq!(errors.len(), 1);
        // Shown by `--nocapture`, to read the messages as a user would.
        println!("{error}");
        assert_discreet(&format!("{error} {error:?} {announcer:?}"));
        let error = announcer.scrape(&[INFO_HASH], LIMIT).await.unwrap_err();
        assert_discreet(&format!("{error} {error:?}"));
    }

    let mut announcer = quick(&[&[silent.link(&tail)]]);
    let error = announcer
        .announce(UNFINISHED, Duration::from_millis(100))
        .await;
    assert_discreet(&format!("{error:?} {announcer:?}"));

    // One that answers, with a warning that repeats the key.
    let warning = format!("{QUERY_KEY} expires soon");
    let body = format!("d15:warning message{}:{warning}e", warning.len());
    let working = HttpTracker::start(move |_| ok(body.as_bytes())).await;
    let mut announcer = quick(&[&[working.link(&tail)]]);
    let announced = announcer.announce(UNFINISHED, LIMIT).await.unwrap();
    assert_eq!(announced.reply.warning.as_deref(), Some("*** expires soon"));
    assert_discreet(&format!("{announced:?} {announcer:?}"));
    // The tracker itself did get the key.
    assert!(working.asked()[0].starts_with(&tail));

    let log = log.0.lock().unwrap();
    assert!(log.contains("no answer from a tracker"), "{log}");
    assert_discreet(&log);
}
