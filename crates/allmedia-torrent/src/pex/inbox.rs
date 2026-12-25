//! What to believe.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::ops::Bound;
use std::time::Duration;

use super::INTERVAL;
use super::message::{PexFlags, PexMessage, PexPeer};
use super::network::{canonical, is_public, is_reachable};

/// How much earlier than a minute after the last one a message may come. The
/// one before may have been under way for longer.
const EARLY: Duration = Duration::from_secs(10);

/// What [`Inbox::received`] made of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// It was read, and so many of its addresses are new and worth a try.
    Taken(usize),
    /// It came less than a minute after the last one and was not read. A peer
    /// that does this again and again does not keep to the protocol.
    TooSoon,
    /// We no longer listen to this peer.
    Ignored,
}

/// An address to connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<K> {
    /// The address.
    pub address: SocketAddr,
    /// What its source says about it.
    pub flags: PexFlags,
    /// Who told us. It may have left already.
    pub source: K,
}

/// Collects the addresses that peers tell us, within limits.
///
/// `K` is the caller's name for a connection, not to be used for a second
/// one. See the [module](super) for the rules.
///
/// It does not know to whom we are connected already, nor our own address.
/// The caller compares before it connects.
#[derive(Debug, Clone)]
pub struct Inbox<K> {
    sources: BTreeMap<K, Source>,
    /// Whose address was the last to be tried.
    last: Option<K>,
}

#[derive(Debug, Clone, Default)]
struct Source {
    /// In the order they came.
    told: Vec<Told>,
    /// When the next message is expected.
    next: Duration,
    ignored: bool,
    left: bool,
}

#[derive(Debug, Clone, Copy)]
struct Told {
    peer: PexPeer,
    /// Was given out. It is kept so that it is not given out again.
    tried: bool,
}

impl Source {
    /// Makes room for one: forgets the oldest address that was tried.
    fn forget_tried(&mut self) -> bool {
        let tried = self.told.iter().position(|told| told.tried);
        if let Some(at) = tried {
            self.told.remove(at);
        }
        tried.is_some()
    }
}

impl<K: Copy + Ord> Inbox<K> {
    /// The most addresses that are remembered of one source: four full
    /// messages.
    pub const MAX_PER_SOURCE: usize = 200;

    /// The most addresses that are remembered in all.
    pub const MAX_ADDRESSES: usize = 2000;

    /// Nobody has told us anything yet.
    pub fn new() -> Self {
        Self {
            sources: BTreeMap::new(),
            last: None,
        }
    }

    /// A peer, whose connection comes from `ip`, sent a message.
    pub fn received(
        &mut self,
        peer: K,
        ip: IpAddr,
        message: &PexMessage,
        now: Duration,
    ) -> Received {
        let source = self.sources.entry(peer).or_default();
        if source.ignored {
            return Received::Ignored;
        }
        if now + EARLY < source.next {
            return Received::TooSoon;
        }
        // Counted from when it was expected, or each could be a little early.
        source.next = source.next.max(now) + INTERVAL;
        // `from_bytes` leaves no more, but the caller may have made this one.
        let added = message.added.iter().take(PexMessage::MAX_PEERS);
        let taken = added
            .filter(|told| {
                let address = canonical(told.address);
                // By BEP 11 an address is in one of the lists only.
                !message.dropped.contains(&address)
                    && is_reachable(address, ip)
                    && self.add(peer, address, told.flags)
            })
            .count();
        Received::Taken(taken)
    }

    /// Remembers an address if it is new and there is room, or room can be
    /// made.
    fn add(&mut self, peer: K, address: SocketAddr, flags: PexFlags) -> bool {
        let mut all = self.sources.values().flat_map(|source| &source.told);
        if all.any(|told| told.tried && told.peer.address == address) {
            return false;
        }
        let total: usize = self.sources.values().map(|source| source.told.len()).sum();
        let largest = self
            .sources
            .iter()
            .max_by_key(|(_, source)| source.told.len());
        let largest = largest.map(|(key, source)| (*key, source.told.len()));
        let Some(source) = self.sources.get_mut(&peer) else {
            return false;
        };
        let public = is_public(address.ip());
        if source.told.iter().any(|told| {
            told.peer.address == address || (public && told.peer.address.ip() == address.ip())
        }) {
            return false;
        }
        if source.told.len() >= Self::MAX_PER_SOURCE {
            if !source.forget_tried() {
                return false;
            }
        } else if total >= Self::MAX_ADDRESSES {
            match largest {
                Some((largest, count)) if count > source.told.len() + 1 => self.shrink(largest),
                _ if source.forget_tried() => {}
                _ => return false,
            }
        }
        if let Some(source) = self.sources.get_mut(&peer) {
            source.told.push(Told {
                peer: PexPeer { address, flags },
                tried: false,
            });
        }
        true
    }

    /// Takes one address from a source that has many.
    fn shrink(&mut self, key: K) {
        if let Some(source) = self.sources.get_mut(&key)
            && !source.forget_tried()
        {
            source.told.pop();
        }
        self.tidy();
    }

    /// The next address to connect to. Each source has its turn, and an
    /// address does not come again for as long as it is remembered.
    pub fn candidate(&mut self) -> Option<Candidate<K>> {
        let after = self.last.map_or(Bound::Unbounded, Bound::Excluded);
        let after = self.sources.range((after, Bound::Unbounded));
        let mut turns = after.chain(self.sources.iter());
        let (source, peer) = turns.find_map(|(key, source)| {
            let told = source.told.iter().find(|told| !told.tried)?;
            Some((*key, told.peer))
        })?;
        self.last = Some(source);
        // Others may have told us the same.
        for told in self
            .sources
            .values_mut()
            .flat_map(|source| &mut source.told)
        {
            told.tried |= told.peer.address == peer.address;
        }
        Some(Candidate {
            address: peer.address,
            flags: peer.flags,
            source,
        })
    }

    /// Stops listening to a peer and forgets what only it told us: too many
    /// of its addresses did not answer.
    pub fn ignore(&mut self, peer: K) {
        if let Some(source) = self.sources.get_mut(&peer) {
            source.told = Vec::new();
            source.ignored = true;
            self.tidy();
        }
    }

    /// The connection to a peer has ended. Its addresses stay.
    pub fn left(&mut self, peer: K) {
        if let Some(source) = self.sources.get_mut(&peer) {
            source.left = true;
            self.tidy();
        }
    }

    fn tidy(&mut self) {
        self.sources
            .retain(|_, source| !source.left || !source.told.is_empty());
    }

    /// How many addresses are remembered, those included that were given out.
    /// What two peers told us counts twice.
    pub fn len(&self) -> usize {
        self.sources.values().map(|source| source.told.len()).sum()
    }

    /// True if no address is remembered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<K: Copy + Ord> Default for Inbox<K> {
    fn default() -> Self {
        Self::new()
    }
}
