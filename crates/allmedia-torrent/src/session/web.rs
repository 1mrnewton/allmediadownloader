//! The web seeds of one torrent: when each is asked for what.
//!
//! [`WebSeeds`] belongs to the task that owns the torrent. It has the rules,
//! reads no clock and opens no socket. What is to be loaded it gives out as
//! an [`Order`], and [`load`] carries that out in a task of its own.
//!
//! To the picker a web seed is a [source](crate::picker::Picker::join_source),
//! under a key like those of the peers. In no other place does it count as a
//! peer.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use allmedia_net::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, HeaderMap, HeaderName, HeaderValue, RANGE,
};
use allmedia_net::{Method, Net, NetError, Request, Url, is_local_host, is_private, shown};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::{Instant, timeout};
use tracing::debug;

use super::Throttle;
use super::config::Timing;
use super::swarm::Swarm;
use super::wire::FromPeer;
use crate::picker::PeerKey;
use crate::picker::rate::Rate;
use crate::webseed::{Fault, Part, Reply, Run, WebSeed};

/// So many web seeds of a torrent are used. Anybody can write a torrent.
const MOST_SEEDS: usize = 32;

/// So many of them are asked at the same time, each for one part of a file.
const MOST_LOADING: usize = 4;

/// Whoever sends less than this in the time of [`Timing::request`] makes room
/// for others that have nothing to do.
const LEAST: u64 = 64 * 1024;

/// So often in a row it goes as soon as that is found out. From then on it
/// gets twice as long each further time, unless somebody waits who has not
/// failed as often. So also one that is always so slow gets a piece done,
/// however many others of no use there are.
const SHORT_TURNS: u32 = 3;

/// But not one that sends less than this in that time. What it was asked for
/// would take it hours, and nobody would get that while it is there.
const LEAST_FOR_LONGER: u64 = LEAST / 4;

/// A load that has to wait for longer than this for a connection to its host
/// makes room as well.
const SOON: Duration = Duration::from_millis(250);

/// After that it is the last in the queue again. So among web seeds that all
/// had to do so, each may wait twice as long the next time, up to this.
const LONGEST_QUEUE: Duration = Duration::from_secs(10 * 60);

/// After so many bad pieces a web seed is not asked again.
const MOST_BAD: u32 = 3;

/// How much is asked for in one go, unless a piece is longer: at first, and
/// at most.
const FIRST_RUN: u64 = 1024 * 1024;
const LONGEST_RUN: u64 = 16 * 1024 * 1024;

/// In between, it is what comes in so many seconds.
const RUN_SECONDS: u64 = 8;

/// No rest is longer, whatever the server says.
const LONGEST_REST: Duration = Duration::from_secs(60 * 60);

/// When there was nothing to ask a web seed for, it is looked at again after
/// this.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

/// So often a server may send us elsewhere before it has to give something.
const MOST_REDIRECTS: usize = 5;

/// The most that is handed on at a time, so that a limit is felt evenly.
const STEP: usize = 16 * 1024;

/// The seconds over which speeds are shown.
const SPEED_WINDOW: usize = 5;

/// A web seed of a torrent, as the details of the torrent show it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSeedInfo {
    /// Its address without a login and without a query, which can hold a key.
    pub name: String,
    /// How it is going.
    pub state: WebSeedState,
    /// Bytes from it since the torrent was added.
    pub downloaded: u64,
    /// Bytes per second from it.
    pub down_speed: u64,
}

/// What a web seed is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebSeedState {
    /// It is asked for nothing now: there is nothing for it, enough others
    /// are asked, or the torrent is not downloading.
    Waiting,
    /// It is asked for something.
    Loading,
    /// It is left alone for a while.
    Resting {
        /// Why.
        reason: Fault,
        /// How long until it can be asked again.
        next: Duration,
    },
    /// It is not asked again as long as the torrent is there.
    Dropped {
        /// Why.
        reason: Fault,
    },
}

/// What a torrent brings along for its web seeds.
#[derive(Debug)]
pub(super) struct Setup {
    pub(super) net: Net,
    pub(super) links: Vec<String>,
    pub(super) rule: Rule,
}

/// Where web seeds may be.
#[derive(Debug, Clone)]
pub(super) struct Rule {
    /// Also on this machine and in private networks, wherever that is.
    allow_local: bool,
    /// The hosts there at which the torrent has a tracker. Whoever made the
    /// torrent has named them as well, but they are asked in any case.
    homes: Arc<[String]>,
}

impl Rule {
    /// The rule for a torrent with these trackers.
    pub(super) fn new(
        allow_local: bool,
        trackers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Self {
        let homes = trackers.into_iter().filter_map(|link| {
            let url = Url::parse(link.as_ref()).ok()?;
            host(&url).filter(|host| is_local_host(host))
        });
        Self {
            allow_local,
            homes: homes.collect(),
        }
    }

    /// Whether something may be sent to this link, as far as it says itself
    /// where it leads. That also covers a request through a proxy, which
    /// looks names up itself.
    ///
    /// If so, this gives what decides about every address that a connection
    /// would go to.
    fn addresses(&self, url: &Url) -> Option<fn(IpAddr) -> bool> {
        let host = host(url)?;
        if self.allow_local || self.homes.contains(&host) {
            Some(|_| true)
        } else if is_local_host(&host) {
            None
        } else {
            Some(|address| !is_private(address))
        }
    }
}

/// The host of a link, always written the same way.
fn host(url: &Url) -> Option<String> {
    let host = url.host_str()?.trim_end_matches('.');
    Some(host.to_ascii_lowercase())
}

/// The host and the port of a link. So many connections there may be to each.
fn server(url: &Url) -> Option<String> {
    Some(format!("{}:{}", host(url)?, url.port_or_known_default()?))
}

/// One request to a web seed.
#[derive(Debug)]
pub(super) struct Order {
    /// Which load it is a part of. Its news have the same number.
    pub(super) number: u64,
    pub(super) key: PeerKey,
    pub(super) url: Url,
    pub(super) part: Part,
}

/// Something about a load.
#[derive(Debug)]
pub(super) struct News {
    pub(super) number: u64,
    pub(super) what: What,
}

#[derive(Debug)]
pub(super) enum What {
    /// The next bytes of the part, and how long the server has let us wait
    /// for them. Waiting for anything else does not count: for the speed
    /// limit, for a place among the connections to its host, or for the disk.
    Bytes(Vec<u8>, Duration),
    /// It has to wait: there are as many connections to this host as may be.
    Queued(String),
    /// It has a connection now.
    Connected,
    /// All of the part has come.
    Done,
    /// No more will come of it. If the server has said for how long it wants
    /// to be left alone, that is here too.
    Failed(Fault, Option<Duration>),
}

/// Blocks on their way from a web seed. Dropping this breaks them off.
#[derive(Debug)]
struct Load {
    number: u64,
    run: Run,
    since: Duration,
    bytes: u64,
    /// A request is under way.
    is_asking: bool,
    /// The host to which it waits for a connection, and since when.
    queued: Option<(String, Duration)>,
    task: Option<AbortHandle>,
}

/// Whether a server sends enough to keep what it has. Time is cut into
/// stretches, or one that was fast at first could rest on that.
///
/// They go on from one load to the next. If each load began a new one, those
/// that take a piece from one another would never come to an end of theirs.
#[derive(Debug, Default)]
struct Pace {
    /// What has come in this stretch, and the time it took.
    bytes: u64,
    waited: Duration,
    /// The last one was slow, and it was in this load.
    is_slow: bool,
    /// What came in the last one.
    last: u64,
    /// So many of them it has at most for what it is asked for now.
    most: u32,
    /// So many were slow since it has sent all it was asked for, or was sent
    /// away.
    slow: u32,
    /// So often it was sent away since it has sent all it was asked for.
    sent_away: u32,
    /// So often of these because of a peer. Web seeds that only take a piece
    /// from one another raise the other number for as long as they are alone,
    /// and whoever comes then would have to wait for that.
    for_peers: u32,
}

/// Somebody who has nothing to do.
#[derive(Debug, Clone, Copy)]
enum Waiting {
    /// Nobody knows how often it has failed: it can come back as somebody
    /// else.
    Peer,
    Seed {
        /// So many times in a row it has failed.
        failures: u32,
        /// See [`Seed::gave_way`].
        gave_way: u32,
    },
}

impl Pace {
    fn add(&mut self, bytes: u64, waited: Duration, stretch: Duration) {
        self.bytes += bytes;
        self.waited += waited;
        if self.waited >= stretch {
            self.is_slow = self.bytes < LEAST;
            self.last = self.bytes;
            self.slow = self.slow.saturating_add(u32::from(self.is_slow));
            (self.bytes, self.waited) = (0, Duration::ZERO);
        }
    }

