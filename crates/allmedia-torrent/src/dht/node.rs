//! One node of the DHT, without a socket and without a clock.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::net::SocketAddrV4;
use std::num::NonZeroU16;
use std::time::Duration;

use super::id::{Contact, NodeId};
use super::krpc::{Body, Message, Query, Question, Refusal, Reply, Unreadable};
use super::limit::ReplyLimit;
use super::lookup::{Lookup, Step};
use super::peers::PeerStore;
use super::random::{Random, RandomBytes};
use super::routing::{K, Outcome, RoutingTable};
use super::rules::AddressRules;
use super::saved::Saved;
use super::tokens::Tokens;
use crate::{InfoHash, NoRandomBytes};

/// The largest packet that is read. Larger ones are dropped: a message fits
/// a packet no network has to split, which is less than 1500 bytes.
pub const MAX_PACKET: usize = 2_048;

/// How long an answer may take.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Lookups that run at the same time. Others wait for their turn.
pub const MAX_LOOKUPS: usize = 16;

/// How often the node looks after its table and its peers.
const HOUSEKEEPING: Duration = Duration::from_secs(10);

/// The pause between the refresh of one bucket and the next. When a node has
/// just started there are some ten of them to go through.
const REFRESH_PAUSE: Duration = Duration::from_secs(1);

/// The first pause between two tries to join the network. It doubles with
/// every try that does not bring enough nodes.
const FIRST_JOIN_PAUSE: Duration = Duration::from_secs(15);

/// The longest such pause.
const LAST_JOIN_PAUSE: Duration = Duration::from_secs(15 * 60);

/// Pings to nodes that asked something and may be worth knowing, at the
/// same time.
const MAX_PROBES: usize = 32;

/// Packets that wait to be sent. More are dropped, as a network would.
const MAX_OUTBOX: usize = 1_024;

/// This client and the version of its DHT code, as BEP 5 wants it.
const VERSION: &[u8; 4] = b"AM01";

/// Sent back with a reply, so that only who got the query can answer it.
/// Four random bytes, because two could be guessed.
type Transaction = [u8; 4];

/// How a [`Node`] is set up.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct NodeOptions {
    /// Which addresses it deals with.
    pub rules: AddressRules,
    /// Nodes to ask for others while it knows too few. They are not put in
    /// the routing table for it.
    pub bootstrap: Vec<SocketAddrV4>,
    /// The id and the nodes of an earlier run. Without them the node gets a
    /// new, random id.
    pub saved: Option<Saved>,
}

/// Names a lookup of a [`Node`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LookupId(u64);

/// Something came of a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// Peers of the torrent, each of them once in a lookup.
    Peers {
        /// The lookup that found them.
        lookup: LookupId,
        /// Where they accept connections.
        peers: Vec<SocketAddrV4>,
    },
    /// The lookup is over.
    Finished {
        /// Which one.
        lookup: LookupId,
        /// How it went.
        report: Report,
    },
}

/// How a lookup went.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Report {
    /// The queries it sent, without those that announce a peer. At most
    /// [`MAX_QUERIES`](super::MAX_QUERIES).
    pub queries: usize,
    /// The queries that were answered.
    pub answers: usize,
    /// The peers it found.
    pub peers: usize,
    /// The closest nodes that answered, at most eight, closest first.
    pub closest: Vec<Contact>,
    /// The nodes that were asked to keep the announced peer, at most eight.
    pub announced_to: usize,
    /// The nodes among them that said they do.
    pub accepted: usize,
}

/// What a [`Node`] has done and knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Stats {
    /// Nodes in the routing table.
    pub nodes: usize,
    /// Those of them heard from in the last 15 minutes.
    pub good_nodes: usize,
    /// Peers kept for others.
    pub stored_peers: usize,
    /// Lookups that run or wait.
    pub lookups: usize,
    /// Queries sent.
    pub queries_sent: u64,
    /// Queries that were answered.
    pub replies_received: u64,
    /// Queries that were not answered in time.
    pub timeouts: u64,
    /// Queries received.
    pub queries_received: u64,
    /// Answers sent, errors among them.
    pub replies_sent: u64,
    /// Queries not answered because there were too many.
    pub limited: u64,
    /// Packets dropped: no message, an answer nobody asked for, or an
    /// address that is not dealt with.
    pub ignored: u64,
}

