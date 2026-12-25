//! The routing table: the nodes this node knows, more of them the closer
//! they are to it.
//!
//! There is one bucket of eight for each number of bits an id can share with
//! the own id. That is what the splitting buckets of BEP 5 become once
//! every bucket around the own id has been split, without the splitting.
//!
//! Only a node that has answered gets in, so a packet with a made-up sender
//! changes nothing here. The table sends nothing itself: where a node has to
//! be asked whether it is still there, the caller is told so.

use std::net::SocketAddrV4;
use std::time::Duration;

use super::id::{Contact, NodeId};
use super::rules::{AddressRules, same_24};

/// The nodes in a bucket, and in the answer to `find_node`: the K of BEP 5.
pub(super) const K: usize = 8;

/// How long a node is good after it was heard from, and how long a bucket
/// may be left alone.
pub(super) const FRESH: Duration = Duration::from_secs(15 * 60);

/// This many queries in a row without an answer make a node bad.
const MAX_FAILURES: u8 = 2;

/// What is known about whether a node is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    /// Heard from in the last 15 minutes.
    Good,
    /// Not heard from for longer.
    Questionable,
    /// Has not answered several times in a row.
    Bad,
}

#[derive(Debug, Clone)]
struct Entry {
    contact: Contact,
    /// When it last answered or asked. `None` if it has not answered since
    /// this node was started: it comes from the saved state.
    seen: Option<Duration>,
    /// Queries without an answer since the last answer.
    failures: u8,
}

impl Entry {
    fn status(&self, now: Duration) -> Status {
        if self.failures >= MAX_FAILURES {
            return Status::Bad;
        }
        match self.seen {
            Some(seen) if now.saturating_sub(seen) < FRESH => Status::Good,
            _ => Status::Questionable,
        }
    }
}

#[derive(Debug, Clone)]
struct Bucket {
    /// At most `K`.
    entries: Vec<Entry>,
    /// When a node was last added or answered.
    changed: Duration,
    /// Nodes for it have been looked for at least once.
    searched: bool,
    /// A node that has answered and gets the place of the first one that
    /// turns out to be gone.
    newcomer: Option<Entry>,
}

impl Bucket {
    /// The entry with this status that was not heard from for the longest
    /// time.
    fn oldest(&self, status: Status, now: Duration) -> Option<usize> {
        (0..self.entries.len())
            .filter(|index| self.entries[*index].status(now) == status)
            .min_by_key(|index| self.entries[*index].seen)
    }
}

/// What came of a node's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Outcome {
    /// A node was added to the table.
    pub(super) added: bool,
    /// This node has to be pinged: if it is gone, another takes its place.
    pub(super) ping: Option<Contact>,
}

/// See the [module](self).
#[derive(Debug, Clone)]
pub(super) struct RoutingTable {
    own: NodeId,
    rules: AddressRules,
    /// One for each number of shared bits, from 0 to 159.
    buckets: Vec<Bucket>,
}

impl RoutingTable {
    pub(super) fn new(own: NodeId, rules: AddressRules, now: Duration) -> Self {
        let bucket = Bucket {
            entries: Vec::new(),
            changed: now,
            searched: false,
            newcomer: None,
        };
        Self {
            own,
            rules,
            buckets: vec![bucket; NodeId::BITS],
        }
    }

    /// The bucket of an id. `None` for the own id.
    fn index(&self, id: &NodeId) -> Option<usize> {
        Some(self.own.shared_bits(id)).filter(|bits| *bits < NodeId::BITS)
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.buckets.iter().flat_map(|bucket| &bucket.entries)
    }

    /// The number of nodes in the table, and of those the good ones.
    pub(super) fn count(&self, now: Duration) -> (usize, usize) {
        self.entries().fold((0, 0), |(all, good), entry| {
            let is_good = entry.status(now) == Status::Good;
            (all + 1, good + usize::from(is_good))
        })
    }