    /// It is asked for so many bytes.
    fn begin(&mut self, bytes: u64) {
        self.is_slow = false;
        let most = bytes.div_ceil(LEAST_FOR_LONGER);
        self.most = u32::try_from(most).unwrap_or(u32::MAX);
    }

    /// True if it has had its time and has made little of it.
    fn is_over(&self, waiting: Waiting) -> bool {
        let times = match waiting {
            Waiting::Peer => self.for_peers,
            Waiting::Seed { failures, .. } => self.sent_away.min(failures),
        };
        let doubled = times.saturating_sub(SHORT_TURNS - 1).min(20);
        let turn = (1 << doubled).min(self.most);
        self.is_slow && (self.last < LEAST_FOR_LONGER || self.slow >= turn)
    }

    fn send_away(&mut self, waiting: Waiting) {
        self.slow = 0;
        self.sent_away = self.sent_away.saturating_add(1);
        if let Waiting::Peer = waiting {
            self.for_peers = self.for_peers.saturating_add(1);
        }
    }

    fn finish(&mut self) {
        (self.slow, self.sent_away, self.for_peers) = (0, 0, 0);
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Debug)]
enum State {
    Ready,
    Loading(Load),
    Resting { until: Duration, why: Fault },
    Dropped(Fault),
}

#[derive(Debug)]
struct Seed {
    address: WebSeed,
    /// The host and the port of that.
    server: String,
    /// Another one, to which it leads, if it had to wait there and gave its
    /// place back.
    busy: Option<String>,
    /// So often it had to do that since it has last completed a piece.
    gave_way: u32,
    name: String,
    state: State,
    /// Its name in the picker, while the torrent is open. After a bad piece it
    /// gets a new one, because the picker asks the old one for nothing more.
    key: Option<PeerKey>,
    /// How often it has failed since it has last sent all it was asked for,
    /// or a good part of it.
    failures: u32,
    /// How many bad pieces it has sent.
    bad: u32,
    /// It has sent a good piece, and no bad one since.
    is_proven: bool,
    /// Pieces from it that are being checked.
    unchecked: BTreeSet<u32>,
    pace: Pace,
    /// Bytes per second in the last load. 0 if there was none.
    speed: u64,
    /// When it was asked last. `None` comes before any time.
    asked: Option<Duration>,
    /// Not to be looked at before.
    look: Duration,
    downloaded: u64,
    down: Rate<SPEED_WINDOW>,
}

impl Seed {
    /// True if it can be asked for something now.
    fn is_waiting(&self, now: Duration) -> bool {
        matches!(self.state, State::Ready)
            && self.look <= now
            // Not more from somebody unknown before it is found out whether
            // that is any good.
            && (self.is_proven || self.unchecked.is_empty())
    }

    /// The host to which it waits for a connection.
    fn queued(&self) -> Option<&str> {
        match &self.state {
            State::Loading(load) => load.queued.as_ref().map(|(host, _)| &**host),
            _ => None,
        }
    }

    /// How long it may wait for a connection while somebody else does.
    fn longest_queue(&self, waiting: Waiting) -> Duration {
        let times = match waiting {
            Waiting::Peer => 0,
            Waiting::Seed { gave_way, .. } => self.gave_way.min(gave_way),
        };
        match times {
            0 => Duration::ZERO,
            times => SOON.saturating_mul(1 << times.min(20)).min(LONGEST_QUEUE),
        }
    }

    /// True if it is asked for something that would come sooner from others who
    /// have nothing to do: it sends next to nothing, or cannot even be reached.
    fn is_in_the_way(&self, waiting: Waiting, now: Duration) -> bool {
        let State::Loading(load) = &self.state else {
            return false;
        };
        match &load.queued {
            Some((_, since)) => now.saturating_sub(*since) >= self.longest_queue(waiting),
            None => self.pace.is_over(waiting),
        }
    }
}

/// See the [module](self).
#[derive(Debug)]
pub(super) struct WebSeeds {
    seeds: Vec<Seed>,
    timing: Timing,
    /// How many loads there were.
    loads: u64,
}

impl WebSeeds {
    /// Those of the links that can be used. Of the others only those are kept
    /// that lead to where they must not.
    pub(super) fn new<'a>(
        links: impl IntoIterator<Item = &'a String>,
        rule: &Rule,
        timing: Timing,
    ) -> Self {
        let mut seeds: Vec<Seed> = Vec::new();
        for link in links {
            let Some(address) = WebSeed::new(link) else {
                continue;
            };
            let url = Url::parse(address.as_str()).ok();
            let Some((url, server)) = url.and_then(|url| server(&url).map(|server| (url, server)))
            else {
                continue;
            };
            if seeds.len() == MOST_SEEDS || seeds.iter().any(|seed| seed.address == address) {
                continue;
            }
            seeds.push(Seed {
                name: shown(&url),
                address,
                server,
                busy: None,
                gave_way: 0,
                state: match rule.addresses(&url) {
                    Some(_) => State::Ready,
                    None => State::Dropped(Fault::NotAllowed),
                },
                key: None,
                failures: 0,
                bad: 0,
                is_proven: false,
                unchecked: BTreeSet::new(),
                pace: Pace::default(),
                speed: 0,
                asked: None,
                look: Duration::ZERO,
                downloaded: 0,
                down: Rate::new(),
            });
        }
        Self {
            seeds,
            timing,
            loads: 0,
        }
    }

