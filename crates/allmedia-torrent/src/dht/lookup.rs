//! Looking for the nodes closest to an id: ask the closest ones known, hear
//! of closer ones, ask those, until the eight closest have all answered.
//!
//! This only decides whom to ask next. [`Node`](super::Node) sends the
//! queries and reports how each of them ended.

use std::collections::BTreeSet;
use std::net::SocketAddrV4;

use super::id::{Contact, NodeId};
use super::krpc::Reply;
use super::routing::K;
use super::rules::AddressRules;

/// Queries of one lookup that wait for an answer at the same time: the alpha
/// of Kademlia.
pub(super) const MAX_IN_FLIGHT: usize = 3;

/// The most queries one lookup sends. An ordinary one needs a third of
/// that; nodes that keep inventing closer ones run into it.
pub const MAX_QUERIES: usize = 100;

/// The most nodes a lookup keeps in mind. The farthest are dropped.
const MAX_CANDIDATES: usize = 200;

/// The most peers one lookup gives.
pub const MAX_PEERS: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    New,
    Asked,
    Answered { token: Option<Vec<u8>> },
    Failed,
}

#[derive(Debug, Clone)]
struct Candidate {
    contact: Contact,
    state: State,
}

/// What to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// Send the query to this address.
    Ask {
        address: SocketAddrV4,
        /// It is asked only to get to know others.
        seed: bool,
    },
    /// Nothing until a query has ended.
    Wait,
    /// The lookup is over.
    Done,
}

/// See the [module](self).
#[derive(Debug, Clone)]
pub(super) struct Lookup {
    own: NodeId,
    target: NodeId,
    rules: AddressRules,
    /// Closest to the target first.
    candidates: Vec<Candidate>,
    /// Addresses of nodes whose ids are not known, to be asked while there
    /// are not enough candidates.
    seeds: Vec<SocketAddrV4>,
    /// Queries waiting for an answer.
    in_flight: Vec<SocketAddrV4>,
    peers: BTreeSet<SocketAddrV4>,
    queries: usize,
    answers: usize,
}

impl Lookup {
    pub(super) fn new(
        own: NodeId,
        target: NodeId,
        rules: AddressRules,
        known: Vec<Contact>,
        seeds: Vec<SocketAddrV4>,
    ) -> Self {
        let mut lookup = Self {
            own,
            target,
            rules,
            candidates: Vec::new(),
            seeds,
            in_flight: Vec::new(),
            peers: BTreeSet::new(),
            queries: 0,
            answers: 0,
        };
        for contact in known {
            lookup.add(contact);
        }
        lookup
    }

    pub(super) fn queries(&self) -> usize {
        self.queries
    }

    pub(super) fn answers(&self) -> usize {
        self.answers
    }

    pub(super) fn peers(&self) -> usize {
        self.peers.len()
    }

    /// The eight closest nodes that have not failed: the lookup is about
    /// these. By their place in the list.
    fn window(&self) -> impl Iterator<Item = usize> {
        (0..self.candidates.len())
            .filter(|index| self.candidates[*index].state != State::Failed)
            .take(K)
    }

    /// The next thing to do. An address it says to ask counts as asked.
    pub(super) fn step(&mut self) -> Step {
        let known = self.window().count();
        let answered = self
            .window()
            .filter(|index| matches!(self.candidates[*index].state, State::Answered { .. }))
            .count();
        if answered == K {
            return Step::Done;
        }
        if self.queries < MAX_QUERIES {
            if self.in_flight.len() >= MAX_IN_FLIGHT {
                return Step::Wait;
            }
            let new = self
                .window()
                .find(|index| self.candidates[*index].state == State::New);
            if let Some(index) = new {
                let candidate = &mut self.candidates[index];
                candidate.state = State::Asked;
                let address = candidate.contact.address;
                return self.ask(address, false);
            }
            if known < K
                && let Some(address) = self.next_seed()
            {
                return self.ask(address, true);
            }
        }
        if self.in_flight.is_empty() {
            Step::Done
        } else {
            Step::Wait
        }
    }