/// What a lookup is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goal {
    /// Getting to know the nodes around the own id.
    Join,
    /// Getting to know nodes for a bucket.
    Refresh,
    /// The caller wants the closest nodes.
    Nodes,
    /// The caller wants peers.
    Peers,
    /// The caller wants peers, and to be one.
    Announce { port: NonZeroU16 },
}

impl Goal {
    fn is_for_peers(self) -> bool {
        matches!(self, Self::Peers | Self::Announce { .. })
    }
}

/// A lookup before its first query.
#[derive(Debug, Clone, Copy)]
struct Wanted {
    id: LookupId,
    target: NodeId,
    goal: Goal,
}

#[derive(Debug)]
struct Running {
    target: NodeId,
    goal: Goal,
    lookup: Lookup,
    /// Set once the peer is being announced to the nodes that were found.
    announcing: Option<Announcing>,
}

#[derive(Debug, Default)]
struct Announcing {
    asked: usize,
    pending: usize,
    accepted: usize,
}

/// Why a query was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// To see whether a node of the routing table is still there.
    Check,
    /// To see whether a node that asked something can also answer.
    Probe,
    /// For a lookup. A seed is asked only to get to know others.
    Lookup { id: LookupId, seed: bool },
    /// To announce a peer.
    Announce { id: LookupId },
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    address: SocketAddrV4,
    sent: Duration,
    purpose: Purpose,
}

/// A node of the DHT as plain state: packets and the time in, packets and
/// events out.
///
/// The time is whatever the caller counts, from any start, as long as it
/// does not run backwards. After every call the caller
///
/// 1. sends the packets [`poll_send`](Self::poll_send) gives,
/// 2. takes the events [`poll_event`](Self::poll_event) gives, and
/// 3. calls [`tick`](Self::tick) at the time
///    [`next_tick`](Self::next_tick) names, if nothing happens before.
///
/// ```
/// use std::time::Duration;
///
/// use allmedia_torrent::dht::{Event, Node, NodeOptions, SystemBytes};
/// use allmedia_torrent::InfoHash;
///
/// let now = Duration::ZERO;
/// let mut options = NodeOptions::default();
/// options.bootstrap = vec!["1.2.3.4:6881".parse()?];
/// let mut node = Node::new(options, SystemBytes, now)?;
///
/// let lookup = node.find_peers(InfoHash::of(b"the info dictionary"), now);
/// let (to, packet) = node.poll_send().expect("it asks the only node it knows");
/// assert_eq!(to.to_string(), "1.2.3.4:6881");
/// // `packet` goes to a UDP socket. What comes back from it:
/// node.handle(to, b"no message", now);
///
/// // Nobody answers, so the lookup ends without a result.
/// node.tick(now + Duration::from_secs(60));
/// let Some(Event::Finished { lookup: ended, report }) = node.poll_event() else {
///     panic!("the lookup should be over");
/// };
/// assert_eq!(ended, lookup);
/// assert_eq!((report.queries, report.answers), (1, 0));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Node {
    own: NodeId,
    rules: AddressRules,
    random: Random,
    table: RoutingTable,
    tokens: Tokens,
    store: PeerStore,
    limit: ReplyLimit,
    bootstrap: Vec<SocketAddrV4>,
    /// More of them are being looked up.
    expects_bootstrap: bool,
    /// Queries without an answer so far.
    pending: BTreeMap<Transaction, Pending>,
    running: BTreeMap<LookupId, Running>,
    waiting: VecDeque<Wanted>,
    last_lookup: u64,
    /// When to try next to get to know enough nodes.
    join_at: Duration,
    join_pause: Duration,
    housekeeping_at: Duration,
    outbox: VecDeque<(SocketAddrV4, Vec<u8>)>,
    events: VecDeque<Event>,
    /// The counters; the other fields are filled in when asked for.
    stats: Stats,
}