    /// All of them, in the order of the torrent.
    pub(super) fn infos(&self, now: Duration) -> Vec<WebSeedInfo> {
        let info = |seed: &Seed| WebSeedInfo {
            name: seed.name.clone(),
            state: match &seed.state {
                State::Ready => WebSeedState::Waiting,
                State::Loading(_) => WebSeedState::Loading,
                State::Resting { until, why } => WebSeedState::Resting {
                    reason: *why,
                    next: until.saturating_sub(now),
                },
                State::Dropped(why) => WebSeedState::Dropped { reason: *why },
            },
            downloaded: seed.downloaded,
            down_speed: seed.down.per_second(now),
        };
        self.seeds.iter().map(info).collect()
    }

    /// Breaks off whatever is under way, and takes them all out of the
    /// picker.
    pub(super) fn close(&mut self, swarm: &mut Swarm) {
        for seed in &mut self.seeds {
            if let State::Loading(_) = seed.state {
                seed.state = State::Ready;
            }
            if let Some(key) = seed.key.take() {
                swarm.web_leave(key);
            }
            seed.unchecked.clear();
            seed.look = Duration::ZERO;
        }
    }

    /// The task of an order is running.
    pub(super) fn started(&mut self, number: u64, task: AbortHandle) {
        match self.load(number) {
            Some((_, load)) => load.task = Some(task),
            None => task.abort(),
        }
    }

    fn load(&mut self, number: u64) -> Option<(usize, &mut Load)> {
        let mut seeds = self.seeds.iter_mut().enumerate();
        seeds.find_map(|(at, seed)| match &mut seed.state {
            State::Loading(load) if load.number == number => Some((at, load)),
            _ => None,
        })
    }

    /// Something has come from a web seed, or will not come.
    pub(super) fn take(&mut self, news: News, swarm: &mut Swarm, now: Duration) {
        let stretch = self.timing.request;
        // It can have been broken off since.
        let Some((at, load)) = self.load(news.number) else {
            return;
        };
        match news.what {
            What::Bytes(bytes, waited) => {
                let length = bytes.len() as u64;
                load.bytes += length;
                load.run.push(&bytes);
                let seed = &mut self.seeds[at];
                seed.pace.add(length, waited, stretch);
                seed.downloaded += length;
                seed.down.add(length, now);
                self.hand_on(at, swarm, now);
            }
            What::Queued(host) => load.queued = Some((host, now)),
            What::Connected => {
                load.queued = None;
                self.seeds[at].busy = None;
            }
            What::Done => load.is_asking = false,
            What::Failed(fault, wait) => self.failed(at, fault, wait, swarm, now),
        }
    }

    /// Gives the swarm the blocks that are complete.
    fn hand_on(&mut self, at: usize, swarm: &mut Swarm, now: Duration) {
        let seed = &mut self.seeds[at];
        let (Some(key), State::Loading(load)) = (seed.key, &mut seed.state) else {
            return;
        };
        while let Some((block, data)) = load.run.take() {
            if swarm.web_block(key, block, &data, now) {
                seed.unchecked.insert(block.index);
                // Not with the first byte: a piece can lie in several files,
                // and for each of them it has to wait anew.
                seed.gave_way = 0;
            }
        }
    }

    fn failed(
        &mut self,
        at: usize,
        why: Fault,
        wait: Option<Duration>,
        swarm: &mut Swarm,
        now: Duration,
    ) {
        let seed = &mut self.seeds[at];
        debug!(web_seed = seed.name, %why, "a web seed has failed");
        if why.is_final() {
            seed.state = State::Dropped(why);
            if let Some(key) = seed.key.take() {
                swarm.web_leave(key);
            }
            return;
        }
        if let Some(key) = seed.key {
            swarm.web_rest(key);
        }
        if matches!(&seed.state, State::Loading(load) if load.bytes >= FIRST_RUN) {
            seed.failures = 0;
        }
        seed.failures = seed.failures.saturating_add(1);
        let rest = rest(self.timing.redial, seed.failures).max(wait.unwrap_or_default());
        let until = now + rest.min(LONGEST_REST);
        seed.state = State::Resting { until, why };
    }

    /// A piece is bad, and all of it was from this web seed.
    fn accused(&mut self, key: PeerKey, swarm: &mut Swarm, now: Duration) {
        // If it has another key by now, the piece was asked for before the
        // one for which it got that.
        let Some(seed) = self.seeds.iter_mut().find(|seed| seed.key == Some(key)) else {
            return;
        };
        seed.bad += 1;
        debug!(
            web_seed = seed.name,
            seed.bad, "a web seed sent a bad piece"
        );
        swarm.web_leave(key);
        seed.key = None;
        seed.is_proven = false;
        seed.unchecked.clear();
        let why = Fault::BadPiece;
        if seed.bad >= MOST_BAD {
            seed.state = State::Dropped(why);
            return;
        }
        // It can be resting already, for as long as it has asked for.
        let until = now + rest(self.timing.redial, seed.bad);
        if !matches!(seed.state, State::Resting { until: later, .. } if later > until) {
            seed.state = State::Resting { until, why };
        }
    }

