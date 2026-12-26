//! Peer exchange in a swarm: joins [`Outbox`] and [`Inbox`], and keeps count
//! of what the word of each peer was worth.
//!
//! A private torrent has none of this.
//!
//! # What a liar can cost us
//!
//! The [`Inbox`] has the rules on how much is read and remembered. What is
//! left is that made-up addresses are dialled. So the owner takes only a few
//! at a time ([`candidates`](Exchange::candidates)) and reports what became
//! of each ([`tried`](Exchange::tried)). An IP address may name
//! [`FREE_FAILURES`] addresses at which nobody is, and [`FOR_EACH_PEER`] more
//! for each peer that was really there. After that nobody is listened to
//! from there. Honest peers name many as well that cannot be reached, because
//! a router is in the way or they have just left; but some are there.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tracing::debug;

use crate::pex::{Inbox, Outbox, PexFlags, PexMessage};
use crate::picker::PeerKey;

/// So many addresses without anybody there we take from an IP address.
pub(super) const FREE_FAILURES: u32 = 50;

/// So many more for each peer that was there.
const FOR_EACH_PEER: u32 = 10;

/// How many IP addresses are remembered with what their word was worth.
const MOST_RECORDS: usize = 1_000;

/// How many addresses are remembered with who named them.
const MOST_NAMED: usize = 1_000;

/// What we know of a connection.
#[derive(Debug, Clone, Copy)]
struct Partner {
    ip: IpAddr,
    port: Option<u16>,
    flags: PexFlags,
}

/// What became of the addresses that somebody named.
#[derive(Debug, Clone, Copy, Default)]
struct Record {
    failures: u32,
    peers: u32,
}

impl Record {
    fn is_bad(self) -> bool {
        self.failures >= FREE_FAILURES.saturating_add(self.peers.saturating_mul(FOR_EACH_PEER))
    }
}

/// See the [module](self).
#[derive(Debug, Default)]
pub(super) struct Exchange {
    outbox: Outbox<PeerKey>,
    inbox: Inbox<PeerKey>,
    partners: BTreeMap<PeerKey, Partner>,
    /// Who named the addresses that were given out and of which nobody has
    /// said yet what became of them.
    named: HashMap<SocketAddr, IpAddr>,
    records: BTreeMap<IpAddr, Record>,
}

impl Exchange {
    /// A connection stands. `port` is where the peer was dialled; if it has
    /// connected to us, it may [say](Self::listens) later where it listens.
    pub(super) fn joined(&mut self, key: PeerKey, ip: IpAddr, port: Option<u16>) {
        let flags = match port {
            Some(_) => PexFlags::REACHABLE,
            None => PexFlags::NONE,
        };
        self.partners.insert(key, Partner { ip, port, flags });
        self.tell(key);
    }

    fn tell(&mut self, key: PeerKey) {
        if let Some(partner) = self.partners.get(&key) {
            let Partner { ip, port, flags } = *partner;
            self.outbox.connected(key, ip, port, flags);
        }
    }

    /// A peer that connected to us accepts connections on this port, or says
    /// so.
    pub(super) fn listens(&mut self, key: PeerKey, port: u16) {
        if let Some(partner) = self.partners.get_mut(&key)
            && partner.port.is_none()
        {
            partner.port = Some(port);
            self.tell(key);
        }
    }

    /// The peer has every piece.
    pub(super) fn is_seed(&mut self, key: PeerKey) {
        if let Some(partner) = self.partners.get_mut(&key)
            && !partner.flags.contains(PexFlags::SEED)
        {
            partner.flags = partner.flags | PexFlags::SEED;
            self.tell(key);
        }
    }

    /// Whether the peer wants to be told of others.
    pub(super) fn speaks(&mut self, key: PeerKey, speaks: bool) {
        self.outbox.speaks(key, speaks);
    }

    pub(super) fn left(&mut self, key: PeerKey) {
        self.partners.remove(&key);
        self.outbox.disconnected(key);
        self.inbox.left(key);
    }

    /// A peer has sent a message. One that makes no sense is passed over:
    /// clients get this wrong in many ways, and there is nothing in it that
    /// we need.
    pub(super) fn received(&mut self, key: PeerKey, payload: &[u8], now: Duration) {
        let Some(partner) = self.partners.get(&key) else {
            return;
        };
        if self
            .records
            .get(&partner.ip)
            .is_some_and(|record| record.is_bad())
        {
            return;
        }
        match PexMessage::from_bytes(payload) {
            Ok(message) => {
                self.inbox.received(key, partner.ip, &message, now);
            }
            Err(error) => debug!(%error, "a peer exchange message without sense"),
        }
    }