    /// True if a node at this address is in the table.
    pub(super) fn contains(&self, address: SocketAddrV4) -> bool {
        self.entries().any(|entry| entry.contact.address == address)
    }

    /// Adds a node from the saved state, if there is room. It is
    /// questionable until it answers.
    pub(super) fn restore(&mut self, contact: Contact) {
        let entry = Entry {
            contact,
            seen: None,
            failures: 0,
        };
        if let Some(index) = self.index(&contact.id)
            && self.buckets[index].entries.len() < K
            && self.rules.allow(contact.address)
            && !self.contains(contact.address)
            && self.entries().all(|entry| entry.contact.id != contact.id)
            && !self.is_crowded(contact.address)
        {
            self.buckets[index].entries.push(entry);
        }
    }

    fn is_crowded(&self, address: SocketAddrV4) -> bool {
        let others = self.entries().map(|entry| entry.contact.address);
        self.rules.crowded(address, others)
    }

    /// True if a node that is not in the table could get in, so that it is
    /// worth finding out whether it answers.
    pub(super) fn wants(&self, contact: &Contact, now: Duration) -> bool {
        let Some(index) = self.index(&contact.id) else {
            return false;
        };
        let bucket = &self.buckets[index];
        let room = bucket.entries.len() < K
            || bucket
                .entries
                .iter()
                .any(|entry| entry.status(now) != Status::Good);
        room && self.rules.allow(contact.address)
            && !self.contains(contact.address)
            && bucket
                .entries
                .iter()
                .all(|entry| entry.contact.id != contact.id)
            && !self.is_crowded(contact.address)
    }

    /// Takes note that this node has sent a query. That keeps a node good
    /// which has answered before.
    pub(super) fn queried(&mut self, contact: &Contact, now: Duration) {
        if let Some(entry) = self.entry(contact.address)
            && entry.contact == *contact
            && entry.seen.is_some()
        {
            entry.seen = Some(now);
        }
    }

    fn entry(&mut self, address: SocketAddrV4) -> Option<&mut Entry> {
        self.buckets
            .iter_mut()
            .flat_map(|bucket| &mut bucket.entries)
            .find(|entry| entry.contact.address == address)
    }

    /// Takes note that this node has answered, and adds it if there is a
    /// place for it.
    pub(super) fn replied(&mut self, contact: Contact, now: Duration) -> Outcome {
        // The answer came from this address, so whoever was there under
        // another id is gone.
        for bucket in &mut self.buckets {
            bucket.entries.retain(|entry| {
                entry.contact.address != contact.address || entry.contact.id == contact.id
            });
        }
        let Some(index) = self.index(&contact.id) else {
            return Outcome::default();
        };
        let bucket = &mut self.buckets[index];
        let same_id = |entry: &Entry| entry.contact.id == contact.id;
        if let Some(position) = bucket.entries.iter().position(same_id) {
            let entry = &mut bucket.entries[position];
            if entry.contact.address == contact.address {
                entry.seen = Some(now);
                entry.failures = 0;
                bucket.changed = now;
                return self.settle(index, now);
            }
            // Two addresses, one id. The one that was there first keeps it
            // as long as it answers.
            if entry.status(now) != Status::Bad {
                return Outcome::default();
            }
            bucket.entries.remove(position);
        }
        bucket.newcomer = Some(Entry {
            contact,
            seen: Some(now),
            failures: 0,
        });
        self.settle(index, now)
    }

    /// Takes note that the node at this address has not answered a query.
    pub(super) fn failed(&mut self, address: SocketAddrV4, now: Duration) -> Outcome {
        let Some(entry) = self.entry(address) else {
            return Outcome::default();
        };
        entry.failures = entry.failures.saturating_add(1);
        let id = entry.contact.id;
        self.index(&id)
            .map(|index| self.settle(index, now))
            .unwrap_or_default()
    }