    /// The next seed that is not among the candidates by now.
    fn next_seed(&mut self) -> Option<SocketAddrV4> {
        while !self.seeds.is_empty() {
            let seed = self.seeds.remove(0);
            let known = |candidate: &Candidate| candidate.contact.address == seed;
            if !self.candidates.iter().any(known) {
                return Some(seed);
            }
        }
        None
    }

    fn ask(&mut self, address: SocketAddrV4, seed: bool) -> Step {
        self.in_flight.push(address);
        self.queries += 1;
        Step::Ask { address, seed }
    }

    /// Takes a query out of those in flight. False if this lookup sent none
    /// to the address.
    fn landed(&mut self, address: SocketAddrV4) -> bool {
        let position = self.in_flight.iter().position(|asked| *asked == address);
        position.map(|index| self.in_flight.remove(index)).is_some()
    }

    fn asked(&self, address: SocketAddrV4) -> Option<usize> {
        self.candidates.iter().position(|candidate| {
            candidate.contact.address == address && candidate.state == State::Asked
        })
    }

    /// The node at this address did not answer, or not usefully.
    pub(super) fn failed(&mut self, address: SocketAddrV4) {
        if self.landed(address)
            && let Some(index) = self.asked(address)
        {
            self.candidates[index].state = State::Failed;
        }
    }

    /// The node at this address answered. Gives the peers not heard of
    /// before.
    pub(super) fn answered(&mut self, address: SocketAddrV4, reply: &Reply) -> Vec<SocketAddrV4> {
        if !self.landed(address) {
            return Vec::new();
        }
        self.answers += 1;
        // Its place is where its own id puts it, whatever others said.
        if let Some(index) = self.asked(address) {
            self.candidates.remove(index);
        }
        let contact = Contact {
            id: reply.id,
            address,
        };
        self.candidates
            .retain(|candidate| candidate.contact != contact);
        let state = State::Answered {
            token: reply.token.clone(),
        };
        self.insert(Candidate { contact, state });

        for node in reply.nodes.iter().flat_map(|nodes| nodes.iter()).take(K) {
            self.add(node);
        }
        self.found(reply.values.iter().flatten().copied())
    }

    /// Takes note of peers, and gives those not heard of before.
    pub(super) fn found(
        &mut self,
        peers: impl IntoIterator<Item = SocketAddrV4>,
    ) -> Vec<SocketAddrV4> {
        let mut new = Vec::new();
        for peer in peers {
            if self.peers.len() >= MAX_PEERS {
                break;
            }
            if self.rules.allow(peer) && self.peers.insert(peer) {
                new.push(peer);
            }
        }
        new
    }

    /// Adds a node someone spoke of. The rules on addresses hold here as in
    /// the routing table, or one host could surround the target with itself.
    fn add(&mut self, contact: Contact) {
        let addresses = || {
            self.candidates
                .iter()
                .map(|candidate| candidate.contact.address)
        };
        // The same address may come with another id. If only the first one
        // counted, a false id could hide a node.
        let known = |candidate: &Candidate| candidate.contact == contact;
        if contact.id != self.own
            && self.rules.allow(contact.address)
            && !self.candidates.iter().any(known)
            && !self.rules.crowded(contact.address, addresses())
        {
            self.insert(Candidate {
                contact,
                state: State::New,
            });
        }
    }

    fn insert(&mut self, candidate: Candidate) {
        let distance = candidate.contact.id.distance(&self.target);
        let index = self
            .candidates
            .partition_point(|other| other.contact.id.distance(&self.target) <= distance);
        self.candidates.insert(index, candidate);
        if self.candidates.len() > MAX_CANDIDATES {
            // One that is being asked stays: its answer is on the way.
            let farthest = self
                .candidates
                .iter()
                .rposition(|candidate| candidate.state != State::Asked);
            if let Some(index) = farthest {
                self.candidates.remove(index);
            }
        }
    }

    /// The eight closest nodes that answered.
    pub(super) fn closest(&self) -> Vec<Contact> {
        self.answered_nodes()
            .map(|(contact, _)| contact)
            .take(K)
            .collect()
    }

