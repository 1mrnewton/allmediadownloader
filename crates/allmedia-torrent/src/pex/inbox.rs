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
    /// How many were given out.
    tried: u64,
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
    /// Which one it was of those that were given out. It is kept so that it is
    /// not given out again.
    tried: Option<u64>,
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
            tried: 0,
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
    /// made. What was tried is of the least use, so sources compete only when
    /// there is no more of that.
    fn add(&mut self, peer: K, address: SocketAddr, flags: PexFlags) -> bool {
        let mut all = self.sources.values().flat_map(|source| &source.told);
        if all.any(|told| told.tried.is_some() && told.peer.address == address) {
            return false;
        }
        let Some(source) = self.sources.get(&peer) else {
            return false;
        };
        let public = is_public(address.ip());
        if source.told.iter().any(|told| {
            told.peer.address == address || (public && told.peer.address.ip() == address.ip())
        }) {
            return false;
        }
        let count = source.told.len();
        let has_room = if count >= Self::MAX_PER_SOURCE {
            self.forget_tried(Some(peer))
        } else {
            self.len() < Self::MAX_ADDRESSES || self.forget_tried(None) || self.shrink(count + 1)
        };
        if has_room && let Some(source) = self.sources.get_mut(&peer) {
            source.told.push(Told {
                peer: PexPeer { address, flags },
                tried: None,
            });
        }
        self.tidy();
        has_room
    }

    /// Makes room for one: forgets the address that was tried the longest ago,
    /// of this source or of all. Those of peers that have left go first. False
    /// if none was tried.
    fn forget_tried(&mut self, of: Option<K>) -> bool {
        let sources = self.sources.iter();
        let sources = sources.filter(|(key, _)| of.is_none_or(|of| of == **key));
        let tried = sources.flat_map(|(key, source)| {
            let told = source.told.iter().enumerate();
            told.filter_map(|(at, told)| Some((!source.left, told.tried?, *key, at)))
        });
        let Some((.., key, at)) = tried.min() else {
            return false;
        };
        if let Some(source) = self.sources.get_mut(&key) {
            source.told.remove(at);
        }
        true
    }

    /// Makes room for one when nothing was tried: takes the last address of
    /// the source with the most, if that has more than `count`.
    fn shrink(&mut self, count: usize) -> bool {
        let sources = self.sources.values_mut();
        let largest = sources.max_by_key(|source| source.told.len());
        let largest = largest.filter(|source| source.told.len() > count);
        largest.and_then(|source| source.told.pop()).is_some()
    }

    /// The next address to connect to. Each source has its turn, and an
    /// address does not come again for as long as it is remembered.
    pub fn candidate(&mut self) -> Option<Candidate<K>> {
        let after = self.last.map_or(Bound::Unbounded, Bound::Excluded);
        let after = self.sources.range((after, Bound::Unbounded));
        let mut turns = after.chain(self.sources.iter());
        let (source, peer) = turns.find_map(|(key, source)| {
            let told = source.told.iter().find(|told| told.tried.is_none())?;
            Some((*key, told.peer))
        })?;
        self.last = Some(source);
        self.tried += 1;
        // Others may have told us the same.
        for told in self
            .sources
            .values_mut()
            .flat_map(|source| &mut source.told)
        {
            if told.peer.address == peer.address {
                told.tried = Some(self.tried);
            }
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