    /// Gives the newcomer of a bucket a place, or names the node to ask
    /// before it can have one, or sends it away.
    fn settle(&mut self, index: usize, now: Duration) -> Outcome {
        let Some(newcomer) = self.buckets[index].newcomer.take() else {
            return Outcome::default();
        };
        let address = newcomer.contact.address;
        if self.is_crowded(address) {
            // Nodes that are gone must not keep others of their network out.
            for bucket in &mut self.buckets {
                bucket.entries.retain(|entry| {
                    entry.status(now) != Status::Bad || !same_24(entry.contact.address, address)
                });
            }
            if self.is_crowded(address) {
                return Outcome::default();
            }
        }
        let bucket = &mut self.buckets[index];
        if bucket.entries.len() >= K {
            if let Some(bad) = bucket.oldest(Status::Bad, now) {
                bucket.entries.remove(bad);
            } else if let Some(oldest) = bucket.oldest(Status::Questionable, now) {
                bucket.newcomer = Some(newcomer);
                return Outcome {
                    added: false,
                    ping: Some(bucket.entries[oldest].contact),
                };
            } else {
                return Outcome::default();
            }
        }
        bucket.entries.push(newcomer);
        bucket.changed = now;
        Outcome {
            added: true,
            ping: None,
        }
    }

    /// The good nodes closest to `target`, closest first, to tell others.
    pub(super) fn closest_good(&self, target: &NodeId, now: Duration) -> Vec<Contact> {
        let mut good: Vec<Contact> = self
            .entries()
            .filter(|entry| entry.status(now) == Status::Good)
            .map(|entry| entry.contact)
            .collect();
        good.sort_by_cached_key(|contact| contact.id.distance(target));
        good.truncate(K);
        good
    }

    /// All nodes, in the order in which a lookup should turn to them: those
    /// closest to `target` first, but the bad ones after all others. They
    /// are there because after hours without a network every node looks bad,
    /// and some of them may be back.
    pub(super) fn to_ask(&self, target: &NodeId, now: Duration) -> Vec<Contact> {
        let mut entries: Vec<&Entry> = self.entries().collect();
        entries.sort_by_cached_key(|entry| {
            let is_bad = entry.status(now) == Status::Bad;
            (is_bad, entry.contact.id.distance(target))
        });
        entries.iter().map(|entry| entry.contact).collect()
    }

    /// The nodes worth saving: the good ones. If they would not fill one
    /// bucket, others too, those heard from last first.
    pub(super) fn to_save(&self, now: Duration) -> Vec<Contact> {
        let mut entries: Vec<&Entry> = self.entries().collect();
        entries.sort_by_key(|entry| {
            let is_good = entry.status(now) == Status::Good;
            (!is_good, std::cmp::Reverse(entry.seen))
        });
        let (_, good) = self.count(now);
        entries.truncate(good.max(K));
        entries.iter().map(|entry| entry.contact).collect()
    }

    /// Where the surroundings of the own id begin: from this bucket on there
    /// are fewer than eight nodes in all, so one lookup finds them.
    fn surroundings(&self) -> usize {
        let mut nodes = 0;
        let last = self.buckets.iter().rposition(|bucket| {
            nodes += bucket.entries.len();
            nodes >= K
        });
        last.map_or(0, |index| index + 1)
    }