impl fmt::Debug for Node {
    /// Without the secrets behind the tokens.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.own)
            .field("rules", &self.rules)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// A node that starts at the time `now`. It fails only without random
    /// bytes.
    pub fn new(
        options: NodeOptions,
        random: impl RandomBytes + Send + 'static,
        now: Duration,
    ) -> Result<Self, NoRandomBytes> {
        let mut random = Random::new(random);
        let rules = options.rules;
        let saved = match options.saved {
            Some(saved) => saved,
            None => Saved {
                id: NodeId::new(random.bytes()?),
                nodes: Vec::new(),
            },
        };
        let mut table = RoutingTable::new(saved.id, rules, now);
        for contact in saved.nodes {
            table.restore(contact);
        }
        let mut node = Self {
            own: saved.id,
            rules,
            tokens: Tokens::new(&mut random, now)?,
            random,
            table,
            store: PeerStore::new(rules),
            limit: ReplyLimit::default(),
            bootstrap: Vec::new(),
            expects_bootstrap: false,
            pending: BTreeMap::new(),
            running: BTreeMap::new(),
            waiting: VecDeque::new(),
            last_lookup: 0,
            join_at: now,
            join_pause: FIRST_JOIN_PAUSE,
            housekeeping_at: now,
            outbox: VecDeque::new(),
            events: VecDeque::new(),
            stats: Stats::default(),
        };
        node.add_bootstrap(options.bootstrap, now);
        Ok(node)
    }

    /// The id the node goes by.
    pub fn id(&self) -> NodeId {
        self.own
    }

    /// Adds nodes to ask for others, for example when their names have been
    /// looked up. See [`NodeOptions::bootstrap`]. Lookups that are under way
    /// ask them too if they need them.
    pub fn add_bootstrap(
        &mut self,
        addresses: impl IntoIterator<Item = SocketAddrV4>,
        now: Duration,
    ) {
        let mut is_joining = false;
        for address in addresses {
            if self.rules.allow(address) && !self.bootstrap.contains(&address) {
                self.bootstrap.push(address);
                self.join_pause = FIRST_JOIN_PAUSE;
                for running in self.running.values_mut() {
                    running.lookup.add_seed(address);
                    is_joining |= running.goal == Goal::Join;
                }
                if !is_joining {
                    self.join_soon(now);
                }
            }
        }
        self.advance_all(now);
        self.start_waiting(now);
    }

    /// Says whether more bootstrap nodes will follow, because their names
    /// are still being looked up. Until this is called with `false`, a
    /// lookup that has run out of nodes to ask waits for
    /// [`add_bootstrap`](Self::add_bootstrap) and does not end. A new node
    /// expects none.
    pub fn expect_bootstrap(&mut self, more: bool, now: Duration) {
        self.expects_bootstrap = more;
        self.advance_all(now);
        self.start_waiting(now);
    }

    /// Pings a node somebody named: a peer in its `port` message, or a
    /// torrent file in its `nodes`. If it answers it can get into the
    /// routing table.
    pub fn add_node(&mut self, address: SocketAddrV4, now: Duration) {
        if self.rules.allow(address) && !self.table.contains(address) {
            self.ping(address, Purpose::Probe, now);
        }
    }

    /// Looks for the peers of a torrent. They come as [`Event::Peers`].
    pub fn find_peers(&mut self, info_hash: InfoHash, now: Duration) -> LookupId {
        self.want(info_hash.into(), Goal::Peers, now)
    }

    /// Looks for the peers of a torrent and lets others know that there is
    /// one more: the address this node is seen at, with `port`, on which
    /// connections are accepted.
    ///
    /// Others forget it after half an hour, so it has to be done again
    /// before that.
    pub fn announce(&mut self, info_hash: InfoHash, port: NonZeroU16, now: Duration) -> LookupId {
        self.want(info_hash.into(), Goal::Announce { port }, now)
    }

    /// Looks for the nodes closest to `target`. They are in the report of
    /// [`Event::Finished`].
    pub fn find_nodes(&mut self, target: NodeId, now: Duration) -> LookupId {
        self.want(target, Goal::Nodes, now)
    }

    /// Ends a lookup without another event.
    pub fn cancel(&mut self, lookup: LookupId, now: Duration) {
        self.waiting.retain(|wanted| wanted.id != lookup);
        // Answers still to come are of use to the routing table.
        self.running.remove(&lookup);
        self.events.retain(|event| match event {
            Event::Peers { lookup: id, .. } | Event::Finished { lookup: id, .. } => *id != lookup,
        });
        self.start_waiting(now);
    }

