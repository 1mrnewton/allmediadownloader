//! The distributed hash table (BEP 5): finding peers without a tracker.
//!
//! Every node has a random id. The peers of a torrent are kept by the nodes
//! whose ids are closest to its info-hash. A node knows many others close to
//! itself and a few far away, so it can find those nodes by asking ever
//! closer ones, about a dozen in all.
//!
//! - [`Node`] is all of that as plain state. It opens no socket and reads no
//!   clock: packets and the time go in, packets and [`Event`]s come out.
//! - [`krpc`] has the messages nodes send each other.
//! - [`Saved`] is what to keep from one run to the next.
//!
//! With the cargo feature `net`, which is on by default, `Dht` runs a node
//! on a UDP socket, in a task of its own.
//!
//! IPv4 only.
//!
//! # Hostile input
//!
//! Anyone can send a packet with any sender, and any node can lie. So:
//!
//! - An answer counts only if it has the four random bytes of a query and
//!   comes from the address that was asked. All others are dropped.
//! - A node gets into the routing table only after it has answered, and
//!   the default [`AddressRules`] let one IP address or network hold only a
//!   few places.
//! - A lookup asks a few nodes of each address and network first, and more
//!   of them only when nobody else is left. Nodes that name ever closer ones
//!   of their own do not keep the others from being asked.
//! - A peer is kept only for a node that shows it can receive packets at its
//!   address, by a token from an earlier answer.
//! - Queries are answered only [so often](MAX_REPLIES_PER_ADDRESS), because
//!   an answer is larger than its query.
//! - Every table has a limit: nodes, peers for each torrent and in all, the
//!   nodes and the queries of a lookup, packets waiting to be sent.
//!
//! What remains: someone with addresses in several networks can place nodes
//! around an info-hash and hide its peers or name false ones. And a lookup
//! asks only so many nodes: whoever answers it with invented ones wastes
//! some of its queries. A peer from here is a hint. The pieces it sends are
//! checked anyway.

mod id;
pub mod krpc;
mod limit;
mod lookup;
#[cfg(feature = "net")]
mod net;
mod node;
mod peers;
mod random;
mod routing;
mod rules;
mod saved;
mod tokens;

pub use id::{Contact, Distance, NodeId};
pub use limit::{MAX_REPLIES, MAX_REPLIES_PER_ADDRESS};
pub use lookup::{MAX_PEERS, MAX_QUERIES};
#[cfg(feature = "net")]
pub use net::{Dht, DhtConfig, Search, Stopped};
pub use node::{
    Event, LookupId, MAX_LOOKUPS, MAX_PACKET, Node, NodeOptions, QUERY_TIMEOUT, Report, Stats,
};
pub use peers::{MAX_PEERS_PER_TORRENT, MAX_STORED_PEERS, PEER_LIFE};
pub use random::{RandomBytes, SystemBytes};
pub use rules::AddressRules;
pub use saved::Saved;

/// Nodes on the internet that are there to help others in, to be given as
/// bootstrap addresses. Nothing in this crate uses them unless the caller
/// passes them on.
pub const WELL_KNOWN_BOOTSTRAP: [&str; 4] = [
    // BitTorrent, Inc. (Rainberry), which makes the BitTorrent client.
    "router.bittorrent.com:6881",
    // The Transmission project.
    "dht.transmissionbt.com:6881",
    // BitTorrent, Inc. again, for its client uTorrent.
    "router.utorrent.com:6881",
    // Arvid Norberg, who maintains the libtorrent library.
    "dht.libtorrent.org:25401",
];
