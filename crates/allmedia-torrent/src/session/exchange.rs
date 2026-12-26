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
//!
//! The [`Records`] of that hold for the life of the torrent. Connections, and
//! the swarm with them, come and go; the owner hands the records over to the
//! next one. Nor does it help a liar to leave before its addresses are
//! dialled.

use std::collections::BTreeMap;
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

/// What the word of each IP address was worth.
#[derive(Debug, Default)]
pub(super) struct Records(BTreeMap<IpAddr, Record>);

impl Records {
    fn is_bad(&self, ip: IpAddr) -> bool {
        self.0.get(&ip).is_some_and(|record| record.is_bad())
    }
}

/// See the [module](self).
#[derive(Debug, Default)]
pub(super) struct Exchange {
    outbox: Outbox<PeerKey>,
    /// A peer is known here with its IP address, because what it has told
    /// stays when it leaves.
    inbox: Inbox<(PeerKey, IpAddr)>,
    partners: BTreeMap<PeerKey, Partner>,
    pub(super) records: Records,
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
        self.outbox.disconnected(key);
        if let Some(partner) = self.partners.remove(&key) {
            self.inbox.left((key, partner.ip));
        }
    }

    /// A peer has sent a message. One that makes no sense is passed over:
    /// clients get this wrong in many ways, and there is nothing in it that
    /// we need.
    pub(super) fn received(&mut self, key: PeerKey, payload: &[u8], now: Duration) {
        let Some(&Partner { ip, .. }) = self.partners.get(&key) else {
            return;
        };
        if self.records.is_bad(ip) {
            return;
        }
        match PexMessage::from_bytes(payload) {
            Ok(message) => {
                self.inbox.received((key, ip), ip, &message, now);
            }
            Err(error) => debug!(%error, "a peer exchange message without sense"),
        }
    }

    /// The next message to send, and to whom.
    pub(super) fn next(&mut self, now: Duration) -> Option<(PeerKey, PexMessage)> {
        self.outbox.next(now)
    }

    /// Up to `how_many` addresses to dial, each with the IP address of the
    /// peer that named it. Those who named them have their turns.
    pub(super) fn candidates(&mut self, how_many: usize) -> Vec<(SocketAddr, IpAddr)> {
        let mut candidates = Vec::new();
        while candidates.len() < how_many
            && let Some(candidate) = self.inbox.candidate()
        {
            let (_, witness) = candidate.source;
            if self.records.is_bad(witness) {
                self.inbox.ignore(candidate.source);
            } else {
                candidates.push((candidate.address, witness));
            }
        }
        candidates
    }

    /// Somebody was there under an address that `witness` had named, or not.
    /// False if nothing that it says is worth a try any more.
    pub(super) fn tried(&mut self, witness: IpAddr, is_there: bool) -> bool {
        let records = &mut self.records.0;
        if records.len() >= MOST_RECORDS && !records.contains_key(&witness) {
            records.pop_first();
        }
        let record = records.entry(witness).or_default();
        if is_there {
            record.peers = record.peers.saturating_add(1);
        } else {
            record.failures = record.failures.saturating_add(1);
        }
        let is_bad = record.is_bad();
        if is_bad {
            debug!(ip = %witness, "names only addresses where nobody is");
        }
        !is_bad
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
            for (_, witness) in exchange.candidates(20) {
                assert_eq!(witness, ip(1));
                dialled += 1;
                exchange.tried(witness, false);
            }
        }
        assert!((50..=70).contains(&dialled), "{dialled}");
        // Also under another name, and in the next swarm.
        exchange.left(liar);
        exchange.joined(PeerKey(3), ip(1), Some(1));
        exchange.received(PeerKey(3), &message(201, 50), now);
        assert!(exchange.candidates(20).is_empty());
        let mut next = Exchange {
            records: std::mem::take(&mut exchange.records),
            ..Exchange::default()
        };
        next.joined(PeerKey(4), ip(1), Some(1));
        next.received(PeerKey(4), &message(202, 50), now);
        assert!(next.candidates(20).is_empty());

        // One in ten is enough.
        for round in 1..100_u8 {
            exchange.received(honest, &message(round, 50), now);
            now += Duration::from_secs(60);
            for (number, (_, witness)) in exchange.candidates(50).into_iter().enumerate() {
                assert!(exchange.tried(witness, number % 10 == 0));
            }
        }
        exchange.received(honest, &message(202, 50), now);
        assert_eq!(exchange.candidates(50).len(), 50);
    }

    #[test]
    fn it_does_not_help_a_liar_to_leave_early() {
        let mut exchange = Exchange::default();
        let mut dialled = 0;
        for round in 1..200_u8 {
            // A new connection each time, and gone before anybody is dialled.
            let key = PeerKey(round.into());
            exchange.joined(key, ip(1), None);
            exchange.received(key, &message(round, 50), Duration::ZERO);
            exchange.left(key);
            for (_, witness) in exchange.candidates(20) {
                dialled += 1;
                exchange.tried(witness, false);
            }
        }
        assert!((50..=70).contains(&dialled), "{dialled}");
        assert!(exchange.inbox.is_empty());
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
