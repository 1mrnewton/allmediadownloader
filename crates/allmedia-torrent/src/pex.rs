//! Peer exchange (BEP 11): peers tell each other whom they are connected to.
//!
//! [`PexMessage`] is what goes over the connection. [`Outbox`] decides what
//! to tell each peer and when, and [`Inbox`] what to believe of the things
//! they tell us. None of them opens a socket or reads a clock: times are given
//! as a [`Duration`] since a moment that the caller has chosen once, and the
//! same calls give the same answers.
//!
//! # Private torrents
//!
//! A torrent with `private = 1` (BEP 27) gets its peers from its trackers and
//! from nowhere else. **The caller must ask [`is_allowed`]** and, when it says
//! no, make neither an [`Outbox`] nor an [`Inbox`], leave
//! [`PexMessage::NAME`] out of the extended handshake and ignore what comes
//! all the same. Neither type can check this, as they never see the torrent.
//!
//! Of a magnet link nobody can tell before its details are there. Ask then,
//! and if the answer is no, drop both, turn the extension off with another
//! handshake (its number is 0 then), and close the connections that came from
//! an [`Inbox`].
//!
//! # Use
//!
//! ```
//! use std::net::IpAddr;
//! use std::time::Duration;
//!
//! use allmedia_torrent::pex::{Inbox, Outbox, PexFlags, PexMessage, Received};
//!
//! let now = Duration::ZERO;
//! let ip = |last| IpAddr::from([203, 0, 113, last]);
//!
//! // We are connected to two peers, and the first speaks ut_pex.
//! let mut outbox = Outbox::new();
//! outbox.connected(1, ip(1), Some(6881), PexFlags::NONE);
//! outbox.connected(2, ip(2), Some(51413), PexFlags::SEED | PexFlags::REACHABLE);
//! outbox.speaks(1, true);
//! let (peer, message) = outbox.next(now).expect("there is news for it");
//! assert_eq!(peer, 1);
//! assert_eq!(outbox.next(now), None);
//! let payload = message.to_bytes();
//!
//! // At the other end, where we are the peer with the number 9:
//! let mut inbox = Inbox::new();
//! let message = PexMessage::from_bytes(&payload)?;
//! assert_eq!(inbox.received(9, ip(77), &message, now), Received::Taken(1));
//! let candidate = inbox.candidate().expect("an address to try");
//! assert_eq!(candidate.address.to_string(), "203.0.113.2:51413");
//! assert_eq!(candidate.source, 9);
//! # Ok::<(), allmedia_torrent::peer::ExtensionError>(())
//! ```
//!
//! # What we tell
//!
//! Only addresses of peers that we have, or had, a connection to, and only
//! what changed since the last message to the same peer. A message goes to a
//! peer at most once a minute, with 50 new addresses and 50 that are gone;
//! what does not fit waits for the next one. A peer is never told its own
//! address, nor one that it cannot reach because it is in a private network
//! that the peer is not in.
//!
//! BEP 11 also lets a client with few peers pass on some that it has already
//! disconnected from. That is left out: it is a way to say less than the
//! truth, and the DHT helps small swarms as well.
//!
//! # What we believe
//!
//! Everything in a message is a claim by a stranger, who may want to send
//! many clients to one victim, or to fill us with addresses under its
//! control. So:
//!
//! - One message a minute is read from each peer; what comes in between is
//!   ignored. A message may be ten seconds early, because not all of them
//!   travel at the same speed, but on average it stays one a minute.
//! - What cannot be connected to is dropped: port 0, multicast, unspecified
//!   and reserved addresses, and addresses of a private network, unless the
//!   peer that names them is in the same one.
//! - A source may name one port of a public IP address, not several.
//! - At most 200 addresses are remembered for each source and 2000 in all.
//!   When there is no more room, those that were tried are forgotten, the
//!   oldest first and before all those of peers that have left. After that
//!   the source with the most gives way.
//! - [`Inbox::candidate`] goes round the sources, so that none decides alone whom
//!   we connect to, and [`Candidate::source`] names the one that an address
//!   is from. If its addresses never answer, [`Inbox::ignore`] ends it.
//!
//! That a peer *lost* a connection is not used. It says nothing about whether
//! we can connect, and clients also report peers as gone that they only had
//! no room for.
//!
//! [`Duration`]: std::time::Duration

mod inbox;
mod message;
mod network;
mod outbox;

use std::time::Duration;

pub use inbox::{Candidate, Inbox, Received};
pub use message::{PexFlags, PexMessage, PexPeer};
pub use outbox::Outbox;

use crate::Info;

/// The shortest time between two messages to one peer, by BEP 11.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// Whether peers of this torrent may be exchanged at all: false for a private
/// one. See the [module](self) for what to do then.
pub fn is_allowed(info: &Info) -> bool {
    !info.is_private()
}