    /// The next message to send, and to whom.
    pub(super) fn next(&mut self, now: Duration) -> Option<(PeerKey, PexMessage)> {
        self.outbox.next(now)
    }

    /// Up to `how_many` addresses to dial. Those who named them have their
    /// turns.
    pub(super) fn candidates(&mut self, how_many: usize) -> Vec<SocketAddr> {
        let mut candidates = Vec::new();
        while candidates.len() < how_many
            && let Some(candidate) = self.inbox.candidate()
        {
            // Of one that has left it does not matter any more who it was.
            if let Some(source) = self.partners.get(&candidate.source)
                && self.named.len() < MOST_NAMED
            {
                self.named.insert(candidate.address, source.ip);
            }
            candidates.push(candidate.address);
        }
        candidates
    }

    /// Nobody will dial an address that was given out: it was known already.
    pub(super) fn forget(&mut self, address: SocketAddr) {
        self.named.remove(&address);
    }

    /// Somebody was there under an address that was given out, or not.
    pub(super) fn tried(&mut self, address: SocketAddr, is_there: bool) {
        let Some(ip) = self.named.remove(&address) else {
            return;
        };
        if self.records.len() >= MOST_RECORDS && !self.records.contains_key(&ip) {
            self.records.pop_first();
        }
        let record = self.records.entry(ip).or_default();
        if is_there {
            record.peers = record.peers.saturating_add(1);
        } else {
            record.failures = record.failures.saturating_add(1);
        }
        if record.is_bad() {
            debug!(%ip, "names only addresses where nobody is");
            let same = self.partners.iter().filter(|(_, partner)| partner.ip == ip);
            for (key, _) in same {
                self.inbox.ignore(*key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pex::PexPeer;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([203, 0, 113, last])
    }

    fn message(first: u8, count: u8) -> Vec<u8> {
        let peer = |number| PexPeer {
            address: SocketAddr::from(([198, 51, first, number], 9)),
            flags: PexFlags::NONE,
        };
        let message = PexMessage {
            added: (0..count).map(peer).collect(),
            dropped: Vec::new(),
        };
        message.to_bytes()
    }

    #[test]
    fn whoever_names_only_the_dead_is_not_listened_to() {
        let mut exchange = Exchange::default();
        let (liar, honest) = (PeerKey(1), PeerKey(2));
        exchange.joined(liar, ip(1), Some(1));
        exchange.joined(honest, ip(2), Some(1));
        let mut now = Duration::ZERO;
        let mut dialled = 0;
        for round in 1..200_u8 {
            exchange.received(liar, &message(round, 50), now);
            now += Duration::from_secs(60);
            for address in exchange.candidates(20) {
                dialled += 1;
                exchange.tried(address, false);
            }
        }
        assert!((50..=70).contains(&dialled), "{dialled}");
        // Also under another name.
        exchange.left(liar);
        exchange.joined(PeerKey(3), ip(1), Some(1));
        exchange.received(PeerKey(3), &message(201, 50), now);
        assert!(exchange.candidates(20).is_empty());

        // One in ten is enough.
        for round in 1..100_u8 {
            exchange.received(honest, &message(round, 50), now);
            now += Duration::from_secs(60);
            for (number, address) in exchange.candidates(50).into_iter().enumerate() {
                exchange.tried(address, number % 10 == 0);
            }
        }
        exchange.received(honest, &message(202, 50), now);
        assert_eq!(exchange.candidates(50).len(), 50);
    }

    #[test]
    fn peers_hear_of_one_another_once_it_is_known_where_they_listen() {
        let mut exchange = Exchange::default();
        let (first, second) = (PeerKey(1), PeerKey(2));
        exchange.joined(first, ip(1), Some(6881));
        exchange.speaks(first, true);
        exchange.joined(second, ip(2), None);
        assert_eq!(exchange.next(Duration::ZERO), None);
        exchange.is_seed(second);
        exchange.listens(second, 7000);
        // The first word counts.
        exchange.listens(second, 7001);
        let (key, message) = exchange.next(Duration::ZERO).unwrap();
        assert_eq!(key, first);
        let told = PexPeer {
            address: SocketAddr::new(ip(2), 7000),
            flags: PexFlags::SEED,
        };
        assert_eq!(message.added, [told]);
        assert_eq!(exchange.next(Duration::ZERO), None);
        exchange.received(first, b"nonsense", Duration::ZERO);
        assert!(exchange.candidates(9).is_empty());
    }
}