    /// The next packet to send.
    pub fn poll_send(&mut self) -> Option<(SocketAddrV4, Vec<u8>)> {
        self.outbox.pop_front()
    }

    /// The next event.
    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// When [`tick`](Self::tick) has something to do.
    pub fn next_tick(&self) -> Duration {
        self.pending
            .values()
            .map(|pending| pending.sent + QUERY_TIMEOUT)
            .min()
            .map_or(self.housekeeping_at, |due| due.min(self.housekeeping_at))
    }

    /// What to save, for [`NodeOptions::saved`] of the next run.
    pub fn saved(&self, now: Duration) -> Saved {
        Saved {
            id: self.own,
            nodes: self.table.to_save(now),
        }
    }

    /// Counts and sizes.
    pub fn stats(&self, now: Duration) -> Stats {
        let (nodes, good_nodes) = self.table.count(now);
        Stats {
            nodes,
            good_nodes,
            stored_peers: self.store.len(),
            lookups: self.running.len() + self.waiting.len(),
            ..self.stats
        }
    }

    /// Does what is due: gives up on queries, refreshes the routing table,
    /// forgets old peers.
    pub fn tick(&mut self, now: Duration) {
        let late: Vec<Transaction> = self
            .pending
            .iter()
            .filter(|(_, pending)| now >= pending.sent + QUERY_TIMEOUT)
            .map(|(transaction, _)| *transaction)
            .collect();
        for transaction in late {
            if let Some(pending) = self.pending.remove(&transaction) {
                self.stats.timeouts += 1;
                self.unanswered(pending, now);
            }
        }
        self.start_waiting(now);
        if now >= self.housekeeping_at {
            self.keep_house(now);
        }
    }

    fn keep_house(&mut self, now: Duration) {
        self.housekeeping_at = now + HOUSEKEEPING;
        self.store.expire(now);
        let runs = |goal| {
            self.running.values().any(|running| running.goal == goal)
                || self.waiting.iter().any(|wanted| wanted.goal == goal)
        };
        let (joining, refreshing) = (runs(Goal::Join), runs(Goal::Refresh));
        let (_, good) = self.table.count(now);
        if !joining && good < K && now >= self.join_at {
            self.join_at = now + self.join_pause;
            self.join_pause = (self.join_pause * 2).min(LAST_JOIN_PAUSE);
            self.want(self.own, Goal::Join, now);
        } else if !refreshing
            && let Some(index) = self.table.idle(now)
            && let Ok(random) = self.random.bytes()
        {
            // One bucket at a time, so that they do not all come at once.
            let target = self.table.refresh(index, random, now);
            self.want(target, Goal::Refresh, now);
        }
        if good >= K {
            self.join_pause = FIRST_JOIN_PAUSE;
        } else if self.join_at > now {
            self.housekeeping_at = self.housekeeping_at.min(self.join_at);
        }
    }

    /// Lets the next try to join come at once.
    fn join_soon(&mut self, now: Duration) {
        self.join_at = now;
        self.housekeeping_at = now;
    }
}

/// Queries and lookups of this node.
impl Node {
    fn want(&mut self, target: NodeId, goal: Goal, now: Duration) -> LookupId {
        self.last_lookup += 1;
        let id = LookupId(self.last_lookup);
        self.waiting.push_back(Wanted { id, target, goal });
        self.start_waiting(now);
        id
    }

    /// Starts lookups that wait while there is room for them. Whatever may
    /// have ended a lookup calls this when it is done. [`finish`](Self::finish)
    /// does not: a lookup can end as soon as it starts, and thousands of
    /// them, each started by the end of the one before, would use up the
    /// stack.
    fn start_waiting(&mut self, now: Duration) {
        while self.running.len() < MAX_LOOKUPS
            && let Some(wanted) = self.waiting.pop_front()
        {
            let Wanted { id, target, goal } = wanted;
            let mut known = self.table.to_ask(&target, now);
            if goal == Goal::Refresh {
                // Others have their turn with their own buckets. Without a
                // network it would go through all of them for each bucket.
                known.truncate(K);
            }
            let seeds = self.bootstrap.clone();
            let mut lookup = Lookup::new(self.own, target, self.rules, known, seeds);
            if goal.is_for_peers() {
                // This node can be one of those that keep them.
                let random = self.random.bytes().map_or(0, usize::from_be_bytes);
                let info_hash = InfoHash::new(*target.as_bytes());
                let peers = lookup.found(self.store.get(&info_hash, random, now));
                if !peers.is_empty() {
                    self.events.push_back(Event::Peers { lookup: id, peers });
                }
            }
            let running = Running {
                target,
                goal,
                lookup,
                announcing: None,
            };
            self.running.insert(id, running);
            self.advance(id, now);
        }
    }

