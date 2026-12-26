//! What to tell whom.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use super::INTERVAL;
use super::message::{PexFlags, PexMessage, PexPeer};
use super::network::{canonical, is_reachable};

/// Decides what each peer is told about the others.
///
/// `K` is the caller's name for a connection. See the [module](super) for the
/// rules.
#[derive(Debug, Clone)]
pub struct Outbox<K> {
    peers: BTreeMap<K, Peer>,
}

#[derive(Debug, Clone)]
struct Peer {
    ip: IpAddr,
    /// Where it accepts connections, if that is known.
    port: Option<u16>,
    flags: PexFlags,
    /// It wants to be told.
    speaks: bool,
    /// Whom it knows from us.
    told: BTreeSet<SocketAddr>,
    /// No message to it before this.
    due: Duration,
    /// There may be news for it.
    behind: bool,
}

impl Peer {
    fn address(&self) -> Option<SocketAddr> {
        let port = self.port.filter(|port| *port != 0)?;
        Some(SocketAddr::new(self.ip, port))
    }

    /// True if `address` may be named to this peer: it is not its own, and it
    /// can get there.
    fn may_know(&self, address: SocketAddr) -> bool {
        let own = match self.address() {
            Some(own) => own == address,
            // Any port at its IP address may be its own.
            None => self.ip == address.ip(),
        };
        !own && is_reachable(address, self.ip)
    }
}

impl<K: Copy + Ord> Outbox<K> {
    /// Nobody is connected yet.
    pub fn new() -> Self {
        Self {
            peers: BTreeMap::new(),
        }
    }

    /// A connection to a peer stands: the handshake of the torrent has been
    /// exchanged. An address that was only tried must not get here.
    ///
    /// `port` is where the peer accepts connections. If we connected to it,
    /// that is the port we used. If it connected to us, only its extended
    /// handshake tells ([`ExtendedHandshake::port`]); until then pass `None`,
    /// and nobody is told of it. Call this again when something of it becomes
    /// known.
    ///
    /// [`ExtendedHandshake::port`]: crate::peer::ExtendedHandshake::port
    pub fn connected(&mut self, peer: K, ip: IpAddr, port: Option<u16>, flags: PexFlags) {
        let ip = ip.to_canonical();
        let known = self.peers.entry(peer).or_insert(Peer {
            ip,
            port,
            flags,
            speaks: false,
            told: BTreeSet::new(),
            due: Duration::ZERO,
            behind: true,
        });
        (known.ip, known.port, known.flags) = (ip, port, flags);
        self.changed();
    }

    /// The peer's extended handshake says whether it speaks `ut_pex`. Only
    /// those that do are told anything.
    pub fn speaks(&mut self, peer: K, speaks: bool) {
        if let Some(peer) = self.peers.get_mut(&peer) {
            peer.speaks = speaks;
        }
    }

    /// The connection has ended.
    pub fn disconnected(&mut self, peer: K) {
        if self.peers.remove(&peer).is_some() {
            self.changed();
        }
    }

    fn changed(&mut self) {
        for peer in self.peers.values_mut() {
            peer.behind = true;
        }
    }

    /// The next message to send, and to whom. Call it until it returns `None`,
    /// after every change and at the [`deadline`](Self::deadline). What it
    /// returns counts as sent.
    pub fn next(&mut self, now: Duration) -> Option<(K, PexMessage)> {
        let is_due = |peer: &Peer| peer.speaks && peer.behind && peer.due <= now;
        if !self.peers.values().any(is_due) {
            return None;
        }
        // Two connections can lead to one address. It is gone when both are.
        let peers = self.peers.values();
        let connected: BTreeMap<SocketAddr, PexFlags> = peers
            .filter_map(|peer| Some((canonical(peer.address()?), peer.flags)))
            .collect();
        for (key, peer) in self.peers.iter_mut().filter(|(_, peer)| is_due(peer)) {
            let added = connected
                .iter()
                .filter(|(address, _)| !peer.told.contains(address) && peer.may_know(**address))
                .take(PexMessage::MAX_PEERS)
                .map(|(address, flags)| PexPeer {
                    address: *address,
                    flags: *flags,
                });
            let gone = peer.told.iter();
            let gone = gone.filter(|address| !connected.contains_key(address));
            let message = PexMessage {
                added: added.collect(),
                dropped: gone.take(PexMessage::MAX_PEERS).copied().collect(),
            };
            if message.is_empty() {
                peer.behind = false;
                continue;
            }
            for address in &message.dropped {
                peer.told.remove(address);
            }
            peer.told
                .extend(message.added.iter().map(|peer| peer.address));
            peer.due = now + INTERVAL;
            return Some((*key, message));
        }
        None
    }

    /// When to call [`next`](Self::next) again if nothing changes until then.
    pub fn deadline(&self) -> Option<Duration> {
        let peers = self.peers.values();
        peers
            .filter(|peer| peer.speaks && peer.behind)
            .map(|peer| peer.due)
            .min()
    }
}

impl<K: Copy + Ord> Default for Outbox<K> {
    fn default() -> Self {
        Self::new()
    }
}
