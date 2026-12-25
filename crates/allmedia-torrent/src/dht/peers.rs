//! The peers other nodes have announced to this one.

use std::collections::BTreeMap;
use std::net::SocketAddrV4;
use std::time::Duration;

use super::rules::AddressRules;
use crate::InfoHash;

/// How long an announced peer is kept.
pub const PEER_LIFE: Duration = Duration::from_secs(30 * 60);

/// The most peers kept for one torrent. A newer one takes the place of the
/// oldest.
pub const MAX_PEERS_PER_TORRENT: usize = 100;

/// The most peers kept in all.
pub const MAX_STORED_PEERS: usize = 10_000;

/// The most peers kept for one torrent from one address. There can be
/// several behind one router.
const MAX_PER_OWNER_AND_TORRENT: usize = 4;

/// The most peers kept from one address in all, so that a single one cannot
/// use up the room of everybody.
const MAX_PER_OWNER: usize = 200;

/// The most peers one reply names, so that it fits a packet no network has
/// to split.
const MAX_PEERS_IN_REPLY: usize = 50;

#[derive(Debug, Clone, Copy)]
struct Stored {
    peer: SocketAddrV4,
    announced: Duration,
    /// Whom the limits count it for.
    owner: SocketAddrV4,
}

impl Stored {
    fn is_expired(&self, now: Duration) -> bool {
        now.saturating_sub(self.announced) >= PEER_LIFE
    }
}

/// There is no room for another peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Full;

/// See the [module](self).
#[derive(Debug, Default)]
pub(super) struct PeerStore {
    rules: AddressRules,
    /// Each list is ordered by age, oldest first, and none is empty.
    torrents: BTreeMap<InfoHash, Vec<Stored>>,
    /// How many peers each owner has in all lists.
    owners: BTreeMap<SocketAddrV4, usize>,
    count: usize,
}

impl PeerStore {
    pub(super) fn new(rules: AddressRules) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// The number of peers kept.
    pub(super) fn len(&self) -> usize {
        self.count
    }

    /// Keeps a peer, or keeps it for longer. `from` is who announced it.
    pub(super) fn insert(
        &mut self,
        info_hash: InfoHash,
        peer: SocketAddrV4,
        from: SocketAddrV4,
        now: Duration,
    ) -> Result<(), Full> {
        let owner = self.rules.owner(from);
        let known = self.torrents.get(&info_hash).map_or(&[][..], |list| list);
        let same_owner = |stored: &&Stored| stored.owner == owner;
        // Which one makes room: the same peer, or the oldest one of a list
        // that is full.
        let leaves = if let Some(index) = known.iter().position(|stored| stored.peer == peer) {
            Some(index)
        } else if known.iter().filter(same_owner).count() >= MAX_PER_OWNER_AND_TORRENT {
            known.iter().position(|stored| stored.owner == owner)
        } else if known.len() >= MAX_PEERS_PER_TORRENT {
            Some(0)
        } else {
            None
        };
        let frees_own = leaves
            .and_then(|index| known.get(index))
            .is_some_and(|stored| stored.owner == owner);
        if leaves.is_none() && self.count >= MAX_STORED_PEERS {
            self.expire(now);
            if self.count >= MAX_STORED_PEERS {
                return Err(Full);
            }
        }
        if !frees_own && self.owners.get(&owner).is_some_and(|n| *n >= MAX_PER_OWNER) {
            return Err(Full);
        }

        let list = self.torrents.entry(info_hash).or_default();
        if let Some(index) = leaves.filter(|index| *index < list.len()) {
            let gone = list.remove(index);
            forget(&mut self.owners, gone.owner);
            self.count -= 1;
        }
        list.push(Stored {
            peer,
            announced: now,
            owner,
        });
        *self.owners.entry(owner).or_default() += 1;
        self.count += 1;
        Ok(())
    }

    /// Some peers of a torrent. If there are more than fit, `random` decides
    /// which.
    pub(super) fn get(
        &self,
        info_hash: &InfoHash,
        random: usize,
        now: Duration,
    ) -> Vec<SocketAddrV4> {
        let list = self.torrents.get(info_hash).map_or(&[][..], |list| list);
        let start = random % list.len().max(1);
        let (before, after) = list.split_at(start);
        after
            .iter()
            .chain(before)
            .filter(|stored| !stored.is_expired(now))
            .map(|stored| stored.peer)
            .take(MAX_PEERS_IN_REPLY)
            .collect()
    }

    /// Drops the peers whose time is over.
    pub(super) fn expire(&mut self, now: Duration) {
        let Self {
            torrents,
            owners,
            count,
            ..
        } = self;
        torrents.retain(|_, list| {
            list.retain(|stored| {
                let expired = stored.is_expired(now);
                if expired {
                    forget(owners, stored.owner);
                    *count -= 1;
                }
                !expired
            });
            !list.is_empty()
        });
    }
}