    /// The first bucket to look for nodes for, if there is any: one that was
    /// left alone for 15 minutes, or one that is less than half full and was
    /// never looked after. Joining a network brings nodes that are close,
    /// and without some that are far the rest of it would be out of reach.
    ///
    /// The surroundings of the own id count as one bucket. If each of them
    /// counted, a single node with an id next to the own one would bring a
    /// lookup for every bucket on the way there.
    ///
    /// Eight such nodes are all there is to the surroundings, and the way
    /// there is outside. So the first bucket that stays empty although nodes
    /// for it have been looked for ends the search for more: each bucket
    /// stands for half as many ids as the one before, and those behind it
    /// have even less to find. Of them, only those with nodes are refreshed.
    pub(super) fn idle(&self, now: Duration) -> Option<usize> {
        let is_old = |bucket: &Bucket| now.saturating_sub(bucket.changed) >= FRESH;
        let has_idle_nodes = |bucket: &Bucket| !bucket.entries.is_empty() && is_old(bucket);
        let (far, near) = self.buckets.split_at(self.surroundings());
        let mut is_beyond = false;
        far.iter()
            .position(|bucket| {
                if is_beyond {
                    return has_idle_nodes(bucket);
                }
                is_beyond = bucket.searched && bucket.entries.is_empty();
                is_old(bucket) || !bucket.searched && bucket.entries.len() < K / 2
            })
            .or_else(|| near.iter().any(has_idle_nodes).then_some(far.len()))
    }

