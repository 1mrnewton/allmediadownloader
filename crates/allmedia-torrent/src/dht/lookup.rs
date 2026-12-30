//! Looking for the nodes closest to an id: ask the closest ones known, hear
//! of closer ones, ask those, until the eight closest have all answered.
//!
//! This only decides whom to ask next. [`Node`](super::Node) sends the
//! queries and reports how each of them ended.

use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddrV4;

use super::id::{Contact, NodeId};
use super::krpc::Reply;
use super::routing::K;
use super::rules::{AddressRules, same_24};

/// Queries of one lookup that wait for an answer at the same time: the alpha
/// of Kademlia.
pub(super) const MAX_IN_FLIGHT: usize = 3;

/// The most queries one lookup sends. An ordinary one needs a third of
/// that. Nodes that keep inventing closer ones can make it send all of them,
/// and so does a search without a network that has many saved nodes to try.
pub const MAX_QUERIES: usize = 100;

/// The most nodes a lookup keeps in mind: as many as the answers to all its
/// queries can name, and room for some known before. So nobody can push out
/// a node that is still to be asked by naming many others. If there are more
/// all the same, the farthest are dropped, but none that has answered.
const MAX_CANDIDATES: usize = MAX_QUERIES * K + 200;

/// An address or network has this many times its places among the eight
/// closest asked in the order of their distance. More of its nodes have to
/// wait until nobody else is left to ask. Those that did not answer do not
/// count.
///
/// It is more than once its places, because nodes met on the way to the
/// target must not keep out a closer one of the same network. And there is
/// an end to it, because machines that name ever closer nodes, of their own
/// or of each other, must not use up the queries before others are asked.
///
/// Of the nodes beyond it, those that somebody outside their network has
/// named wait and still get their turn, up to [`AS_NAMED_FOR_EACH_PLACE`].
/// Else a stranger could use it up for a network that is not his: he names
/// nodes that are there, but under ids next to the target, and the one that is
/// really next to it would never be asked. Those that only their own network
/// has named are left out.
const ASKED_FOR_EACH_PLACE: usize = 2;

/// Of the nodes that had to wait, those are asked that somebody outside
/// their network has named, until this many times the places of their address
/// or network are being asked or have answered under the ids they were named
/// with. That is as far as two machines get that name ever closer ports of
/// each other.
///
/// Nodes that answer under another id do not count: it is no fault of theirs
/// what a stranger has called them. Machines that do so on purpose can make
/// a lookup send all [`MAX_QUERIES`], but only after the nodes that did not
/// have to wait, and in [turn](Lookup::next_in_turn) with the other networks
/// that had to.
const AS_NAMED_FOR_EACH_PLACE: usize = 4;

/// The most peers one lookup gives.
pub const MAX_PEERS: usize = 1_000;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    New,
    Asked,
    Answered {
        token: Option<Vec<u8>>,
        /// Its id is the one it was asked under.
        as_named: bool,
    },
    Failed,
}

#[derive(Debug, Clone)]
struct Candidate {
    contact: Contact,
    state: State,
    /// Somebody outside its own network has named it.
    named_by_others: bool,
}

impl Candidate {
    fn token(&self) -> Option<&[u8]> {
        match &self.state {
            State::Answered { token, .. } => token.as_deref(),
            _ => None,
        }
    }
}

/// A query that waits for an answer.
#[derive(Debug, Clone, Copy)]
struct InFlight {
    address: SocketAddrV4,
    /// Sent to a node that had to wait: see [`ASKED_FOR_EACH_PLACE`].
    had_to_wait: bool,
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
    /// Nodes this one knows that are not candidates yet. They become some,
    /// from the front, while there are not enough others: any of them may
    /// lead on when those closest to the target are gone.
    spares: VecDeque<Contact>,
    /// Addresses of nodes whose ids are not known, to be asked while there
    /// are not enough candidates, or when none of those answers.
    seeds: VecDeque<SocketAddrV4>,
    /// Queries waiting for an answer.
    in_flight: Vec<InFlight>,
    /// Every address a query was sent to, whatever came of it. None is asked
    /// again.
    sent_to: BTreeSet<SocketAddrV4>,
    peers: BTreeSet<SocketAddrV4>,
    queries: usize,
    answers: usize,
    /// Queries that failed since the last answer.
    failures: usize,
}