    /// To be called after each batch of news and a few times a second. Unless
    /// `may_ask`, nothing new is asked for. `new_key` gives keys that nobody
    /// has had.
    ///
    /// Each order that this returns has to be carried out, and its task be
    /// [named](Self::started).
    pub(super) fn settle(
        &mut self,
        swarm: &mut Swarm,
        may_ask: bool,
        mut new_key: impl FnMut() -> PeerKey,
        now: Duration,
    ) -> Vec<Order> {
        for (piece, is_good) in std::mem::take(&mut swarm.output.checked) {
            for seed in &mut self.seeds {
                seed.is_proven |= seed.unchecked.remove(&piece) && is_good;
            }
        }
        for key in std::mem::take(&mut swarm.output.accused) {
            self.accused(key, swarm, now);
        }
        for seed in &mut self.seeds {
            if let State::Resting { until, .. } = seed.state
                && until <= now
            {
                seed.state = State::Ready;
            }
        }

        let mut orders = Vec::new();
        for at in 0..self.seeds.len() {
            orders.extend(self.go_on(at, swarm, may_ask, now));
        }
        if !may_ask {
            return orders;
        }
        // Peers come first: what is given back here they are asked for right
        // after, unless other web seeds have it by then.
        let keeps_from_peer = |at: &usize| {
            let key = self.seeds[*at].key;
            key.is_some_and(|key| swarm.web_keeps_from_peer(key))
        };
        let mut in_the_way = self.in_the_way(Waiting::Peer, now).into_iter();
        if let Some(at) = in_the_way.find(keeps_from_peer) {
            self.send_away(at, Waiting::Peer, swarm, now);
            return orders;
        }

        // Everybody gets a turn, but first those that were not sent away.
        let full: BTreeSet<&str> = self.seeds.iter().filter_map(Seed::queued).collect();
        let is_full = |seed: &Seed| {
            let hosts = [Some(&seed.server), seed.busy.as_ref()];
            hosts
                .into_iter()
                .flatten()
                .any(|host| full.contains(&**host))
        };
        let mut ready: Vec<usize> = (0..self.seeds.len())
            .filter(|at| self.seeds[*at].is_waiting(now) && !is_full(&self.seeds[*at]))
            .collect();
        ready.sort_by_key(|at| (self.seeds[*at].pace.sent_away, self.seeds[*at].asked));
        for at in ready {
            let waiting = Waiting::Seed {
                failures: self.seeds[at].failures,
                gave_way: self.seeds[at].gave_way,
            };
            let mut has_place = self.count_loading() < MOST_LOADING;
            // As many go as it takes for this one to have something to do.
            while !(has_place && self.begin(at, swarm, &mut new_key, now)) {
                let Some(other) = self.in_the_way(waiting, now).first().copied() else {
                    break;
                };
                self.send_away(other, waiting, swarm, now);
                has_place = true;
            }
            orders.extend(self.go_on(at, swarm, true, now));
        }
        orders
    }

    /// Those that have to go because somebody has nothing to do. First come
    /// those without even a connection.
    fn in_the_way(&self, waiting: Waiting, now: Duration) -> Vec<usize> {
        let mut all: Vec<usize> = (0..self.seeds.len())
            .filter(|at| self.seeds[*at].is_in_the_way(waiting, now))
            .collect();
        all.sort_by_key(|at| self.seeds[*at].queued().is_none());
        all
    }

    /// Ends the load of one that is [in the way](Self::in_the_way). Others can
    /// begin what it has begun.
    fn send_away(&mut self, at: usize, waiting: Waiting, swarm: &mut Swarm, now: Duration) {
        let seed = &mut self.seeds[at];
        let (Some(key), State::Loading(load)) = (seed.key, &mut seed.state) else {
            return;
        };
        if let Some((host, _)) = load.queued.take() {
            // That is nobody's fault.
            seed.busy = Some(host);
            seed.gave_way = seed.gave_way.saturating_add(1);
            seed.state = State::Ready;
            swarm.web_give_back(key);
        } else {
            seed.pace.send_away(waiting);
            // However fast it once was, it is not asked for much at a time.
            seed.speed = 0;
            swarm.web_too_slow(key, now);
            self.failed(at, Fault::Slow, None, swarm, now);
        }
    }

    fn count_loading(&self) -> usize {
        let is_loading = |seed: &&Seed| matches!(seed.state, State::Loading(_));
        self.seeds.iter().filter(is_loading).count()
    }

    /// Has the picker say what a web seed is to be asked for. False if there is
    /// nothing.
    fn begin(
        &mut self,
        at: usize,
        swarm: &mut Swarm,
        new_key: &mut impl FnMut() -> PeerKey,
        now: Duration,
    ) -> bool {
        let most = self.most(at, swarm);
        let seed = &mut self.seeds[at];
        let key = *seed.key.get_or_insert_with(|| {
            let key = new_key();
            swarm.web_join(key);
            key
        });
        // Not before: while it only waits for its turn, what it has begun is
        // for whoever can go on with it.
        swarm.web_wake(key);
        let blocks = swarm.web_run(key, most, now);
        let Some(run) = Run::new(swarm.info(), &blocks) else {
            seed.look = now + LOOK_AGAIN;
            return false;
        };
        self.loads += 1;
        seed.asked = Some(now);
        let bytes = blocks.iter().map(|block| u64::from(block.length)).sum();
        seed.pace.begin(bytes);
        seed.state = State::Loading(Load {
            number: self.loads,
            run,
            since: now,
            bytes: 0,
            is_asking: false,
            queued: None,
            task: None,
        });
        // Some pieces are nothing but padding.
        self.hand_on(at, swarm, now);
        true
    }

    /// How many bytes to ask a web seed for. The picker makes that one piece
    /// at least.
    fn most(&self, at: usize, swarm: &Swarm) -> u64 {
        let seed = &self.seeds[at];
        if seed.bad > 0 && !seed.is_proven {
            return 0;
        }
        let most = match seed.speed {
            0 => FIRST_RUN,
            speed => speed.saturating_mul(RUN_SECONDS),
        };
        let most = most.clamp(FIRST_RUN, LONGEST_RUN);
        // Near the end the others would have nothing to do.
        let is_usable = |seed: &Seed| matches!(seed.state, State::Ready | State::Loading(_));
        let others = self.seeds.iter().enumerate();
        let has_others = swarm.count() > 0
            || others
                .filter(|(other, _)| *other != at)
                .any(|(_, seed)| is_usable(seed));
        if has_others {
            most.min(swarm.missing_bytes() / 2)
        } else {
            most
        }
    }

    /// Asks for the next part of a load if the last one is here, and breaks a
    /// load off that nobody needs any more.
    fn go_on(
        &mut self,
        at: usize,
        swarm: &mut Swarm,
        may_ask: bool,
        now: Duration,
    ) -> Option<Order> {
        let seed = &mut self.seeds[at];
        let (Some(key), State::Loading(load)) = (seed.key, &mut seed.state) else {
            return None;
        };
        let Some(part) = load.run.part() else {
            // All of it is here.
            let took = now.saturating_sub(load.since).as_millis().max(1);
            let speed = u128::from(load.bytes) * 1000 / took;
            if load.bytes > 0 {
                seed.speed = u64::try_from(speed).unwrap_or(u64::MAX);
            }
            seed.failures = 0;
            seed.pace.finish();
            seed.state = State::Ready;
            return None;
        };
        // Others have sent those blocks, or other files are wanted.
        let is_needed = load
            .run
            .blocks_of_part()
            .any(|block| swarm.web_is_asked(key, block));
        if !is_needed {
            seed.state = State::Ready;
            // What else it was to bring can come from anybody.
            swarm.web_give_back(key);
            return None;
        }
        if load.is_asking || !may_ask {
            return None;
        }
        load.is_asking = true;
        load.task = None;
        let number = load.number;
        let address = seed.address.file(swarm.info(), part.file);
        let Some(url) = address.and_then(|address| Url::parse(&address).ok()) else {
            // The link was one, and what is added is escaped.
            self.failed(at, Fault::NotAllowed, None, swarm, now);
            return None;
        };
        Some(Order {
            number,
            key,
            url,
            part,
        })
    }
}