    /// Lets all lookups go on, after something has changed for them.
    fn advance_all(&mut self, now: Duration) {
        let running: Vec<LookupId> = self.running.keys().copied().collect();
        for id in running {
            self.advance(id, now);
        }
    }

    /// Sends the queries a lookup wants sent, or ends it.
    fn advance(&mut self, id: LookupId, now: Duration) {
        while let Some(running) = self.running.get_mut(&id)
            && running.announcing.is_none()
        {
            let question = if running.goal.is_for_peers() {
                Question::GetPeers {
                    info_hash: InfoHash::new(*running.target.as_bytes()),
                }
            } else {
                Question::FindNode {
                    target: running.target,
                }
            };
            match running.lookup.step() {
                Step::Ask { address, seed } => {
                    let purpose = Purpose::Lookup { id, seed };
                    if !self.ask(address, question, purpose, now)
                        && let Some(running) = self.running.get_mut(&id)
                    {
                        running.lookup.failed(address);
                    }
                }
                Step::Wait => return,
                Step::Done if self.expects_bootstrap && running.lookup.lacks_nodes() => return,
                Step::Done => self.found(id, now),
            }
        }
    }

    /// A lookup has found the closest nodes. What is left is to announce the
    /// peer, if there is one.
    fn found(&mut self, id: LookupId, now: Duration) {
        let Some(running) = self.running.get(&id) else {
            return;
        };
        let mut announcing = Announcing::default();
        if let Goal::Announce { port } = running.goal {
            let info_hash = InfoHash::new(*running.target.as_bytes());
            for (contact, token) in running.lookup.closest_with_token() {
                let question = Question::AnnouncePeer {
                    info_hash,
                    port: port.get(),
                    implied_port: false,
                    token,
                };
                let purpose = Purpose::Announce { id };
                let sent = self.ask(contact.address, question, purpose, now);
                announcing.asked += usize::from(sent);
            }
        }
        announcing.pending = announcing.asked;
        let is_over = announcing.pending == 0;
        if let Some(running) = self.running.get_mut(&id) {
            running.announcing = Some(announcing);
        }
        if is_over {
            self.finish(id, now);
        }
    }

    /// Removes a lookup that is over and says how it went. Its place is free
    /// for [`start_waiting`](Self::start_waiting).
    fn finish(&mut self, id: LookupId, now: Duration) {
        let Some(running) = self.running.remove(&id) else {
            return;
        };
        if matches!(running.goal, Goal::Join | Goal::Refresh) {
            self.housekeeping_at = self.housekeeping_at.min(now + REFRESH_PAUSE);
        } else {
            let announcing = running.announcing.unwrap_or_default();
            self.events.push_back(Event::Finished {
                lookup: id,
                report: Report {
                    queries: running.lookup.queries(),
                    answers: running.lookup.answers(),
                    peers: running.lookup.peers(),
                    closest: running.lookup.closest(),
                    announced_to: announcing.asked,
                    accepted: announcing.accepted,
                },
            });
        }
    }

    /// Sends a query. False if there were no random bytes for it.
    fn ask(
        &mut self,
        address: SocketAddrV4,
        question: Question,
        purpose: Purpose,
        now: Duration,
    ) -> bool {
        // A number that is in use is as good as none: it comes up once in
        // millions of queries.
        let Some(transaction) = self
            .random
            .bytes()
            .ok()
            .filter(|transaction| !self.pending.contains_key(transaction))
        else {
            return false;
        };
        let pending = Pending {
            address,
            sent: now,
            purpose,
        };
        self.pending.insert(transaction, pending);
        self.stats.queries_sent += 1;
        let query = Query {
            id: self.own,
            question,
        };
        self.send(address, transaction.to_vec(), Body::Query(query));
        true
    }

