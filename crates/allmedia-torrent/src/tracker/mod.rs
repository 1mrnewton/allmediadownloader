//! Trackers: the servers a client asks for the other peers of a torrent.
//!
//! What a client says and hears is plain data here, with no I/O:
//!
//! - [`Announce`] is what it tells a tracker, [`Reply`] what comes back, and
//!   [`Swarm`] the counts of a scrape.
//! - [`http`] turns an announce into a link and reads the bencoded reply
//!   (BEP 3, 7, 23, 48).
//! - [`udp`] has the packets of the UDP protocol (BEP 15, 41).
//! - [`Tiers`] is the order trackers are asked in (BEP 12).
//!
//! With the cargo feature `net`, which is on by default, `Announcer` does the
//! asking: it goes through the tiers of a torrent over HTTP and UDP, keeps to
//! the intervals and sends the events.
//!
//! # Links hold secrets
//!
//! A private tracker knows its members by a key in the path or the query of
//! its link. No error, `Debug` output or log line of this module holds
//! either: they name a tracker by a [`TrackerName`], its scheme and host.

mod announce;
mod error;
pub mod http;
mod link;
#[cfg(feature = "net")]
mod net;
mod reply;
#[cfg(feature = "net")]
mod secrets;
mod tiers;
pub mod udp;

pub use announce::{Announce, Event, random_key};
pub use error::Error;
pub use link::TrackerName;
#[cfg(feature = "net")]
pub(crate) use net::LAST_RETRY;
pub use net::{Announced, Announcer, AnnouncerOptions, Progress};
pub use reply::{DEFAULT_INTERVAL, MAX_INTERVAL, MAX_PEERS, MIN_INTERVAL, Peer, Reply, Swarm};
pub use tiers::Tiers;

/// The most info-hashes one scrape may carry, over HTTP as over UDP. It is
/// what fits a UDP packet that no network has to split (BEP 15).
pub const MAX_SCRAPE_HASHES: usize = 74;
