//! The announcer against trackers that run in the test itself, on 127.0.0.1.

// Helpers, not only tests, may panic when something cannot be set up.
#![allow(clippy::unwrap_used)]

#[path = "tracker/events.rs"]
mod events;
#[path = "tracker/over_http.rs"]
mod over_http;
#[path = "tracker/over_udp.rs"]
mod over_udp;
#[path = "tracker/secrets.rs"]
mod secrets;
#[path = "tracker/servers.rs"]
mod servers;

use std::time::Duration;

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::tracker::{Announcer, AnnouncerOptions, Progress, Tiers};
use allmedia_torrent::{InfoHash, PeerId};

/// More than any test needs on a busy machine.
const LIMIT: Duration = Duration::from_secs(20);

/// Bytes that must not go into a link as they are.
const INFO_HASH: InfoHash = InfoHash::new(*b"%&\x00\xff +#?=/abc\r\n\x7f\x80~yz");

const PEER_ID: PeerId = PeerId::new(*b"-AM0100-abcdefghijkl");

/// A download with bytes left.
const UNFINISHED: Progress = Progress {
    uploaded: 1,
    downloaded: 2,
    left: 3,
};

const FINISHED: Progress = Progress {
    uploaded: 1,
    downloaded: 5,
    left: 0,
};

/// An announcer that asks the tiers as they are given, not shuffled.
fn announcer(tiers: &[&[String]]) -> Announcer {
    let net = Net::new(&NetConfig::default()).unwrap();
    let tiers = Tiers::new(tiers.iter().copied(), |bound| bound - 1);
    Announcer::new(net, INFO_HASH, PEER_ID, 6881, tiers).unwrap()
}

/// The same, with a short first wait for UDP trackers.
fn quick(tiers: &[&[String]]) -> Announcer {
    let mut options = AnnouncerOptions::default();
    options.udp_wait = Duration::from_millis(50);
    announcer(tiers).with_options(options)
}

/// The link of a port nobody listens on.
async fn dead_link(scheme: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    format!("{scheme}://{}/announce", listener.local_addr().unwrap())
}

#[test]
fn the_futures_can_move_between_threads() {
    fn check<T: Send>(_: T) {}
    fn all(announcer: &mut Announcer) {
        check(announcer.announce(UNFINISHED, LIMIT));
        check(announcer.announce_more(UNFINISHED, true, LIMIT));
        check(announcer.stop(UNFINISHED, LIMIT));
        check(announcer.scrape(&[INFO_HASH], LIMIT));
    }
    let _ = all;
}