    /// Pings an address, unless it is being asked something anyway: any
    /// answer will do.
    fn ping(&mut self, address: SocketAddrV4, purpose: Purpose, now: Duration) {
        let asked = |pending: &Pending| pending.address == address;
        if !self.pending.values().any(asked) {
            self.ask(address, Question::Ping, purpose, now);
        }
    }

    fn send(&mut self, address: SocketAddrV4, transaction: Vec<u8>, body: Body) {
        let message = Message {
            transaction,
            version: Some(VERSION.to_vec()),
            body,
        };
        if self.outbox.len() < MAX_OUTBOX {
            self.outbox.push_back((address, message.to_bytes()));
        }
    }

    /// Does what the routing table asks for.
    fn follow(&mut self, outcome: Outcome, now: Duration) {
        if let Some(contact) = outcome.ping {
            self.ping(contact.address, Purpose::Check, now);
        }
    }

    /// A query got no answer, or none of use.
    fn unanswered(&mut self, pending: Pending, now: Duration) {
        let outcome = self.table.failed(pending.address, now);
        self.follow(outcome, now);
        match pending.purpose {
            Purpose::Check | Purpose::Probe => {}
            Purpose::Lookup { id, .. } => {
                if let Some(running) = self.running.get_mut(&id) {
                    running.lookup.failed(pending.address);
                    self.advance(id, now);
                }
            }
            Purpose::Announce { id } => self.announced(id, false, now),
        }
    }

    fn announced(&mut self, id: LookupId, accepted: bool, now: Duration) {
        if let Some(running) = self.running.get_mut(&id)
            && let Some(announcing) = &mut running.announcing
        {
            announcing.accepted += usize::from(accepted);
            announcing.pending = announcing.pending.saturating_sub(1);
            if announcing.pending == 0 {
                self.finish(id, now);
            }
        }
    }
}

/// What comes in.
impl Node {
    /// Takes a packet that came from `from`.
    pub fn handle(&mut self, from: SocketAddrV4, packet: &[u8], now: Duration) {
        if packet.len() > MAX_PACKET || !self.rules.allow(from) {
            self.stats.ignored += 1;
            return;
        }
        match Message::read(packet) {
            Ok(message) => match message.body {
                Body::Query(query) => self.queried(from, message.transaction, query, now),
                Body::Reply(reply) => {
                    if let Some(pending) = self.take_pending(from, &message.transaction) {
                        self.replied(pending, &reply, now);
                    }
                }
                Body::Error(_) => {
                    match self.take_pending(from, &message.transaction) {
                        // It is there, and may have its reasons.
                        Some(Pending {
                            purpose: Purpose::Announce { id },
                            ..
                        }) => self.announced(id, false, now),
                        // All other queries have an answer. A node without
                        // one is of no use.
                        Some(pending) => self.unanswered(pending, now),
                        None => {}
                    }
                }
            },
            Err(Unreadable::Query {
                transaction,
                refusal,
            }) => {
                self.stats.queries_received += 1;
                if self.may_reply(from, now) {
                    self.reply(from, transaction, Body::Error(refusal));
                }
            }
            Err(Unreadable::Noise) => self.stats.ignored += 1,
        }
        self.start_waiting(now);
    }

    /// The query this is the answer to. It has to have the right number and
    /// come from the right address.
    fn take_pending(&mut self, from: SocketAddrV4, transaction: &[u8]) -> Option<Pending> {
        let transaction = Transaction::try_from(transaction).ok();
        let pending = transaction.and_then(|transaction| {
            let pending = self.pending.get(&transaction)?;
            (pending.address == from).then_some(())?;
            self.pending.remove(&transaction)
        });
        if pending.is_none() {
            self.stats.ignored += 1;
        }
        pending
    }