/// How long to leave somebody alone after so many failures.
fn rest(first: Duration, failures: u32) -> Duration {
    let doubled = failures.saturating_sub(1).min(20);
    first.saturating_mul(1 << doubled).min(LONGEST_REST)
}

/// What every request needs.
#[derive(Debug, Clone)]
pub(super) struct Loader {
    pub(super) net: Net,
    pub(super) rule: Rule,
    pub(super) limit: Option<Arc<dyn Throttle>>,
    /// How long a server may say nothing.
    pub(super) patience: Duration,
    pub(super) owner: mpsc::Sender<(PeerKey, FromPeer)>,
}

impl Loader {
    pub(super) fn new(
        setup: Setup,
        limit: Option<Arc<dyn Throttle>>,
        timing: Timing,
        owner: mpsc::Sender<(PeerKey, FromPeer)>,
    ) -> (Self, WebSeeds) {
        let seeds = WebSeeds::new(&setup.links, &setup.rule, timing);
        let loader = Self {
            net: setup.net,
            rule: setup.rule,
            limit,
            patience: timing.request,
            owner,
        };
        (loader, seeds)
    }
}

/// Why nothing more comes.
enum End {
    Fault(Fault, Option<Duration>),
    /// Nobody is there who wants to know.
    Unheard,
}

impl From<Fault> for End {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault, None)
    }
}

/// Carries out an order, and tells the owner of the torrent how it goes.
pub(super) async fn load(loader: Loader, order: Order) {
    let what = match fetch(&loader, &order).await {
        Ok(()) => What::Done,
        Err(End::Fault(fault, wait)) => What::Failed(fault, wait),
        Err(End::Unheard) => return,
    };
    let _ = tell(&loader, &order, what).await;
}

async fn tell(loader: &Loader, order: &Order, what: What) -> Result<(), End> {
    let news = News {
        number: order.number,
        what,
    };
    let sent = loader.owner.send((order.key, FromPeer::Web(news))).await;
    sent.map_err(|_| End::Unheard)
}

async fn fetch(loader: &Loader, order: &Order) -> Result<(), End> {
    let Loader { net, rule, .. } = loader;
    let range = &order.part.range;
    let bytes = format!("bytes={}-{}", range.start, range.end - 1);
    let ours = [
        // The client would ask for compression, and with that nobody could
        // say which bytes of the file have come.
        (ACCEPT_ENCODING, HeaderValue::from_static("identity")),
        (
            RANGE,
            HeaderValue::try_from(bytes).map_err(|_| Fault::NoRanges)?,
        ),
    ];
    // The client makes a header of a login in the link.
    let mut request = net
        .get(order.url.clone())
        .headers(HeaderMap::from_iter(ours.clone()))
        .build()
        .map_err(|_| Fault::BadRedirect)?;

    let mut waited = Duration::ZERO;
    for _ in 0..=MOST_REDIRECTS {
        let url = request.url().clone();
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Fault::BadRedirect.into());
        }
        let allowed = rule.addresses(&url).ok_or(Fault::NotAllowed)?;
        let headers = request.headers().clone();
        // The downloads of the app can fill the host up. That is no fault of
        // the server, so its time does not run yet.
        let mut slot = pin!(net.limiter().acquire(&url));
        let slot = match timeout(SOON, &mut slot).await {
            Ok(slot) => slot,
            Err(_) => {
                let host = server(&url).ok_or(Fault::BadRedirect)?;
                tell(loader, order, What::Queued(host)).await?;
                let slot = slot.await;
                tell(loader, order, What::Connected).await?;
                slot
            }
        };
        let slot = slot.map_err(|_| Fault::BadRedirect)?;
        let reply = slot.offer(net.send_once(request, allowed));
        let since = Instant::now();
        let reply = timeout(loader.patience, reply).await;
        waited += since.elapsed();
        let mut reply = reply
            .map_err(|_| Fault::Silent)?
            .map_err(|error| fault(&error))?;

        if let Some(to) = reply.redirect() {
            // The login is not for anybody else.
            let is_same = to.origin() == url.origin();
            // Nothing has come, and that took time as well.
            let nothing = What::Bytes(Vec::new(), std::mem::take(&mut waited));
            tell(loader, order, nothing).await?;
            request = Request::new(Method::GET, to);
            *request.headers_mut() = match is_same {
                true => headers,
                false => HeaderMap::from_iter(ours.clone()),
            };
            continue;
        }
        let text = |name: HeaderName| reply.headers().get(name)?.to_str().ok();
        let head = Reply {
            status: reply.status().as_u16(),
            content_range: text(CONTENT_RANGE),
            content_length: reply.content_length(),
            content_encoding: text(CONTENT_ENCODING),
        };
        if let Err(fault) = head.check(&order.part) {
            return Err(End::Fault(fault, reply.retry_after()));
        }

        let mut left = range.end - range.start;
        while left > 0 {
            let since = Instant::now();
            let chunk = timeout(loader.patience, reply.chunk()).await;
            waited += since.elapsed();
            let chunk = match chunk {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Err(error)) if is_silence(&error) => return Err(Fault::Silent.into()),
                Ok(_) => return Err(Fault::Cut.into()),
                Err(_) => return Err(Fault::Silent.into()),
            };
            let some = usize::try_from(left).unwrap_or(usize::MAX).min(chunk.len());
            for bytes in chunk[..some].chunks(STEP) {
                if let Some(limit) = &loader.limit {
                    limit.take(bytes.len() as u64).await;
                }
                let bytes = What::Bytes(bytes.to_vec(), std::mem::take(&mut waited));
                tell(loader, order, bytes).await?;
            }
            left -= some as u64;
        }
        return Ok(());
    }
    Err(Fault::BadRedirect.into())
}

/// What it says about a server that there was no reply.
fn fault(error: &NetError) -> Fault {
    debug!(%error, "no reply from a web seed");
    match error {
        // A name that leads to such an address only now can lead elsewhere
        // later: before one has logged in to a public Wi-Fi, it often gives
        // every name an address of its own.
        NetError::AddressNotAllowed { url } if url.domain().is_none() => Fault::NotAllowed,
        error if is_silence(error) => Fault::Silent,
        _ => Fault::Unreachable,
    }
}

/// True if there was a connection, and nothing came over it for as long as
/// the client waits. It can have less patience than we have.
fn is_silence(error: &NetError) -> bool {
    matches!(error, NetError::Transport(error) if error.is_timeout() && !error.is_connect())
}