    /// The eight closest nodes that gave a token, which are the ones to
    /// announce to.
    pub(super) fn closest_with_token(&self) -> Vec<(Contact, Vec<u8>)> {
        self.answered_nodes()
            .filter_map(|(contact, token)| Some((contact, token.clone()?)))
            .take(K)
            .collect()
    }

    fn answered_nodes(&self) -> impl Iterator<Item = (Contact, &Option<Vec<u8>>)> {
        self.candidates
            .iter()
            .filter_map(|candidate| match &candidate.state {
                State::Answered { token } => Some((candidate.contact, token)),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: NodeId = NodeId::new([0xff; 20]);
    const TARGET: NodeId = NodeId::new([0; 20]);

    /// Node `n`, at distance `n` from the target.
    fn node(n: u8) -> Contact {
        let mut id = [0; 20];
        id[10] = n;
        Contact {
            id: NodeId::new(id),
            address: format!("1.1.{n}.1:6881").parse().unwrap(),
        }
    }

    fn lookup(known: impl IntoIterator<Item = u8>) -> Lookup {
        let known = known.into_iter().map(node).collect();
        Lookup::new(OWN, TARGET, AddressRules::Strict, known, Vec::new())
    }

    /// The reply of node `n`, which knows the others.
    fn reply(n: u8, others: impl IntoIterator<Item = u8>) -> Reply {
        Reply {
            nodes: Some(others.into_iter().map(node).collect()),
            token: Some(vec![n]),
            ..Reply::new(node(n).id)
        }
    }

    fn asks(lookup: &mut Lookup) -> Vec<SocketAddrV4> {
        let mut asked = Vec::new();
        while let Step::Ask { address, .. } = lookup.step() {
            asked.push(address);
        }
        asked
    }

    fn addresses(nodes: impl IntoIterator<Item = u8>) -> Vec<SocketAddrV4> {
        nodes.into_iter().map(|n| node(n).address).collect()
    }

    #[test]
    fn three_are_asked_at_a_time_closest_first() {
        let mut lookup = lookup([40, 10, 30, 20]);
        assert_eq!(asks(&mut lookup), addresses([10, 20, 30]));
        assert_eq!(lookup.step(), Step::Wait);
        // An answer makes room for one more: the closest, which is new.
        lookup.answered(node(20).address, &reply(20, [5, 50]));
        assert_eq!(asks(&mut lookup), addresses([5]));
        lookup.failed(node(10).address);
        assert_eq!(asks(&mut lookup), addresses([40]));
        assert_eq!(lookup.queries(), 5);
        assert_eq!(lookup.answers(), 1);
    }

    #[test]
    fn it_ends_when_the_eight_closest_have_answered() {
        let mut lookup = lookup(1..=20);
        let mut answered = 0;
        while lookup.step() != Step::Done {
            for n in 1..=20 {
                if lookup.asked(node(n).address).is_some() {
                    lookup.answered(node(n).address, &reply(n, []));
                    answered += 1;
                }
            }
        }
        assert_eq!(answered, 8);
        let closest: Vec<Contact> = (1..=8).map(node).collect();
        assert_eq!(lookup.closest(), closest);
        assert_eq!(lookup.closest_with_token()[0], (node(1), vec![1]));
    }

    #[test]
    fn it_ends_when_nobody_is_left_to_ask() {
        assert_eq!(lookup([]).step(), Step::Done);
        let mut lookup = lookup([1, 2]);
        asks(&mut lookup);
        lookup.failed(node(1).address);
        lookup.failed(node(2).address);
        assert_eq!(lookup.step(), Step::Done);
        assert!(lookup.closest().is_empty());
    }

    #[test]
    fn seeds_are_asked_while_too_few_nodes_are_known() {
        let seeds = addresses([100, 101, 102]);
        let rules = AddressRules::Strict;
        let mut lookup = Lookup::new(OWN, TARGET, rules, vec![node(9)], seeds);
        let address = node(9).address;
        assert_eq!(
            lookup.step(),
            Step::Ask {
                address,
                seed: false
            }
        );
        let address = node(100).address;
        assert_eq!(
            lookup.step(),
            Step::Ask {
                address,
                seed: true
            }
        );
        lookup.answered(node(100).address, &reply(100, 1..=8));
        // Now there are enough.
        assert_eq!(asks(&mut lookup), addresses([1, 2]));
    }

    #[test]
    fn answers_nobody_asked_for_change_nothing() {
        let mut lookup = lookup([1]);
        assert!(lookup.answered(node(1).address, &reply(1, [2])).is_empty());
        lookup.failed(node(1).address);
        assert_eq!(lookup.answers(), 0);
        assert_eq!(asks(&mut lookup), addresses([1]));
        lookup.answered(node(1).address, &reply(1, []));
        // A second answer to the same query.
        lookup.answered(node(1).address, &reply(1, [2]));
        assert_eq!(lookup.step(), Step::Done);
    }

    #[test]
    fn a_node_stands_where_its_own_id_puts_it() {
        // Somebody said this node is right at the target.
        let liar = Contact {
            id: TARGET,
            ..node(50)
        };
        let known = vec![liar, node(10)];
        let mut lookup = Lookup::new(OWN, TARGET, AddressRules::Strict, known, Vec::new());
        asks(&mut lookup);
        lookup.answered(node(50).address, &reply(50, []));
        lookup.answered(node(10).address, &reply(10, []));
        assert_eq!(lookup.closest(), [node(10), node(50)]);
    }

    #[test]
    fn one_network_cannot_surround_the_target() {
        let mut lookup = lookup([100]);
        asks(&mut lookup);
        let crowd = (0..8).map(|n| Contact {
            id: node(n).id,
            address: format!("6.6.6.{n}:1").parse().unwrap(),
        });
        let reply = Reply {
            nodes: Some(crowd.collect()),
            ..Reply::new(node(100).id)
        };
        lookup.answered(node(100).address, &reply);
        assert_eq!(lookup.candidates.len(), 1 + 4);
    }

    #[test]
    fn endless_closer_nodes_run_into_the_limit() {
        let mut lookup = lookup([]);
        lookup.add(Contact {
            id: NodeId::new([0xee; 20]),
            address: "2.0.0.1:1".parse().unwrap(),
        });
        let mut n: u32 = 0;
        loop {
            match lookup.step() {
                Step::Ask { address, .. } => {
                    // Each answer names eight nodes closer than all before.
                    let nodes = (0..8).map(|_| {
                        n += 1;
                        let mut id = [0; 20];
                        id[8..12].copy_from_slice(&(u32::MAX - n).to_be_bytes());
                        let [_, b, c, d] = n.to_be_bytes();
                        Contact {
                            id: NodeId::new(id),
                            address: format!("{}.{c}.{d}.1:1", 3 + b).parse().unwrap(),
                        }
                    });
                    let mut id = [0; 20];
                    id[7] = 1;
                    let reply = Reply {
                        nodes: Some(nodes.collect()),
                        ..Reply::new(NodeId::new(id))
                    };
                    lookup.answered(address, &reply);
                }
                Step::Wait => panic!("nothing is in flight"),
                Step::Done => break,
            }
            assert!(lookup.candidates.len() <= MAX_CANDIDATES);
        }
        assert_eq!(lookup.queries(), MAX_QUERIES);
    }

    #[test]
    fn peers_are_given_once_and_not_without_end() {
        let mut lookup = lookup([1, 2]);
        asks(&mut lookup);
        let peer = |n: u16| {
            let [high, low] = n.to_be_bytes();
            format!("7.7.{high}.{low}:7").parse().unwrap()
        };
        let mut values: Vec<SocketAddrV4> = vec![peer(1), peer(1), peer(2)];
        values.push("127.0.0.1:22".parse().unwrap());
        values.push("8.8.8.8:0".parse().unwrap());
        let with = |n, values| Reply {
            values: Some(values),
            ..Reply::new(node(n).id)
        };
        let new = lookup.answered(node(1).address, &with(1, values));
        assert_eq!(new, [peer(1), peer(2)]);
        let new = lookup.answered(node(2).address, &with(2, (0..5000).map(peer).collect()));
        assert_eq!(new.len(), MAX_PEERS - 2);
        assert_eq!(lookup.peers(), MAX_PEERS);
    }
}