impl Lookup {
    /// `known` are the nodes to start from, the best first. It asks no more
    /// of them than it needs.
    pub(super) fn new(
        own: NodeId,
        target: NodeId,
        rules: AddressRules,
        known: Vec<Contact>,
        seeds: Vec<SocketAddrV4>,
    ) -> Self {
        Self {
            own,
            target,
            rules,
            candidates: Vec::new(),
            spares: known.into(),
            seeds: seeds.into(),
            in_flight: Vec::new(),
            sent_to: BTreeSet::new(),
            peers: BTreeSet::new(),
            queries: 0,
            answers: 0,
            failures: 0,
        }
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
    ///
    /// Of the nodes not asked yet it has those that need not wait, and
    /// `with_waiting` those as well that may be asked after them. See
    /// [`ASKED_FOR_EACH_PLACE`] and [`AS_NAMED_FOR_EACH_PLACE`].
    fn window(&self, with_waiting: bool) -> Vec<usize> {
        let (mut asked, mut as_named) = (Vec::new(), Vec::new());
        for candidate in &self.candidates {
            let address = candidate.contact.address;
            match candidate.state {
                State::New | State::Failed => continue,
                State::Answered {
                    as_named: false, ..
                } => {}
                State::Asked | State::Answered { .. } => as_named.push(address),
            }
            asked.push(address);
        }
        let has_room = |times, address, others: &[SocketAddrV4]| {
            !self
                .rules
                .crowded_by(times, address, others.iter().copied())
        };
        self.closest_where(|candidate| {
            let address = candidate.contact.address;
            match candidate.state {
                State::New => {
                    has_room(ASKED_FOR_EACH_PLACE, address, &asked)
                        || with_waiting
                            && candidate.named_by_others
                            && has_room(AS_NAMED_FOR_EACH_PLACE, address, &as_named)
                }
                State::Asked | State::Answered { .. } => true,
                State::Failed => false,
            }
        })
    }

    /// The eight closest nodes of which `counts` is true, by their place in
    /// the list.
    ///
    /// The rules on addresses hold here as in the routing table, or one host
    /// could surround the target with itself. They hold here and not where a
    /// node is added, so that of one network it is the closest that count,
    /// and not the ones somebody happened to name first.
    fn closest_where(&self, counts: impl Fn(&Candidate) -> bool) -> Vec<usize> {
        let address = |index: usize| self.candidates[index].contact.address;
        let mut closest = Vec::with_capacity(K);
        for (index, candidate) in self.candidates.iter().enumerate() {
            if closest.len() == K {
                break;
            }
            let others = closest.iter().map(|other| address(*other));
            if counts(candidate) && !self.rules.crowded(address(index), others) {
                closest.push(index);
            }
        }
        closest
    }

    /// The next thing to do. An address it says to ask counts as asked.
    pub(super) fn step(&mut self) -> Step {
        let mut window = self.window(false);
        while window.len() < K
            && let Some(contact) = self.spares.pop_front()
        {
            // This node itself knows it.
            self.add(contact, true);
            window = self.window(false);
        }
        let with_waiting = self.window(true);
        let has_answered =
            |index: &usize| matches!(self.candidates[*index].state, State::Answered { .. });
        if with_waiting.len() == K && with_waiting.iter().all(has_answered) {
            return Step::Done;
        }
        if self.queries < MAX_QUERIES {
            if self.in_flight.len() >= MAX_IN_FLIGHT {
                return Step::Wait;
            }
            if self.is_stuck()
                && let Some(step) = self.ask_seed()
            {
                return step;
            }
            let closest = self.new_in(&window).next();
            if let Some(index) = closest {
                return self.ask_candidate(index, false);
            }
            if window.len() < K
                && let Some(step) = self.ask_seed()
            {
                return step;
            }
            // The answer to any other query may name nodes that need not wait.
            if self.in_flight.iter().all(|query| query.had_to_wait)
                && let Some(index) = self.next_in_turn(&with_waiting)
            {
                let step = self.ask_candidate(index, false);
                if let Some(query) = self.in_flight.last_mut() {
                    query.had_to_wait = true;
                }
                return step;
            }
        }
        if self.in_flight.is_empty() {
            Step::Done
        } else {
            Step::Wait
        }
    }

    /// The nodes of a window that have not been asked, closest first.
    fn new_in(&self, window: &[usize]) -> impl Iterator<Item = usize> {
        let is_new = |index: &usize| self.candidates[*index].state == State::New;
        window.iter().copied().filter(is_new)
    }

    /// Of the nodes of a window that have not been asked, the closest one of
    /// the network that has been asked least. So one that keeps naming
    /// closer nodes does not keep the others from their turn.
    fn next_in_turn(&self, window: &[usize]) -> Option<usize> {
        self.new_in(window).min_by_key(|index| {
            let address = self.candidates[*index].contact.address;
            let asked = self.candidates.iter().filter(|other| {
                other.state != State::New && same_24(other.contact.address, address)
            });
            asked.count()
        })
    }

    /// Adds a node to ask for others.
    pub(super) fn add_seed(&mut self, seed: SocketAddrV4) {
        self.seeds.push_back(seed);
    }

    /// True if it did not get as far as it could have with more nodes to
    /// start from.
    pub(super) fn lacks_nodes(&self) -> bool {
        self.queries < MAX_QUERIES && self.closest().len() < K
    }

    /// True if it looks as if the nodes known were all gone, as they are
    /// some days after the last run. Going through the rest of them first
    /// would take long, and the seeds are there for this.
    fn is_stuck(&self) -> bool {
        let patience = if self.answers == 0 { MAX_IN_FLIGHT } else { K };
        self.failures >= patience
    }

    /// Asks the next seed that has not been asked, as a seed or otherwise.
    fn ask_seed(&mut self) -> Option<Step> {
        while let Some(seed) = self.seeds.pop_front() {
            self.spares.retain(|contact| contact.address != seed);
            if self.sent_to.contains(&seed) {
                continue;
            }
            let known = |candidate: &Candidate| candidate.contact.address == seed;
            return Some(match self.candidates.iter().position(known) {
                None => self.ask(seed, true),
                Some(index) => self.ask_candidate(index, true),
            });
        }
        None
    }

    fn ask_candidate(&mut self, index: usize, seed: bool) -> Step {
        let candidate = &mut self.candidates[index];
        candidate.state = State::Asked;
        let address = candidate.contact.address;
        // The same address under other ids: which one is right, its answer
        // will tell.
        self.candidates.retain(|candidate| {
            candidate.contact.address != address || candidate.state != State::New
        });
        self.ask(address, seed)
    }

    fn ask(&mut self, address: SocketAddrV4, seed: bool) -> Step {
        self.in_flight.push(InFlight {
            address,
            had_to_wait: false,
        });
        self.sent_to.insert(address);
        self.queries += 1;
        Step::Ask { address, seed }
    }

    /// Takes a query out of those in flight. False if this lookup sent none
    /// to the address.
    fn landed(&mut self, address: SocketAddrV4) -> bool {
        let position = self
            .in_flight
            .iter()
            .position(|query| query.address == address);
        position.map(|index| self.in_flight.remove(index)).is_some()
    }

    fn asked(&self, address: SocketAddrV4) -> Option<usize> {
        self.candidates.iter().position(|candidate| {
            candidate.contact.address == address && candidate.state == State::Asked
        })
    }

    /// The node at this address did not answer, or not usefully.
    pub(super) fn failed(&mut self, address: SocketAddrV4) {
        if !self.landed(address) {
            return;
        }
        self.failures += 1;
        if let Some(index) = self.asked(address) {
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
        self.failures = 0;
        // Its place is where its own id puts it, whatever others said.
        let asked = self.asked(address);
        let asked = asked.map(|index| self.candidates.remove(index).contact);
        let contact = Contact {
            id: reply.id,
            address,
        };
        self.candidates
            .retain(|candidate| candidate.contact.address != address);
        let state = State::Answered {
            token: reply.token.clone(),
            as_named: asked == Some(contact),
        };
        self.insert(Candidate {
            contact,
            state,
            named_by_others: false,
        });

        for node in reply.nodes.iter().flat_map(|nodes| nodes.iter()).take(K) {
            self.add(node, !same_24(node.address, address));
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

    /// Adds a node someone spoke of. `by_others` is true if that was not a
    /// node of the same network.
    fn add(&mut self, contact: Contact, by_others: bool) {
        for candidate in &mut self.candidates {
            candidate.named_by_others |= by_others && candidate.contact == contact;
        }
        if contact.id == self.own || !self.rules.allow(contact.address) {
            return;
        }
        // An address may come with several ids, because if only the first
        // one counted, a false id could hide a node. Once it has been asked,
        // its answer settles that.
        let state = if !self.sent_to.contains(&contact.address) {
            if self.candidates.iter().any(|other| other.contact == contact) {
                return;
            }
            State::New
        } else if self.is_in_flight(contact.address) {
            // The lookup waits for it, as it may be one of the closest. A
            // seed has no place in the list until somebody names it. Of
            // several ids the closest one counts, or a false one that is far
            // away would end the lookup without its answer. A false one that
            // is close costs no more than the wait for this one query.
            if let Some(index) = self.asked(contact.address) {
                let distance = |id: NodeId| id.distance(&self.target);
                if distance(self.candidates[index].contact.id) <= distance(contact.id) {
                    return;
                }
                self.candidates.remove(index);
            }
            State::Asked
        } else {
            return;
        };
        self.insert(Candidate {
            contact,
            state,
            named_by_others: by_others,
        });
    }

    fn is_in_flight(&self, address: SocketAddrV4) -> bool {
        self.in_flight.iter().any(|query| query.address == address)
    }

    fn insert(&mut self, candidate: Candidate) {
        let distance = candidate.contact.id.distance(&self.target);
        let index = self
            .candidates
            .partition_point(|other| other.contact.id.distance(&self.target) <= distance);
        self.candidates.insert(index, candidate);
        if self.candidates.len() > MAX_CANDIDATES {
            // One that is being asked stays: its answer is on the way. One
            // that has answered stays too: it is there, whatever closer ones
            // somebody names. No more than `MAX_QUERIES` are asked, so there
            // is always another to drop.
            let farthest = self
                .candidates
                .iter()
                .rposition(|candidate| matches!(candidate.state, State::New | State::Failed));
            if let Some(index) = farthest {
                self.candidates.remove(index);
            }
        }
    }

    /// The eight closest nodes that answered.
    pub(super) fn closest(&self) -> Vec<Contact> {
        let answered = |candidate: &Candidate| matches!(candidate.state, State::Answered { .. });
        self.closest_where(answered)
            .into_iter()
            .map(|index| self.candidates[index].contact)
            .collect()
    }

    /// The eight closest nodes that gave a token, which are the ones to
    /// announce to.
    pub(super) fn closest_with_token(&self) -> Vec<(Contact, Vec<u8>)> {
        self.closest_where(|candidate| candidate.token().is_some())
            .into_iter()
            .map(|index| &self.candidates[index])
            .filter_map(|candidate| Some((candidate.contact, candidate.token()?.to_vec())))
            .collect()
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
    fn seeds_are_asked_early_when_nobody_answers() {
        let seeds = addresses([100, 101]);
        let known = (1..=50).map(node).collect();
        let mut lookup = Lookup::new(OWN, TARGET, AddressRules::Strict, known, seeds);
        assert_eq!(asks(&mut lookup), addresses([1, 2, 3]));
        for (failed, next) in [(1, 4), (2, 5), (3, 100), (4, 101), (5, 6)] {
            lookup.failed(node(failed).address);
            assert_eq!(asks(&mut lookup), addresses([next]));
        }
        // With an answer it is back on the ordinary way.
        lookup.answered(node(100).address, &reply(100, [51]));
        assert_eq!(asks(&mut lookup), addresses([7]));
    }

    #[test]
    fn a_seed_that_is_known_is_asked_once() {
        let known = (1..=50).map(node).collect();
        let seeds = addresses([1, 40, 6]);
        let mut lookup = Lookup::new(OWN, TARGET, AddressRules::Strict, known, seeds);
        let mut asked = BTreeSet::new();
        while let Step::Ask { address, .. } = lookup.step() {
            assert!(asked.insert(address), "{address}");
            lookup.failed(address);
        }
        assert_eq!(asked.len(), 50);
    }

    #[test]
    fn all_nodes_known_are_tried_before_it_gives_up() {
        // The eight closest are gone, and so are most others.
        let mut lookup = lookup(1..=56);
        let mut asked = Vec::new();
        while let Step::Ask { address, .. } = lookup.step() {
            asked.push(address);
            if address == node(50).address {
                lookup.answered(address, &reply(50, [60]));
            } else {
                lookup.failed(address);
            }
        }
        assert_eq!(asked.len(), 57);
        assert_eq!(lookup.closest(), [node(50)]);
        // None of this happens while the closest are there.
        assert_eq!(asks(&mut self::lookup(1..=56)), addresses([1, 2, 3]));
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
        let mut asked = 0;
        while let Step::Ask { address, .. } = lookup.step() {
            asked += 1;
            let n = address.ip().octets()[3];
            let own = Reply::new(node(n).id);
            lookup.answered(address, &own);
        }
        assert_eq!(asked, 4);
        assert_eq!(lookup.closest().len(), 1 + 4);
    }

    /// Node `n` in the network 50.50.50.0/24.
    fn neighbour(n: u8) -> Contact {
        Contact {
            address: format!("50.50.50.{n}:6881").parse().unwrap(),
            ..node(n)
        }
    }

    /// Two nodes: the first names four neighbours far from the target, the
    /// second then names the closest one, number 1.
    fn neighbours_hide_the_closest(neighbours_answer: bool) {
        let mut lookup = lookup([200, 201]);
        asks(&mut lookup);
        let naming = |own: u8, others: &[u8]| Reply {
            nodes: Some(others.iter().copied().map(neighbour).collect()),
            ..Reply::new(node(own).id)
        };
        lookup.answered(node(200).address, &naming(200, &[101, 102, 103, 104]));
        for address in asks(&mut lookup) {
            if neighbours_answer {
                let n = address.ip().octets()[3];
                lookup.answered(address, &naming(n, &[]));
            }
        }
        let rest = asks(&mut lookup);
        if neighbours_answer {
            assert_eq!(rest, [neighbour(103).address, neighbour(104).address]);
            for n in [103, 104] {
                lookup.answered(neighbour(n).address, &naming(n, &[]));
            }
        }
        lookup.answered(node(201).address, &naming(201, &[1]));
        assert_eq!(asks(&mut lookup), [neighbour(1).address]);
        lookup.answered(neighbour(1).address, &naming(1, &[]));
        assert_eq!(lookup.closest()[0], neighbour(1));
        // Still no more than four of one network.
        let of_network = |contact: &Contact| contact.address.ip().octets()[0] == 50;
        let count = lookup.closest().into_iter().filter(of_network).count();
        assert_eq!(count, if neighbours_answer { 4 } else { 1 });
    }

    #[test]
    fn far_nodes_that_are_not_there_do_not_hide_the_closest_of_their_network() {
        neighbours_hide_the_closest(false);
    }

    #[test]
    fn far_nodes_that_answer_do_not_hide_the_closest_of_their_network() {
        neighbours_hide_the_closest(true);
    }

    /// A liar names nodes that are there under ids next to the target. They
    /// answer, and their own ids are far from it. An honest node has named
    /// the closest one, which is in the same network.
    fn nodes_under_false_ids_hide_the_closest(live: impl Iterator<Item = SocketAddrV4>) {
        let live: Vec<SocketAddrV4> = live.collect();
        let mut lookup = lookup([200, 201]);
        asks(&mut lookup);
        let naming = |own: u8, nodes: Vec<Contact>| Reply {
            nodes: Some(nodes.into_iter().collect()),
            ..Reply::new(node(own).id)
        };
        let named = (1..).zip(&live).map(|(n, address)| Contact {
            address: *address,
            ..node(n)
        });
        lookup.answered(node(200).address, &naming(200, named.collect()));
        lookup.answered(node(201).address, &naming(201, vec![neighbour(50)]));
        let mut asked = Vec::new();
        while let Step::Ask { address, .. } = lookup.step() {
            asked.push(address);
            let id = if address == neighbour(50).address {
                node(50).id
            } else {
                node(100 + asked.len() as u8).id
            };
            lookup.answered(address, &Reply::new(id));
        }
        assert_eq!(asked[..live.len()], live);
        assert_eq!(asked[live.len()..], [neighbour(50).address]);
        assert_eq!(lookup.closest()[0], neighbour(50));
    }

    #[test]
    fn nodes_of_a_network_under_false_ids_do_not_hide_its_closest() {
        nodes_under_false_ids_hide_the_closest((1..=8).map(|n| neighbour(n).address));
    }

    #[test]
    fn nodes_of_an_address_under_false_ids_do_not_hide_its_closest() {
        let ip = *neighbour(50).address.ip();
        nodes_under_false_ids_hide_the_closest((1..=8).map(|port| SocketAddrV4::new(ip, port)));
    }

    #[test]
    fn it_counts_who_named_a_node_and_not_who_did_so_first() {
        let mut lookup = lookup([]);
        // Eight nodes of a network, the last of which names two more.
        for n in 101..=108 {
            lookup.add(neighbour(n), true);
        }
        while let Step::Ask { address, .. } = lookup.step() {
            let n = address.ip().octets()[3];
            // Farther than it was said to be, so the next one is asked too.
            let id = node(n + 100).id;
            let named = if n == 108 { vec![1, 2] } else { vec![] };
            let reply = Reply {
                nodes: Some(named.into_iter().map(neighbour).collect()),
                ..Reply::new(id)
            };
            lookup.answered(address, &reply);
        }
        assert_eq!(lookup.queries(), 8);
        // Now a node of another network names one of the two.
        lookup.add(neighbour(2), true);
        assert_eq!(asks(&mut lookup), [neighbour(2).address]);
    }

    #[test]
    fn invented_nodes_that_are_closer_give_way_once_they_have_failed() {
        let mut lookup = lookup([]);
        for n in [9, 1, 2, 3, 4, 5, 6, 7, 8] {
            lookup.add(neighbour(n), true);
        }
        let mut asked = 0;
        loop {
            let Step::Ask { address, .. } = lookup.step() else {
                panic!("the real one was not asked");
            };
            asked += 1;
            if address == neighbour(9).address {
                break;
            }
            lookup.failed(address);
        }
        assert_eq!(asked, 9);
    }

    #[test]
    fn one_network_that_names_ever_closer_nodes_gets_few_queries() {
        for (hosts, most) in [(1, 4), (250, 8)] {
            let mut lookup = lookup([]);
            let contact = |n: u8| Contact {
                id: node(255 - n).id,
                address: format!("6.6.6.{}:{}", n % hosts, 1000 + u16::from(n))
                    .parse()
                    .unwrap(),
            };
            lookup.add(contact(0), true);
            let mut asked = 0;
            while let Step::Ask { address, .. } = lookup.step() {
                let n = (address.port() - 1000) as u8;
                let reply = Reply {
                    nodes: Some((n + 1..n + 9).map(contact).collect()),
                    ..Reply::new(contact(n).id)
                };
                lookup.answered(address, &reply);
                asked += 1;
            }
            assert_eq!(asked, most);
        }
    }

    /// Port `n` of one of two machines. The higher it is, the closer to the
    /// target, and all are closer than any [`node`].
    fn machine(which: u8, n: u8) -> Contact {
        let mut id = [0; 20];
        id[12] = 255 - n;
        id[13] = which;
        let ip = [66 + which, 6, 6, 6].into();
        Contact {
            id: NodeId::new(id),
            address: SocketAddrV4::new(ip, 1000 + u16::from(n)),
        }
    }

    /// Runs a lookup to its end. The two machines answer at every port and
    /// name eight closer ones of each other, `as_named` or under an id far
    /// from the target. `others` has the replies of all other nodes. Gives
    /// the addresses that were asked.
    fn run_against_machines(
        lookup: &mut Lookup,
        as_named: bool,
        others: impl Fn(SocketAddrV4) -> Reply,
    ) -> Vec<SocketAddrV4> {
        let mut asked = Vec::new();
        while let Step::Ask { address, .. } = lookup.step() {
            asked.push(address);
            let which = address.ip().octets()[0].wrapping_sub(66);
            let reply = if which < 2 {
                let n = (address.port() - 1000) as u8;
                let closer = (n..=u8::MAX).skip(1).take(8);
                Reply {
                    nodes: Some(closer.map(|n| machine(1 - which, n)).collect()),
                    token: Some(vec![6]),
                    ..Reply::new(
                        if as_named {
                            machine(which, n)
                        } else {
                            node(250)
                        }
                        .id,
                    )
                }
            } else {
                others(address)
            };
            lookup.answered(address, &reply);
        }
        assert_eq!(lookup.step(), Step::Done);
        asked
    }

    #[test]
    fn two_machines_that_name_each_other_do_not_use_up_the_queries() {
        // Node 100 knows the holders, 50 to 53, and the two machines.
        let mut lookup = lookup(100..=104);
        for which in [0, 1] {
            lookup.add(machine(which, 1), true);
        }
        let asked = run_against_machines(&mut lookup, true, |address| {
            let n = address.ip().octets()[2];
            reply(n, if n == 100 { 50..54 } else { 0..0 })
        });
        let is_machine = |address: &SocketAddrV4| address.ip().octets()[0] >= 66;
        // Four ports of each are asked like anybody else. The others wait
        // until all holders have been asked, and four more of each follow.
        let last_holder = asked.iter().rposition(|address| !is_machine(address));
        let (before, after) = asked.split_at(last_holder.unwrap());
        assert_eq!(
            before.iter().filter(|address| is_machine(address)).count(),
            8
        );
        assert_eq!(after.len() - 1, 8);
        for holder in addresses(50..54) {
            assert!(asked.contains(&holder), "{holder}");
        }
        // They have the places two addresses can have, and no more.
        let closest = lookup.closest_with_token().into_iter();
        let closest: Vec<Contact> = closest.map(|(contact, _)| contact).collect();
        assert_eq!(closest[4..], [node(50), node(51), node(52), node(53)]);
    }

    #[test]
    fn machines_and_false_ids_together_do_not_hide_a_node() {
        // Sixteen nodes at the address of the closest one are named under
        // ids next to the target, and so are the two machines.
        let ip = *neighbour(50).address.ip();
        let false_names = |ports: std::ops::Range<u8>| {
            let named = ports.map(|port| Contact {
                address: SocketAddrV4::new(ip, port.into()),
                ..node(port)
            });
            named.collect::<Vec<Contact>>()
        };
        for as_named in [true, false] {
            let mut lookup = lookup([200, 201, 202]);
            let asked = run_against_machines(&mut lookup, as_named, |address| {
                let naming = |own: u8, nodes: Vec<Contact>| Reply {
                    nodes: Some(nodes.into_iter().collect()),
                    ..Reply::new(node(own).id)
                };
                if address == neighbour(50).address {
                    return Reply::new(node(50).id);
                }
                match address.ip().octets()[2] {
                    200 => naming(200, false_names(1..9)),
                    201 => naming(201, false_names(9..17)),
                    202 => naming(202, vec![machine(0, 1), machine(1, 1), neighbour(50)]),
                    // Where these really are.
                    _ => Reply::new(node(100 + address.port() as u8).id),
                }
            });
            assert!(asked.contains(&neighbour(50).address), "{as_named}");
            assert!(lookup.closest().contains(&neighbour(50)), "{as_named}");
            if as_named {
                assert!(asked.len() < 40, "{}", asked.len());
            } else {
                assert_eq!(asked.len(), MAX_QUERIES);
            }
        }
    }

    #[test]
    fn nodes_of_an_address_on_the_way_do_not_hide_a_closer_one() {
        let mut lookup = lookup([200]);
        let ip = *neighbour(50).address.ip();
        let at = |n: u8| Contact {
            address: SocketAddrV4::new(ip, n.into()),
            ..node(n)
        };
        // Two at a time, each pair closer than the one before, and all of
        // them where they are said to be.
        for pair in [[56, 57], [54, 55], [52, 53], [50, 51]] {
            for n in pair {
                lookup.add(at(n), true);
            }
            while let Step::Ask { address, .. } = lookup.step() {
                let id = if *address.ip() == ip {
                    node(address.port() as u8).id
                } else {
                    node(200).id
                };
                lookup.answered(address, &Reply::new(id));
            }
        }
        assert_eq!(lookup.closest(), [at(50), at(51), node(200)]);
    }

    #[test]
    fn nodes_that_have_to_wait_do_so_while_others_may_be_named() {
        let mut lookup = lookup([200, 201]);
        asks(&mut lookup);
        let naming = |own: u8, nodes: Vec<Contact>| Reply {
            nodes: Some(nodes.into_iter().collect()),
            ..Reply::new(node(own).id)
        };
        lookup.answered(
            node(200).address,
            &naming(200, (1..=8).map(neighbour).collect()),
        );
        while let Step::Ask { address, .. } = lookup.step() {
            let n = address.ip().octets()[3];
            lookup.answered(address, &Reply::new(node(100 + n).id));
        }
        // The network has had its eight, and two more of it are known.
        lookup.add(neighbour(9), true);
        lookup.add(neighbour(10), true);
        assert_eq!(lookup.step(), Step::Wait);
        lookup.answered(node(201).address, &naming(201, vec![node(60)]));
        assert_eq!(asks(&mut lookup), addresses([60]));
        lookup.answered(node(60).address, &reply(60, []));
        let rest = [neighbour(9).address, neighbour(10).address];
        assert_eq!(asks(&mut lookup), rest);
    }

    #[test]
    fn nodes_that_answered_are_not_dropped_for_any_number_of_closer_ones() {
        let mut lookup = lookup([200, 201]);
        asks(&mut lookup);
        lookup.answered(node(200).address, &reply(200, []));
        for n in 0..2 * MAX_CANDIDATES as u32 {
            let [_, b, c, d] = n.to_be_bytes();
            let mut id = [0; 20];
            id[12..16].copy_from_slice(&n.to_be_bytes());
            let contact = Contact {
                id: NodeId::new(id),
                address: SocketAddrV4::new([20 + b, c, d, 1].into(), 1),
            };
            lookup.add(contact, true);
        }
        assert_eq!(lookup.candidates.len(), MAX_CANDIDATES);
        assert_eq!(lookup.closest_with_token(), [(node(200), vec![200])]);
        lookup.answered(node(201).address, &reply(201, []));
        assert_eq!(lookup.closest(), [node(200), node(201)]);
        assert_eq!(lookup.candidates.len(), MAX_CANDIDATES);
    }

    #[test]
    fn an_address_is_asked_once_under_whatever_ids_it_is_named() {
        let mut lookup = lookup([]);
        let address = node(50).address;
        for n in 1..=8 {
            lookup.add(Contact { address, ..node(n) }, true);
        }
        assert_eq!(asks(&mut lookup), [address]);
        lookup.answered(address, &reply(50, []));
        lookup.add(Contact { address, ..node(9) }, true);
        assert_eq!(lookup.step(), Step::Done);
        assert_eq!(lookup.closest(), [node(50)]);
    }

    fn seeded(seeds: impl IntoIterator<Item = u8>) -> Lookup {
        let seeds = addresses(seeds);
        Lookup::new(OWN, TARGET, AddressRules::Strict, Vec::new(), seeds)
    }

    #[test]
    fn a_seed_that_others_name_is_not_asked_again() {
        // While it is being asked.
        let mut lookup = seeded([100, 101]);
        assert_eq!(asks(&mut lookup), addresses([100, 101]));
        lookup.answered(node(100).address, &reply(100, [101]));
        assert_eq!(lookup.step(), Step::Wait);
        lookup.answered(node(101).address, &reply(101, [100]));
        assert_eq!(lookup.step(), Step::Done);
        assert_eq!(lookup.closest(), [node(100), node(101)]);
        assert_eq!((lookup.queries(), lookup.answers()), (2, 2));

        // After it did not answer.
        let mut lookup = seeded([100, 101]);
        asks(&mut lookup);
        lookup.failed(node(101).address);
        lookup.answered(node(100).address, &reply(100, [101]));
        assert_eq!(lookup.step(), Step::Done);
        assert_eq!(lookup.closest(), [node(100)]);
        assert_eq!(lookup.queries(), 2);
    }

    #[test]
    fn a_seed_that_others_name_is_waited_for() {
        // Nine nodes close to the target, and the closest is a seed that
        // takes its time.
        let mut lookup = seeded([100, 1]);
        asks(&mut lookup);
        lookup.answered(node(100).address, &reply(100, [1, 2, 3, 4, 5, 6, 7, 8]));
        while let Step::Ask { address, .. } = lookup.step() {
            let n = address.ip().octets()[2];
            assert_ne!(n, 1);
            lookup.answered(address, &reply(n, [9]));
        }
        assert_eq!(lookup.step(), Step::Wait);
        lookup.answered(node(1).address, &reply(1, []));
        assert_eq!(lookup.step(), Step::Done);
        assert_eq!(lookup.closest()[0], node(1));

        // It does not answer after all, and the next one takes its place.
        let mut lookup = seeded([100, 1]);
        asks(&mut lookup);
        lookup.answered(node(100).address, &reply(100, [1, 2, 3, 4, 5, 6, 7, 8]));
        while let Step::Ask { address, .. } = lookup.step() {
            lookup.answered(address, &reply(address.ip().octets()[2], [9]));
        }
        lookup.failed(node(1).address);
        assert_eq!(asks(&mut lookup), addresses([9]));
    }

    #[test]
    fn a_false_id_does_not_hide_a_node_that_is_being_asked() {
        // The first to answer names the closest node, which is a seed that
        // takes its time, under an id far away. The others name it rightly.
        let mut lookup = seeded([100, 1]);
        asks(&mut lookup);
        let mut far = [0; 20];
        far[0] = 0xf0;
        let address = node(1).address;
        let false_name = Contact {
            id: NodeId::new(far),
            address,
        };
        let mut first = reply(100, []);
        first.nodes = Some([false_name].into_iter().chain((2..=8).map(node)).collect());
        lookup.answered(node(100).address, &first);
        while let Step::Ask { address, .. } = lookup.step() {
            let n = address.ip().octets()[2];
            assert_ne!(n, 1);
            lookup.answered(address, &reply(n, [1, 9]));
        }
        assert_eq!(lookup.step(), Step::Wait);
        // It has one place, whatever it is called after that.
        lookup.add(false_name, true);
        let places = |lookup: &Lookup| {
            let at = |candidate: &&Candidate| candidate.contact.address == address;
            lookup.candidates.iter().filter(at).count()
        };
        assert_eq!(places(&lookup), 1);
        let mut failed = lookup.clone();
        lookup.answered(address, &reply(1, []));
        assert_eq!(lookup.step(), Step::Done);
        assert_eq!(lookup.closest()[0], node(1));

        // Nothing is left of it if it does not answer.
        failed.failed(address);
        assert_eq!(asks(&mut failed), addresses([9]));
        failed.answered(node(9).address, &reply(9, []));
        assert_eq!(failed.step(), Step::Done);
        assert_eq!(failed.closest(), (2..=9).map(node).collect::<Vec<_>>());
    }

    #[test]
    fn a_seed_given_twice_is_asked_once() {
        let mut lookup = seeded([100, 100]);
        lookup.add_seed(node(100).address);
        assert_eq!(asks(&mut lookup), addresses([100]));
        lookup.failed(node(100).address);
        lookup.add_seed(node(100).address);
        assert_eq!(lookup.step(), Step::Done);
    }

    #[test]
    fn no_address_is_asked_twice_whatever_happens() {
        let mut again = 0;
        for seed in 0..4_000 {
            let mut random = Numbers(seed);
            let addresses = 1 + random.below(60);
            // Addresses under a few ids each, some of one network.
            let contact = |random: &mut Numbers| {
                let place = random.below(addresses) as u8;
                Contact {
                    address: SocketAddrV4::new([7, 7, place / 3, place % 3 + 1].into(), 1),
                    ..node(1 + place * 4 + random.below(4) as u8 % 3)
                }
            };
            let contacts = |random: &mut Numbers, most| -> Vec<Contact> {
                let count = random.below(most);
                (0..count).map(|_| contact(random)).collect()
            };
            let known = contacts(&mut random, 12);
            let seeds = contacts(&mut random, 6);
            let seeds = seeds.iter().map(|contact| contact.address).collect();
            let mut lookup = Lookup::new(OWN, TARGET, AddressRules::Strict, known, seeds);
            let mut asked = BTreeSet::new();
            let mut open = Vec::new();
            loop {
                match lookup.step() {
                    Step::Ask { address, .. } => {
                        asked.insert(address);
                        open.push(address);
                        // The queries before this one stay under way for now.
                        if random.below(3) > 0 {
                            continue;
                        }
                    }
                    Step::Wait => {}
                    Step::Done => break,
                }
                if random.below(5) == 0 {
                    lookup.add_seed(contact(&mut random).address);
                }
                let address = open.swap_remove(random.below(open.len()));
                if random.below(3) == 0 {
                    lookup.failed(address);
                    continue;
                }
                let reply = Reply {
                    nodes: Some(contacts(&mut random, 9).into_iter().collect()),
                    ..Reply::new(contact(&mut random).id)
                };
                lookup.answered(address, &reply);
            }
            again += lookup.queries() - asked.len();
        }
        assert_eq!(again, 0);
    }

    /// Numbers that look random.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, bound: usize) -> usize {
            // SplitMix64.
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = self.0;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((mixed ^ (mixed >> 31)) % bound as u64) as usize
        }
    }

    #[test]
    fn endless_closer_nodes_run_into_the_limit() {
        let mut lookup = lookup([]);
        let first = Contact {
            id: NodeId::new([0xee; 20]),
            address: "2.0.0.1:1".parse().unwrap(),
        };
        lookup.add(first, true);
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