#[cfg(test)]
mod crowded;

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use allmedia_net::NetConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::Info;
    use crate::bencode::Item;
    use crate::peer::Bitfield;
    use crate::picker::Priority;
    use crate::session::swarm::Rules;

    const KIB: u64 = 1024;
    const PIECE: u64 = 64 * KIB;

    /// The rule for a torrent without a tracker at home.
    fn public() -> Rule {
        Rule::new(false, [""; 0])
    }

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    /// Web seeds of a torrent with one file, a clock, and servers that do what
    /// the test says. The pieces are loaded in their order. The last one, which
    /// would go before the rest, is here already.
    struct Stage {
        seeds: WebSeeds,
        swarm: Swarm,
        now: Duration,
        keys: u64,
    }

    impl Stage {
        fn new(pieces: u64, links: &[&str], rule: Rule) -> Self {
            let all = pieces + 1;
            let info = Item::dict([
                ("length", Item::from((all * PIECE) as i64)),
                ("name", Item::from("t")),
                ("piece length", Item::from(PIECE as i64)),
                ("pieces", Item::from(vec![0; all as usize * 20])),
            ]);
            let info = Info::from_bytes(&info.encode()).expect("a torrent");
            let timing = Timing::default();
            let rules = Rules {
                timing,
                upload_slots: 0,
                port: 1,
                node_port: None,
            };
            let mut have = Bitfield::none(all as u32);
            assert!(have.set(pieces as u32));
            let mut swarm =
                Swarm::new(info, &have, &[Priority::Normal], rules, 1).expect("a swarm");
            swarm.set_sequential(true);
            let links: Vec<String> = links.iter().map(|link| (*link).to_owned()).collect();
            Self {
                seeds: WebSeeds::new(&links, &rule, timing),
                swarm,
                now: Duration::ZERO,
                keys: 0,
            }
        }

        fn settle(&mut self) -> Vec<Order> {
            let new_key = || {
                self.keys += 1;
                PeerKey(self.keys)
            };
            self.seeds.settle(&mut self.swarm, true, new_key, self.now)
        }

        /// The only order there is now.
        fn order(&mut self) -> Order {
            let mut orders = self.settle();
            assert_eq!(orders.len(), 1);
            orders.remove(0)
        }

        fn say(&mut self, order: &Order, what: What) {
            let number = order.number;
            let news = News { number, what };
            self.seeds.take(news, &mut self.swarm, self.now);
        }

        /// The server sends all of it, and it is good.
        fn deliver(&mut self, order: &Order, took: Duration) {
            self.now += took;
            let length = bytes(order);
            self.say(order, What::Bytes(vec![0; length as usize], took));
            self.say(order, What::Done);
            for (block, _, is_last) in std::mem::take(&mut self.swarm.output.writes) {
                if is_last {
                    self.swarm.verified(block.index, self.now);
                }
            }
        }

        /// How long web seed `at` still rests.
        fn rest(&self, at: usize) -> Option<(Fault, Duration)> {
            match self.seeds.infos(self.now)[at].state {
                WebSeedState::Resting { reason, next } => Some((reason, next)),
                _ => None,
            }
        }
    }

    fn bytes(order: &Order) -> u64 {
        order.part.range.end - order.part.range.start
    }

    #[test]
    fn a_request_brings_what_the_server_sends_in_eight_seconds() {
        let mut stage = Stage::new(2000, &["http://h.example/t"], public());
        // Nobody knows how fast it is.
        let order = stage.order();
        assert_eq!(bytes(&order), 1024 * KIB);
        stage.deliver(&order, ms(2000));
        // That was 512 KiB a second.
        let order = stage.order();
        assert_eq!(bytes(&order), 4096 * KIB);
        stage.deliver(&order, ms(100));
        let order = stage.order();
        assert_eq!(bytes(&order), 16 * 1024 * KIB);
        // One that is very slow is still asked for a useful part.
        stage.deliver(&order, ms(1_000_000));
        assert_eq!(bytes(&stage.order()), 1024 * KIB);
    }

    #[test]
    fn one_leaves_something_for_the_others_near_the_end() {
        let links = ["http://a.example/t", "http://b.example/t"];
        let mut stage = Stage::new(16, &links, public());
        let orders = stage.settle();
        let lengths: Vec<u64> = orders.iter().map(bytes).collect();
        // Half of what is missing, and the rest: what the first one is asked
        // for is missing too.
        assert_eq!(lengths, [8 * PIECE, 8 * PIECE]);
        assert_eq!(orders[0].part.range.end, orders[1].part.range.start);
    }

    #[test]
    fn four_are_asked_at_a_time_and_everybody_gets_a_turn() {
        let links: Vec<String> = (0..7).map(|at| format!("http://{at}.example/t")).collect();
        let links: Vec<&str> = links.iter().map(String::as_str).collect();
        let mut stage = Stage::new(1000, &links, public());
        let mut open = stage.settle();
        let mut hosts = Vec::new();
        for _ in 0..14 {
            assert_eq!(open.len(), MOST_LOADING);
            assert_eq!(stage.seeds.count_loading(), MOST_LOADING);
            assert!(stage.settle().is_empty());
            let done = open.remove(0);
            stage.deliver(&done, ms(1000));
            hosts.push(done.url.host_str().map(str::to_owned));
            open.extend(stage.settle());
        }
        // Whoever is done waits until those that were waiting are done.
        for some in hosts.windows(7) {
            let some: BTreeSet<_> = some.iter().collect();
            assert_eq!(some.len(), 7, "{hosts:?}");
        }
    }

    /// Four web seeds that send a byte every half a second, and one that waits.
    /// The time for those bytes counts if `is_their_fault`. Returns how long
    /// it was until the fifth one was asked, if it was within ten minutes.
    fn wait_for_a_place(stage: &mut Stage, is_their_fault: bool) -> Option<(Duration, Order)> {
        let slow = stage.settle();
        assert_eq!(slow.len(), MOST_LOADING);
        for _ in 0..1200 {
            stage.now += ms(500);
            let waited = ms(if is_their_fault { 500 } else { 0 });
            for order in &slow {
                stage.say(order, What::Bytes(vec![0], waited));
            }
            if let Some(order) = stage.settle().pop() {
                return Some((stage.now, order));
            }
        }
        None
    }

    const FIVE: [&str; 5] = [
        "http://a.example/t",
        "http://b.example/t",
        "http://c.example/t",
        "http://d.example/t",
        "http://good.example/t",
    ];

    #[test]
    fn four_that_send_next_to_nothing_do_not_keep_a_good_one_out() {
        let pieces = 128;
        let mut stage = Stage::new(pieces, &FIVE, public());
        let (waited, order) = wait_for_a_place(&mut stage, true).expect("a place");
        assert_eq!(waited, Timing::default().request);
        assert_eq!(order.url.host_str(), Some("good.example"));
        // Only one had to go.
        assert_eq!(stage.rest(0), Some((Fault::Slow, ms(15_000))));
        assert_eq!(stage.seeds.count_loading(), MOST_LOADING);

        // From then on the good one is asked again and again until it has
        // given everything, though the others come back.
        let mut open = vec![order];
        for _ in 0..1000 {
            stage.now += ms(1000);
            for order in std::mem::take(&mut open) {
                if order.url.host_str() == Some("good.example") {
                    stage.deliver(&order, ms(0));
                } else {
                    stage.say(&order, What::Bytes(vec![0], ms(1000)));
                    open.push(order);
                }
            }
            open.extend(stage.settle());
            if stage.swarm.is_complete() {
                break;
            }
        }
        assert!(
            stage.swarm.is_complete(),
            "{:#?}",
            stage.seeds.infos(stage.now)
        );
    }

    #[test]
    fn time_that_is_not_the_servers_fault_does_not_count_against_it() {
        let mut stage = Stage::new(128, &FIVE, public());
        assert!(wait_for_a_place(&mut stage, false).is_none());
    }

    #[test]
    fn a_slow_one_goes_on_while_nobody_waits_for_its_place() {
        let mut stage = Stage::new(128, &FIVE[..4], public());
        assert!(wait_for_a_place(&mut stage, true).is_none());
        assert_eq!(stage.seeds.count_loading(), MOST_LOADING);
    }

    #[test]
    fn whoever_waits_for_a_connection_makes_room_but_not_for_the_same_host() {
        let links: Vec<String> = (0..6).map(|at| format!("http://a.example/{at}")).collect();
        let links = links.iter().map(String::as_str);
        let same: Vec<&str> = links.clone().collect();
        // Another port is another server.
        let more: Vec<&str> = links.chain(["http://a.example:81/t"]).collect();
        for (links, goes) in [(same, 0), (more, 1)] {
            let mut stage = Stage::new(128, &links, public());
            // The other one is asked last, as if it had been asked before.
            if let Some(last) = stage.seeds.seeds.get_mut(6) {
                last.asked = Some(Duration::ZERO);
            }
            let open = stage.settle();
            assert_eq!(open.len(), MOST_LOADING);
            for order in &open {
                let host = server(&order.url).expect("a host");
                stage.say(order, What::Queued(host));
            }
            // The two that are left at the same host would only take the
            // place in the queue from others.
            for expected in [goes, 0, 0] {
                stage.now += ms(1000);
                assert_eq!(stage.settle().len(), expected);
                assert_eq!(stage.seeds.count_loading(), MOST_LOADING);
            }
            let all = stage.seeds.infos(stage.now);
            let is_waiting = |info: &&WebSeedInfo| info.state == WebSeedState::Waiting;
            assert_eq!(all[..4].iter().filter(is_waiting).count(), goes);
            // With a connection they are like any others.
            for order in &open {
                stage.say(order, What::Connected);
            }
            stage.now += ms(1000);
            assert!(stage.settle().is_empty());
        }
    }

    #[test]
    fn one_cannot_rest_on_what_it_sent_at_first() {
        let stretch = ms(60_000);
        let mut pace = Pace::default();
        pace.add(100 * LEAST, stretch, stretch);
        assert!(!pace.is_slow);
        pace.add(LEAST - 1, stretch - ms(1), stretch);
        assert!(!pace.is_slow);
        pace.add(0, ms(1), stretch);
        assert!(pace.is_slow);
        pace.add(LEAST, stretch, stretch);
        assert!(!pace.is_slow);
    }

    #[test]
    fn a_rest_doubles_and_ends_when_something_comes() {
        let mut stage = Stage::new(100, &["http://h.example/t"], public());
        for seconds in [15, 30, 60, 120, 240, 480, 960, 1920, 3600, 3600] {
            let order = stage.order();
            stage.say(&order, What::Failed(Fault::Unreachable, None));
            let rest = Duration::from_secs(seconds);
            assert_eq!(stage.rest(0), Some((Fault::Unreachable, rest)));
            stage.now += rest - ms(1);
            assert!(stage.settle().is_empty());
            stage.now += ms(1);
        }
        let order = stage.order();
        stage.deliver(&order, ms(10));
        let order = stage.order();
        stage.say(&order, What::Failed(Fault::Cut, None));
        assert_eq!(stage.rest(0), Some((Fault::Cut, ms(15_000))));
    }

    #[test]
    fn a_server_can_ask_for_a_longer_rest_but_not_for_ever() {
        let mut stage = Stage::new(100, &["http://h.example/t"], public());
        for (asked, rest) in [(1, 15), (100, 100), (1_000_000, 3600)] {
            let order = stage.order();
            let asked = Duration::from_secs(asked);
            stage.say(&order, What::Failed(Fault::Busy(429), Some(asked)));
            let rest = Duration::from_secs(rest);
            assert_eq!(stage.rest(0), Some((Fault::Busy(429), rest)));
            stage.now += rest;
        }
    }

    #[test]
    fn a_bad_piece_does_not_shorten_a_rest() {
        // How long it rests already, and what is left of it 5 seconds later,
        // when a piece from before turns out to be bad.
        let busy = Fault::Busy(429);
        for (asked, rest) in [
            (1800, (busy, ms(1_795_000))),
            (1, (Fault::BadPiece, ms(15_000))),
        ] {
            let mut stage = Stage::new(100, &["http://h.example/t"], public());
            let order = stage.order();
            stage.say(&order, What::Bytes(vec![0; PIECE as usize], ms(1)));
            let asked = Duration::from_secs(asked);
            stage.say(&order, What::Failed(busy, Some(asked)));
            stage.now += ms(5000);
            stage.swarm.failed(0);
            assert!(stage.settle().is_empty());
            assert_eq!(stage.rest(0), Some(rest));
        }
    }

    #[test]
    fn news_of_a_load_that_was_broken_off_do_nothing() {
        let mut stage = Stage::new(100, &["http://h.example/t"], public());
        let old = stage.order();
        stage.seeds.close(&mut stage.swarm);
        let new = stage.order();
        assert_ne!((old.number, old.key), (new.number, new.key));
        stage.say(&old, What::Bytes(vec![0; 100], ms(1)));
        stage.say(&old, What::Failed(Fault::OtherSize, None));
        let info = stage.seeds.infos(stage.now).remove(0);
        assert_eq!((info.state, info.downloaded), (WebSeedState::Loading, 0));
    }

    #[test]
    fn a_file_that_peers_have_sent_is_not_loaded_to_the_end() {
        let mut stage = Stage::new(4, &["http://h.example/t"], public());
        let order = stage.order();
        assert_eq!(bytes(&order), 4 * PIECE);
        for piece in 0..4 {
            assert!(stage.settle().is_empty());
            let state = stage.seeds.infos(stage.now)[0].state;
            assert_eq!(state, WebSeedState::Loading);
            stage.swarm.verified(piece, stage.now);
        }
        assert!(stage.settle().is_empty());
        let state = stage.seeds.infos(stage.now)[0].state;
        assert_eq!(state, WebSeedState::Waiting);
    }

    #[test]
    fn web_seeds_are_listed_once_and_only_so_many() {
        let many: Vec<String> = (0..40).map(|at| format!("http://h.example/{at}")).collect();
        let links = ["ftp://h/t", "http://h.example/0", "http://", "nonsense"];
        let links = links.into_iter().chain(many.iter().map(String::as_str));
        let links: Vec<&str> = links.collect();
        let stage = Stage::new(4, &links, public());
        let infos = stage.seeds.infos(stage.now);
        assert_eq!(infos.len(), MOST_SEEDS);
        assert_eq!(infos[0].name, "http://h.example/0");
        assert_eq!(infos[1].name, "http://h.example/1");
    }

    /// Whether the rule lets something be sent there, and if so, whether a
    /// name may lead to a private address.
    fn allows(rule: &Rule, link: &str) -> Option<bool> {
        let url = Url::parse(link).expect("a link");
        let private = "10.0.0.1".parse().expect("an address");
        rule.addresses(&url).map(|allowed| allowed(private))
    }

    #[test]
    fn only_the_host_of_a_local_tracker_is_allowed_with_it() {
        let trackers = [
            "http://t.example/announce",
            "udp://192.168.1.5:6969/announce",
            "https://NAS.local.:8080/announce?key=1",
            "udp://[::1]:1/announce",
            "?",
        ];
        let rule = Rule::new(false, trackers);
        for home in [
            "http://192.168.1.5/t",
            "https://192.168.1.5:99/t",
            "http://nas.local/t",
            "http://[::1]/t",
        ] {
            assert_eq!(allows(&rule, home), Some(true), "{home}");
            assert_eq!(allows(&public(), home), None, "{home}");
            assert_eq!(allows(&Rule::new(true, [""; 0]), home), Some(true));
        }
        for other in ["http://192.168.1.1/t", "http://localhost/t", "http://nas/t"] {
            assert_eq!(allows(&rule, other), None, "{other}");
        }
        // A public name does not become one of the house by being a tracker.
        assert_eq!(allows(&rule, "http://t.example/t"), Some(false));
        assert_eq!(allows(&rule, "http://h.example/t"), Some(false));
    }

    /// Lets so little through at a time that it takes longer than the server.
    #[derive(Debug)]
    struct Steps(Duration);

    impl Throttle for Steps {
        fn take(&self, _: u64) -> crate::session::Taken<'_> {
            Box::pin(tokio::time::sleep(self.0))
        }
    }

    #[tokio::test]
    async fn only_the_wait_for_the_server_is_counted() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("an address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("a connection");
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.expect("a request"));
            }
            let length = 4 * PIECE;
            let last = length - 1;
            let whole = length + PIECE;
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{last}/{whole}\r\n\
                Content-Length: {length}\r\nConnection: close\r\n\r\n"
            );
            let mut reply = head.into_bytes();
            reply.resize(reply.len() + length as usize, 0);
            socket.write_all(&reply).await.expect("a reply");
        });
        let link = format!("http://{address}/t");
        let rule = Rule::new(true, [""; 0]);
        let mut stage = Stage::new(4, &[&link], rule.clone());
        let order = stage.order();
        let (owner, mut news) = mpsc::channel(99);
        let net = Net::new(&NetConfig::default()).expect("a client");
        let (for_slot, for_limit) = (ms(200), ms(20));
        let loader = Loader {
            net: net.clone(),
            rule,
            limit: Some(Arc::new(Steps(for_limit))),
            patience: Duration::from_secs(30),
            owner,
        };

        let since = Instant::now();
        let mut slots = Vec::new();
        for _ in 0..net.limiter().max_per_host() {
            let slot = net.limiter().acquire(&order.url).await;
            slots.push(slot.expect("a slot"));
        }
        let release = async {
            tokio::time::sleep(for_slot).await;
            drop(slots);
        };
        let (end, ()) = tokio::join!(fetch(&loader, &order), release);
        assert!(end.is_ok());
        let all = since.elapsed();
        drop(loader);
        let (mut steps, mut length, mut counted) = (0, 0, Duration::ZERO);
        while let Some((_, FromPeer::Web(news))) = news.recv().await {
            if let What::Bytes(bytes, waited) = news.what {
                steps += 1;
                length += bytes.len() as u64;
                counted += waited;
            }
        }
        assert_eq!(length, bytes(&order));
        // However long each of these took, they were one after another.
        assert!(counted > Duration::ZERO);
        assert!(
            counted + for_slot + for_limit * steps <= all,
            "{counted:?} of {all:?}"
        );
        server.await.expect("a server");
    }

    #[tokio::test]
    async fn a_server_cannot_send_us_into_the_private_network() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let address = listener.local_addr().expect("an address");
        let paths = Arc::new(Mutex::new(Vec::new()));
        let notes = paths.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.expect("a request"));
                }
                let head = String::from_utf8(head).expect("text");
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                notes.lock().expect("the notes").push(path);
                // It is the same server, but as anybody else would see it.
                let port = address.port();
                let reply = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/private\r\n\
                    Content-Length: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(reply.as_bytes()).await.expect("a reply");
            }
        });
        // The first request is allowed, since a tracker is there.
        let link = format!("http://{address}/t");
        let rule = Rule::new(false, [&link]);
        let (owner, mut news) = mpsc::channel(9);
        let net = Net::new(&NetConfig::default()).expect("a client");
        let mut stage = Stage::new(4, &[&link], rule.clone());
        let order = stage.order();
        let loader = Loader {
            net: net.clone(),
            rule,
            limit: None,
            patience: Duration::from_secs(30),
            owner,
        };
        let end = fetch(&loader, &order).await;
        assert!(matches!(end, Err(End::Fault(Fault::NotAllowed, None))));
        // The time for being sent elsewhere counts at once, not only when
        // something comes at last.
        let Ok((_, FromPeer::Web(first))) = news.try_recv() else {
            panic!("no news");
        };
        let What::Bytes(nothing, waited) = first.what else {
            panic!("{first:?}");
        };
        assert!(nothing.is_empty() && waited > Duration::ZERO);

        // And by address: a link says itself where it leads, but a name can
        // lead elsewhere later.
        let named = format!("http://localhost:{}/t", address.port());
        for (link, why) in [(link, Fault::NotAllowed), (named, Fault::Unreachable)] {
            let url = Url::parse(&link).expect("a link");
            let request = net.get(url).build().expect("a request");
            let reply = net.send_once(request, |address| !is_private(address));
            let Err(error) = reply.await else {
                panic!("{link} was asked");
            };
            assert_eq!(fault(&error), why);
        }
        assert_eq!(*paths.lock().expect("the notes"), ["/t"]);
        server.abort();
    }
}