    /// Takes note that a bucket is being refreshed, and gives the id to look
    /// for: one in its range, or the own id for the surroundings of that.
    pub(super) fn refresh(
        &mut self,
        index: usize,
        random: [u8; NodeId::LEN],
        now: Duration,
    ) -> NodeId {
        let is_near = index >= self.surroundings();
        let count = if is_near { NodeId::BITS } else { 1 };
        for bucket in self.buckets.iter_mut().skip(index).take(count) {
            bucket.changed = now;
            bucket.searched = true;
        }
        if is_near {
            self.own
        } else {
            self.own.at_distance(index, random)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: NodeId = NodeId::new([0; 20]);
    const MINUTE: Duration = Duration::from_secs(60);

    fn table() -> RoutingTable {
        RoutingTable::new(OWN, AddressRules::Strict, Duration::ZERO)
    }

    /// Node number `n` of a bucket, each in a network of its own.
    fn node(bucket: u8, n: u8) -> Contact {
        let mut id = [0; 20];
        id[usize::from(bucket / 8)] = 0x80 >> (bucket % 8);
        id[19] |= n;
        Contact {
            id: NodeId::new(id),
            address: format!("1.{bucket}.{n}.1:6881").parse().unwrap(),
        }
    }

    fn at(contact: Contact, address: &str) -> Contact {
        let address = address.parse().unwrap();
        Contact { address, ..contact }
    }

    const ADDED: Outcome = Outcome {
        added: true,
        ping: None,
    };

    /// A table with bucket 0 full, node `n` heard from at minute `n`.
    fn full() -> RoutingTable {
        let mut table = table();
        for n in 0..8 {
            assert_eq!(table.replied(node(0, n), MINUTE * u32::from(n)), ADDED);
        }
        table
    }

    fn holds(table: &RoutingTable, contact: Contact) -> bool {
        table.entries().any(|entry| entry.contact == contact)
    }

    #[test]
    fn a_node_is_good_then_questionable_and_bad_after_two_failures() {
        let mut table = table();
        table.replied(node(0, 0), Duration::ZERO);
        let status = |table: &RoutingTable, now| table.entries().next().unwrap().status(now);
        assert_eq!(status(&table, FRESH - MINUTE), Status::Good);
        assert_eq!(status(&table, FRESH), Status::Questionable);
        // A query from it makes it good again.
        table.queried(&node(0, 0), FRESH);
        assert_eq!(status(&table, FRESH), Status::Good);
        table.failed(node(0, 0).address, FRESH);
        assert_eq!(status(&table, FRESH), Status::Good);
        table.failed(node(0, 0).address, FRESH);
        assert_eq!(status(&table, FRESH), Status::Bad);
        // Asking is not answering: still bad.
        table.queried(&node(0, 0), FRESH);
        assert_eq!(status(&table, FRESH), Status::Bad);
        table.replied(node(0, 0), FRESH);
        assert_eq!(status(&table, FRESH), Status::Good);
    }

    #[test]
    fn good_nodes_are_never_replaced() {
        let mut table = full();
        let outcome = table.replied(node(0, 8), 14 * MINUTE);
        assert_eq!(outcome, Outcome::default());
        assert!(!holds(&table, node(0, 8)));
        assert!(!table.wants(&node(0, 8), 14 * MINUTE));
        // Another bucket has room.
        assert_eq!(table.replied(node(1, 0), 14 * MINUTE), ADDED);
    }

    #[test]
    fn a_node_is_pinged_twice_before_it_is_replaced() {
        let mut table = full();
        let now = 16 * MINUTE;
        // Nodes 0 and 1 are questionable. The one silent for longest is asked.
        let ping = |outcome: Outcome| outcome.ping.unwrap();
        assert!(table.wants(&node(0, 8), now));
        assert_eq!(ping(table.replied(node(0, 8), now)), node(0, 0));
        assert_eq!(ping(table.failed(node(0, 0).address, now)), node(0, 0));
        assert!(holds(&table, node(0, 0)));
        assert_eq!(table.failed(node(0, 0).address, now), ADDED);
        assert!(!holds(&table, node(0, 0)));
        assert!(holds(&table, node(0, 8)));
        assert_eq!(table.count(now), (8, 7));
    }

    #[test]
    fn when_all_questionable_nodes_answer_the_newcomer_is_sent_away() {
        let mut table = full();
        let now = 16 * MINUTE;
        assert_eq!(table.replied(node(0, 8), now).ping, Some(node(0, 0)));
        assert_eq!(table.replied(node(0, 0), now).ping, Some(node(0, 1)));
        assert_eq!(table.replied(node(0, 1), now), Outcome::default());
        assert!(!holds(&table, node(0, 8)));
        assert!(table.buckets[0].newcomer.is_none());
    }

    #[test]
    fn a_bad_node_is_replaced_without_asking() {
        let mut table = full();
        for _ in 0..2 {
            table.failed(node(0, 5).address, 8 * MINUTE);
        }
        assert_eq!(table.replied(node(0, 8), 8 * MINUTE), ADDED);
        assert!(!holds(&table, node(0, 5)));
    }

    #[test]
    fn one_address_gets_two_places_and_one_network_four() {
        let mut table = table();
        let mut added = 0;
        // One host with a hundred nodes, well spread over the buckets.
        for n in 0..100 {
            let contact = at(node(n, 0), &format!("5.5.5.5:{}", 1000 + u16::from(n)));
            added += usize::from(table.replied(contact, Duration::ZERO).added);
        }
        assert_eq!(added, 2);
        // The rest of its network has two places left.
        for n in 100..150 {
            let contact = at(node(n, 0), &format!("5.5.5.{n}:1000"));
            added += usize::from(table.replied(contact, Duration::ZERO).added);
        }
        assert_eq!(added, 4);
        assert_eq!(table.count(Duration::ZERO), (4, 4));
        assert!(!table.wants(&at(node(150, 0), "5.5.5.200:1"), Duration::ZERO));
        assert!(table.wants(&at(node(150, 0), "5.5.6.200:1"), Duration::ZERO));
    }

    #[test]
    fn a_host_waiting_in_many_buckets_still_gets_only_its_places() {
        let mut table = table();
        for bucket in 0..5 {
            for n in 0..8 {
                table.replied(node(bucket, n), Duration::ZERO);
            }
        }
        for bucket in 0..5 {
            let greedy = at(
                node(bucket, 9),
                &format!("5.5.5.5:{}", 1 + u16::from(bucket)),
            );
            assert!(table.replied(greedy, FRESH).ping.is_some());
        }
        for bucket in 0..5 {
            for n in 0..8 {
                table.failed(node(bucket, n).address, FRESH);
                table.failed(node(bucket, n).address, FRESH);
            }
        }
        let greedy = |entry: &&Entry| entry.contact.address.ip().octets() == [5, 5, 5, 5];
        assert_eq!(table.entries().filter(greedy).count(), 2);
    }

    #[test]
    fn bad_nodes_do_not_keep_their_network_out() {
        let mut table = table();
        for n in 0..4 {
            table.replied(at(node(n, 0), &format!("5.5.5.{n}:1")), Duration::ZERO);
        }
        let fifth = at(node(9, 0), "5.5.5.9:1");
        assert!(!table.replied(fifth, Duration::ZERO).added);
        for _ in 0..2 {
            table.failed("5.5.5.2:1".parse().unwrap(), Duration::ZERO);
        }
        assert!(table.replied(fifth, Duration::ZERO).added);
        assert_eq!(table.count(Duration::ZERO), (4, 4));
    }

    #[test]
    fn an_id_stays_with_its_first_address_while_that_answers() {
        let mut table = table();
        table.replied(node(0, 0), Duration::ZERO);
        let thief = at(node(0, 0), "9.9.9.9:9");
        assert_eq!(table.replied(thief, Duration::ZERO), Outcome::default());
        assert!(holds(&table, node(0, 0)));
        for _ in 0..2 {
            table.failed(node(0, 0).address, Duration::ZERO);
        }
        assert_eq!(table.replied(thief, Duration::ZERO), ADDED);
        assert!(!holds(&table, node(0, 0)));
    }

    #[test]
    fn a_node_that_comes_back_with_a_new_id_loses_the_old_one() {
        let mut table = table();
        table.replied(node(0, 0), Duration::ZERO);
        let renamed = Contact {
            id: node(3, 0).id,
            ..node(0, 0)
        };
        assert_eq!(table.replied(renamed, Duration::ZERO), ADDED);
        assert_eq!(table.count(Duration::ZERO), (1, 1));
        // The own id never gets in, and clears the address as well.
        let own = Contact {
            id: OWN,
            ..node(0, 0)
        };
        assert_eq!(table.replied(own, Duration::ZERO), Outcome::default());
        assert_eq!(table.count(Duration::ZERO), (0, 0));
    }

    #[test]
    fn the_table_never_has_more_than_eight_nodes_in_a_bucket() {
        let mut table = table();
        for round in 0..3 {
            for bucket in 0..160 {
                for n in 0..12 {
                    table.replied(node(bucket, n), FRESH * round);
                }
            }
        }
        // The last bits are taken by the number of the node, so not every
        // bucket can be filled this way.
        assert!(table.buckets.iter().all(|bucket| bucket.entries.len() <= K));
        assert!(table.count(FRESH * 2).0 <= 160 * K);
        assert!(table.count(FRESH * 2).0 >= 150 * K);
    }

    #[test]
    fn others_are_told_good_nodes_only_closest_first() {
        let mut table = table();
        for bucket in 0..10 {
            table.replied(node(bucket, 0), Duration::ZERO);
        }
        for _ in 0..2 {
            table.failed(node(9, 0).address, Duration::ZERO);
        }
        let expected: Vec<Contact> = (1..9).rev().map(|bucket| node(bucket, 0)).collect();
        assert_eq!(table.closest_good(&OWN, Duration::ZERO), expected);
        assert!(table.closest_good(&OWN, FRESH).is_empty());
        // For a lookup of our own a questionable node will do, but a bad one
        // only comes last.
        let mut to_ask = expected;
        to_ask.extend([node(0, 0), node(9, 0)]);
        assert_eq!(table.to_ask(&OWN, FRESH), to_ask);
    }

    #[test]
    fn a_bucket_is_refreshed_once_when_nearly_empty_and_when_left_alone() {
        let mut table = table();
        assert_eq!(table.idle(FRESH), None);
        for n in 0..4 {
            table.replied(node(2, n), MINUTE);
            table.replied(node(4, n), MINUTE);
        }
        table.replied(node(5, 0), MINUTE);
        table.replied(node(0, 0), MINUTE);
        // From bucket 3 on there are only five nodes: the surroundings.
        assert_eq!(table.surroundings(), 3);
        // Bucket 2 has enough nodes.
        for index in [0, 1] {
            assert_eq!(table.idle(MINUTE), Some(index));
            let target = table.refresh(index, [0xff; 20], MINUTE);
            assert_eq!(OWN.shared_bits(&target), index);
        }
        assert_eq!(table.idle(FRESH), None);
        // An answer from one of its nodes is enough to put a bucket off.
        table.replied(node(2, 0), 2 * MINUTE);
        for index in [0, 1] {
            assert_eq!(table.idle(FRESH + MINUTE), Some(index));
            table.refresh(index, [0; 20], FRESH + MINUTE);
        }
        assert_eq!(table.idle(FRESH + MINUTE), Some(3));
        assert_eq!(table.refresh(3, [0xff; 20], FRESH + MINUTE), OWN);
        assert_eq!(table.idle(FRESH + MINUTE), None);
        assert_eq!(table.idle(FRESH + 2 * MINUTE), Some(2));
    }

    #[test]
    fn a_node_next_to_the_own_id_does_not_make_every_bucket_worth_a_lookup() {
        let mut table = table();
        for bucket in 0..5 {
            for n in 0..8 {
                table.replied(node(bucket, n), Duration::ZERO);
            }
        }
        table.replied(node(159, 0), Duration::ZERO);
        let mut refreshed = Vec::new();
        while let Some(index) = table.idle(FRESH) {
            refreshed.push(index);
            table.refresh(index, [0; 20], FRESH);
        }
        assert_eq!(refreshed, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn behind_a_bucket_nobody_is_found_for_only_those_with_nodes_are_refreshed() {
        let mut table = table();
        for bucket in 0..3 {
            for n in 0..8 {
                table.replied(node(bucket, n), Duration::ZERO);
            }
        }
        table.replied(node(40, 0), Duration::ZERO);
        for bucket in 150..158 {
            table.replied(node(bucket, 0), Duration::ZERO);
        }
        assert_eq!(table.surroundings(), 151);
        let refreshed = |table: &mut RoutingTable, now| {
            let indices = std::iter::from_fn(|| {
                let index = table.idle(now)?;
                table.refresh(index, [0; 20], now);
                Some(index)
            });
            indices.collect::<Vec<usize>>()
        };
        // Bucket 3 is tried once, and then with all others in their turn.
        assert_eq!(refreshed(&mut table, MINUTE), [3]);
        let later = FRESH + MINUTE;
        assert_eq!(refreshed(&mut table, later), [0, 1, 2, 3, 40, 150, 151]);
        // There is somebody after all, so it goes on with the next one.
        table.replied(node(3, 0), later);
        assert_eq!(refreshed(&mut table, later), [4]);
    }

    #[test]
    fn restored_nodes_are_questionable_and_follow_the_rules() {
        let mut table = table();
        table.restore(node(0, 0));
        table.restore(node(0, 0));
        table.restore(at(node(1, 0), "127.0.0.1:1"));
        for n in 0..5 {
            table.restore(at(node(2, n), &format!("5.5.5.5:{}", 1 + u16::from(n))));
        }
        assert_eq!(table.count(Duration::ZERO), (3, 0));
        // It may ask, but only an answer makes it good.
        table.queried(&node(0, 0), Duration::ZERO);
        assert_eq!(table.count(Duration::ZERO), (3, 0));
        table.replied(node(0, 0), Duration::ZERO);
        assert_eq!(table.count(Duration::ZERO), (3, 1));
    }

    #[test]
    fn a_few_nodes_are_saved_even_if_none_is_good() {
        let mut table = full();
        table.replied(node(1, 0), 40 * MINUTE);
        assert_eq!(table.to_save(MINUTE * 7).len(), 9);
        let saved = table.to_save(41 * MINUTE);
        assert_eq!(saved.len(), K);
        assert_eq!(saved[0], node(1, 0));
        assert_eq!(saved[1], node(0, 7));
        assert!(!saved.contains(&node(0, 0)));
    }
}