    fn replied(&mut self, pending: Pending, reply: &Reply, now: Duration) {
        if reply.id == self.own {
            // This node itself, or one that pretends to be.
            return self.unanswered(pending, now);
        }
        self.stats.replies_received += 1;
        let address = pending.address;
        let contact = Contact {
            id: reply.id,
            address,
        };
        // Nodes that serve only to find others should be left alone once
        // they have done so. In a network of two, the other one is all there
        // is.
        let nodes = reply.nodes.as_ref();
        let helped = nodes.is_some_and(|nodes| nodes.iter().any(|node| node.id != self.own));
        let is_seed = matches!(pending.purpose, Purpose::Lookup { seed: true, .. });
        if !(is_seed && helped) || self.table.contains(address) {
            let was_empty = self.table.count(now).0 == 0;
            let outcome = self.table.replied(contact, now);
            self.follow(outcome, now);
            // The first node of all may have come from outside. It knows
            // more. One that only has a new id is not the first.
            if was_empty && outcome.added && self.join_at > now {
                self.join_soon(now);
            }
        }

        match pending.purpose {
            Purpose::Check | Purpose::Probe => {}
            Purpose::Lookup { id, .. } => {
                if let Some(running) = self.running.get_mut(&id) {
                    let peers = running.lookup.answered(address, reply);
                    if !peers.is_empty() && running.goal.is_for_peers() {
                        self.events.push_back(Event::Peers { lookup: id, peers });
                    }
                    self.advance(id, now);
                }
            }
            Purpose::Announce { id } => self.announced(id, true, now),
        }
    }

    fn may_reply(&mut self, to: SocketAddrV4, now: Duration) -> bool {
        let admitted = self.limit.admit(self.rules.owner(to), now);
        self.stats.limited += u64::from(!admitted);
        admitted
    }

    fn reply(&mut self, to: SocketAddrV4, transaction: Vec<u8>, body: Body) {
        self.stats.replies_sent += 1;
        self.send(to, transaction, body);
    }

    fn queried(&mut self, from: SocketAddrV4, transaction: Vec<u8>, query: Query, now: Duration) {
        self.stats.queries_received += 1;
        // Beyond the limit a query is not even looked at, so it costs next
        // to nothing.
        if !self.may_reply(from, now) {
            return;
        }
        let answer = match self.answer(from, &query.question, now) {
            Ok(reply) => Body::Reply(reply),
            Err(refusal) => Body::Error(refusal),
        };
        self.reply(from, transaction, answer);

        let contact = Contact {
            id: query.id,
            address: from,
        };
        self.table.queried(&contact, now);
        let is_probe = |pending: &&Pending| pending.purpose == Purpose::Probe;
        if self.table.wants(&contact, now)
            && self.pending.values().filter(is_probe).count() < MAX_PROBES
        {
            self.ping(from, Purpose::Probe, now);
        }
    }

    fn answer(
        &mut self,
        from: SocketAddrV4,
        question: &Question,
        now: Duration,
    ) -> Result<Reply, Refusal> {
        let mut reply = Reply::new(self.own);
        match question {
            Question::Ping => {}
            Question::FindNode { target } => {
                reply.nodes = Some(self.table.closest_good(target, now).into_iter().collect());
            }
            Question::GetPeers { info_hash } => {
                // The nodes go along with the peers. With peers alone, a
                // lookup would end at the first node that has some.
                let target = NodeId::from(*info_hash);
                reply.nodes = Some(self.table.closest_good(&target, now).into_iter().collect());
                reply.token = Some(self.tokens.give(*from.ip(), &mut self.random, now));
                let random = self.random.bytes().map_or(0, usize::from_be_bytes);
                let peers = self.store.get(info_hash, random, now);
                reply.values = Some(peers).filter(|peers| !peers.is_empty());
            }
            Question::AnnouncePeer {
                info_hash,
                port,
                implied_port,
                token,
            } => {
                let random = &mut self.random;
                if !self.tokens.accept(*from.ip(), token, random, now) {
                    return Err(Refusal::new(Refusal::PROTOCOL, "bad token"));
                }
                let port = if *implied_port { from.port() } else { *port };
                let peer = SocketAddrV4::new(*from.ip(), port);
                self.store
                    .insert(*info_hash, peer, from, now)
                    .map_err(|_| Refusal::new(Refusal::SERVER, "no room for more peers"))?;
            }
        }
        Ok(reply)
    }
}