fn forget(owners: &mut BTreeMap<SocketAddrV4, usize>, owner: SocketAddrV4) {
    if let Some(count) = owners.get_mut(&owner) {
        *count -= 1;
        if *count == 0 {
            owners.remove(&owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: InfoHash = InfoHash::new([1; 20]);
    const START: Duration = Duration::ZERO;

    fn hash(n: usize) -> InfoHash {
        InfoHash::of(&n.to_be_bytes())
    }

    /// The peer at address number `n`.
    fn peer(n: usize) -> SocketAddrV4 {
        let [.., b, c, d] = n.to_be_bytes();
        format!("9.{b}.{c}.{d}:6881").parse().unwrap()
    }

    fn store() -> PeerStore {
        PeerStore::new(AddressRules::Strict)
    }

    /// The counts must always be those of the lists.
    fn check(store: &PeerStore) {
        let all: Vec<&Stored> = store.torrents.values().flatten().collect();
        assert_eq!(store.count, all.len());
        assert_eq!(store.owners.values().sum::<usize>(), all.len());
        assert!(store.torrents.values().all(|list| !list.is_empty()));
        assert!(!store.owners.values().any(|count| *count == 0));
    }

    #[test]
    fn a_peer_is_kept_for_half_an_hour_after_its_last_announce() {
        let mut store = store();
        store.insert(HASH, peer(1), peer(1), START).unwrap();
        assert_eq!(store.get(&HASH, 0, PEER_LIFE / 2), [peer(1)]);
        store.insert(HASH, peer(1), peer(1), PEER_LIFE / 2).unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(&HASH, 0, PEER_LIFE), [peer(1)]);
        let end = PEER_LIFE / 2 + PEER_LIFE;
        assert!(store.get(&HASH, 0, end).is_empty());
        store.expire(end);
        assert_eq!(store.len(), 0);
        check(&store);
        assert!(store.torrents.is_empty());
    }

    #[test]
    fn a_torrent_keeps_the_hundred_newest_and_tells_fifty() {
        let mut store = store();
        for n in 0..1000 {
            store.insert(HASH, peer(n), peer(n), START).unwrap();
        }
        assert_eq!(store.len(), MAX_PEERS_PER_TORRENT);
        check(&store);
        for random in [0, 1, 60, 99, usize::MAX] {
            let told = store.get(&HASH, random, START);
            assert_eq!(told.len(), MAX_PEERS_IN_REPLY);
            assert!(told.iter().all(|told| *told >= peer(900)));
        }
        assert_ne!(store.get(&HASH, 0, START), store.get(&HASH, 50, START));
        assert!(store.get(&hash(1), 7, START).is_empty());
    }

    #[test]
    fn there_is_an_end_to_all_peers_together() {
        let mut store = store();
        for n in 0..MAX_STORED_PEERS {
            store.insert(hash(n), peer(n), peer(n), START).unwrap();
        }
        let more = |store: &mut PeerStore, now| store.insert(HASH, peer(0), peer(0), now);
        assert_eq!(more(&mut store, START), Err(Full));
        // One that is there already can still stay for longer.
        store
            .insert(hash(5), peer(5), peer(5), PEER_LIFE / 2)
            .unwrap();
        assert_eq!(store.len(), MAX_STORED_PEERS);
        check(&store);
        // When the others have expired there is room again.
        assert_eq!(more(&mut store, PEER_LIFE), Ok(()));
        assert_eq!(store.len(), 2);
        check(&store);
    }

    #[test]
    fn one_address_cannot_push_the_others_out() {
        let mut store = store();
        for n in 0..50 {
            store.insert(HASH, peer(n), peer(n), START).unwrap();
        }
        let port = |port| SocketAddrV4::new(*peer(777).ip(), port);
        for n in 1..1000 {
            store.insert(HASH, port(n), port(n), START).unwrap();
        }
        assert_eq!(store.len(), 50 + MAX_PER_OWNER_AND_TORRENT);
        let full = (0..1000)
            .filter(|n| store.insert(hash(*n), port(1), port(1), START).is_err())
            .count();
        assert_eq!(full, 1000 - (MAX_PER_OWNER - MAX_PER_OWNER_AND_TORRENT));
        assert_eq!(store.len(), 50 + MAX_PER_OWNER);
        check(&store);
        // Nor can it take the place of others where a list is full.
        for n in 50..200 {
            store.insert(hash(2000), peer(n), peer(n), START).unwrap();
        }
        assert_eq!(store.insert(hash(2000), port(1), port(1), START), Err(Full));
        check(&store);
        // Under the rules for one machine each port is somebody else.
        let mut store = PeerStore::new(AddressRules::Local);
        for n in 1..=50 {
            store.insert(HASH, port(n), port(n), START).unwrap();
        }
        assert_eq!(store.len(), 50);
    }
}
