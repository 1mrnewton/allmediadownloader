//! Asking trackers over the network.

mod http;
mod udp;

use std::collections::HashMap;
use std::fmt;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use allmedia_net::Net;
use tokio::time::{Instant, timeout};
use tracing::debug;

use super::link::Link;
use super::reply::message;
use super::secrets::without_secrets;
use super::udp::{Request, Response, UrlData};
use super::{
    Announce, Error, Event, MAX_SCRAPE_HASHES, MIN_INTERVAL, Reply, Swarm, Tiers, TrackerName,
    random_key,
};
use crate::{InfoHash, PeerId};

/// The first wait after no tracker answered. It doubles with every further
/// failure.
const FIRST_RETRY: Duration = Duration::from_secs(30);

/// The longest wait after no tracker answered, and that for one which did not
/// when it was asked for more peers.
pub(crate) const LAST_RETRY: Duration = Duration::from_secs(30 * 60);

/// With many trackers to ask, an equal share of the time can be too short
/// for any of them. So each may take this long, but never more than half of
/// what is left while another one waits.
const FAIR_TURN: Duration = Duration::from_secs(5);

/// With less time than this a tracker is not asked at all: hardly any could
/// answer.
const LEAST_TURN: Duration = Duration::from_millis(50);

/// No limit is longer, so that no sum of times overflows.
const MAX_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// How an [`Announcer`] asks.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AnnouncerOptions {
    /// How many peers to ask for. `None`, the default, leaves it to the
    /// tracker.
    pub num_want: Option<u32>,
    /// The longest time one tracker gets before the next one is asked. The
    /// default is 45 seconds, in which a UDP tracker is sent every request
    /// twice.
    pub tracker_limit: Duration,
    /// The first wait for the answer of a UDP tracker, after which the
    /// request is sent again; every further wait is twice as long. BEP 15
    /// says 15 seconds, which is the default. Tests want less.
    pub udp_wait: Duration,
}

impl Default for AnnouncerOptions {
    fn default() -> Self {
        Self {
            num_want: None,
            tracker_limit: Duration::from_secs(45),
            udp_wait: Duration::from_secs(15),
        }
    }
}

/// How far a download is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Bytes sent to peers since the download was started.
    pub uploaded: u64,
    /// Bytes received from peers since the download was started.
    pub downloaded: u64,
    /// Bytes still missing. While the size is not known (a magnet link), any
    /// number but zero.
    pub left: u64,
}

/// The answer to an announce, and who gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Announced {
    /// The tracker that answered.
    pub tracker: TrackerName,
    /// What it said.
    pub reply: Reply,
}

/// Keeps the trackers of one torrent informed and gets peers from them.
///
/// Trackers are asked in the order of their [`Tiers`] until one answers. This
/// remembers what each of them has been told and adds the events itself:
///
/// - `started` goes with the first announce each tracker answers;
/// - `completed` goes to a tracker that knows the download as unfinished,
///   once nothing is left;
/// - `stopped` goes, by [`stop`](Self::stop), to every tracker that has
///   answered and to no other.
///
/// It has no clock of its own: the owner calls [`announce`](Self::announce)
/// when [`due_in`](Self::due_in) has passed, when the download completes, and
/// when it needs more peers.
///
/// The one that answers may know fewer peers than are needed. Then
/// [`announce_more`](Self::announce_more) asks the next tier too, without
/// asking any tracker more often than that wants.
///
/// ```no_run
/// use std::time::Duration;
///
/// use allmedia_net::{Net, NetConfig};
/// use allmedia_torrent::tracker::{Announcer, Progress, Tiers};
/// use allmedia_torrent::{Metainfo, PeerId};
///
/// # async fn run(torrent: Metainfo) -> Result<(), Box<dyn std::error::Error>> {
/// let net = Net::new(&NetConfig::default())?;
/// let tiers = Tiers::shuffled(torrent.tracker_tiers());
/// let mut announcer = Announcer::new(net, torrent.info_hash(), PeerId::random()?, 6881, tiers)?;
///
/// let progress = Progress { left: torrent.info().total_length(), ..Progress::default() };
/// let announced = announcer.announce(progress, Duration::from_secs(120)).await?;
/// println!("{} gave {} peers", announced.tracker, announced.reply.peers.len());
///
/// tokio::time::sleep(announcer.due_in()).await;
/// announcer.announce(progress, Duration::from_secs(120)).await?;
///
/// announcer.stop(progress, Duration::from_secs(5)).await?;
/// # Ok(())
/// # }
/// ```
pub struct Announcer {
    net: Net,
    udp: udp::Client,
    options: AnnouncerOptions,
    info_hash: InfoHash,
    peer_id: PeerId,
    port: u16,
    key: u32,
    tiers: Tiers,
    /// The trackers that have answered since the last stop, by link.
    known: HashMap<String, Known>,
    /// The link of the tracker that answered last.
    current: Option<String>,
    /// When the next regular announce is due.
    due: Option<Instant>,
    /// What came of the last announce to each tracker, by link.
    asked: HashMap<String, Asked>,
    /// Announces in a row that no tracker answered.
    failures: u32,
}

/// What passed between this client and one tracker.
#[derive(Debug, Clone, Default)]
struct Known {
    /// It counts this client among those that are still downloading.
    unfinished: bool,
    tracker_id: Option<Vec<u8>>,
}

/// What came of the last announce to a tracker.
#[derive(Debug, Clone, Copy)]
enum Asked {
    Answered {
        /// Before this it is sent events only.
        earliest: Instant,
        /// Before this nobody asks it for peers beside another one. It may
        /// have said how often it can be asked. If not, that is its interval:
        /// only the tracker in use is asked sooner.
        more_from: Instant,
        /// When it wants to hear the next time.
        due: Instant,
    },
    /// It gave no answer. Until then nobody asks it just for more peers. If
    /// the last announce failed, that is no later than the next one.
    Failed { until: Instant },
}

impl Announcer {
    /// For the torrent `info_hash`, whose peers can reach this client on the
    /// TCP port `port`.
    ///
    /// `net` is the client for HTTP trackers. Its proxy and its limit of
    /// connections apply; its retries do not, because the next tracker is
    /// asked instead. UDP trackers are asked without a proxy.
    pub fn new(
        net: Net,
        info_hash: InfoHash,
        peer_id: PeerId,
        port: u16,
        tiers: Tiers,
    ) -> Result<Self, Error> {
        let options = AnnouncerOptions::default();
        Ok(Self {
            net,
            udp: udp::Client::new(options.udp_wait),
            options,
            info_hash,
            peer_id,
            port,
            key: random_key()?,
            tiers,
            known: HashMap::new(),
            current: None,
            due: None,
            asked: HashMap::new(),
            failures: 0,
        })
    }

    /// The same with other options.
    #[must_use]
    pub fn with_options(mut self, options: AnnouncerOptions) -> Self {
        self.udp = udp::Client::new(options.udp_wait);
        self.options = options;
        self
    }

    /// The trackers in the order they will be asked next.
    pub fn tiers(&self) -> &Tiers {
        &self.tiers
    }

    /// How long until the next regular announce: the interval the tracker
    /// asked for, or a growing pause after a failure. Zero before the first
    /// announce.
    pub fn due_in(&self) -> Duration {
        until(self.due)
    }

    /// How long until an announce just for more peers is allowed: the least
    /// interval the tracker asked for. An HTTP tracker that named none gets
    /// [`MIN_INTERVAL`]; a UDP tracker wants the whole interval respected.
    pub fn allowed_in(&self) -> Duration {
        let current = self.current.as_ref();
        current.map_or(Duration::ZERO, |link| self.rests_for(link))
    }

    /// How long until [`announce_more`](Self::announce_more) has somebody to
    /// ask, or `None` if it never will. Unless the owner `needs_peers`, only
    /// those count that have answered it before, and want to hear of this
    /// client at their intervals.
    pub fn more_in(&self, needs_peers: bool) -> Option<Duration> {
        self.others()
            .filter_map(|tier| self.tier_in(tier, needs_peers))
            .min()
    }

    /// Whether the last [`announce`](Self::announce) had an answer, or came
    /// too soon after one. If not, the next one is due after a growing pause.
    pub fn is_served(&self) -> bool {
        self.failures == 0 && self.current.is_some()
    }

    /// Whether any tracker gave an answer when it was asked last. That can be
    /// so while the first ones fail: then the others can still be
    /// [asked for more peers](Self::announce_more).
    pub fn has_answer(&self) -> bool {
        let mut asked = self.asked.values();
        asked.any(|asked| matches!(asked, Asked::Answered { .. }))
    }

    /// How long a tracker that has answered wants to hear of events only.
    fn rests_for(&self, link: &str) -> Duration {
        match self.asked.get(link) {
            Some(Asked::Answered { earliest, .. }) => until(Some(*earliest)),
            _ => Duration::ZERO,
        }
    }

    /// The tiers but for that of the tracker that answered last.
    fn others(&self) -> impl Iterator<Item = &[String]> {
        let is_current =
            |tier: &&[String]| tier.iter().any(|link| Some(link) == self.current.as_ref());
        self.tiers.each().filter(move |tier| !is_current(tier))
    }

    /// How long until a tier may be asked beside the one that is asked first.
    /// The trackers of a tier know the same peers, so one of them that has
    /// answered speaks for all.
    fn tier_in(&self, tier: &[String], needs_peers: bool) -> Option<Duration> {
        let asked = || tier.iter().map(|link| self.asked.get(link));
        let answered = asked().filter_map(|asked| match asked {
            Some(Asked::Answered { more_from, due, .. }) => Some((*more_from, *due)),
            _ => None,
        });
        if let Some((more_from, due)) = answered.max() {
            return Some(until(Some(if needs_peers { more_from } else { due })));
        }
        let free = asked().map(|asked| match asked {
            Some(Asked::Failed { until: then }) => until(Some(*then)),
            _ => Duration::ZERO,
        });
        free.min().filter(|_| needs_peers)
    }

    /// Announces to the first tracker that answers, with the event that is
    /// due, and gives its reply.
    ///
    /// All of it takes no longer than `limit`. The time is shared among the
    /// trackers that are left to ask, so that a dead one does not use up what
    /// a working one needs: while another one waits, none gets more than half
    /// of what is left. If there are too many for the time, the last ones are
    /// not asked, and the error says so ([`Error::NotAsked`]).
    ///
    /// If only a regular announce is due and the tracker does not want one
    /// yet, nothing is sent and the error is [`Error::TooSoon`]. Nor is
    /// anything sent to one that has just answered
    /// [`announce_more`](Self::announce_more), or to those behind it. If all
    /// in front of it fail, they are asked again after the same growing pause
    /// as if it was not there.
    pub async fn announce(
        &mut self,
        progress: Progress,
        limit: Duration,
    ) -> Result<Announced, Error> {
        if self.tiers.is_empty() {
            return Err(Error::NoTrackers);
        }
        let wait = self.allowed_in();
        if !wait.is_zero() && !self.completion_is_news(progress) {
            return Err(Error::TooSoon(wait));
        }

        let links: Vec<String> = self.tiers.iter().map(str::to_owned).collect();
        // One that has answered a moment ago stands for all behind it.
        let rests = |link: &String| {
            !self.rests_for(link).is_zero() && !self.is_completion_for(link, progress)
        };
        let resting = links.iter().position(rests);
        let links = &links[..resting.map_or(links.len(), |at| at + 1)];
        let (to_ask, resting) = match resting {
            Some(at) => (&links[..at], links.get(at)),
            None => (links, None),
        };
        let Round { answer, errors } = self.ask(to_ask, progress, limit).await;
        if let Some((link, reply)) = answer {
            self.failures = 0;
            self.due = Some(Instant::now() + reply.interval);
            self.current = Some(link.clone());
            return Ok(self.take(&link, reply, progress, false));
        }
        if errors.is_empty()
            && let Some(link) = resting
            && let Some(Asked::Answered { due, .. }) = self.asked.get(link)
        {
            self.failures = 0;
            self.due = Some(*due);
            self.current = Some(link.clone());
            return Err(Error::TooSoon(self.allowed_in()));
        }
        // Also if one rests behind those that failed. That it has answered once
        // is no reason to leave them alone until it is due itself.
        self.current = None;
        let pause = FIRST_RETRY.saturating_mul(1 << self.failures.min(10));
        self.failures = self.failures.saturating_add(1);
        let due = Instant::now() + pause.min(LAST_RETRY);
        self.due = Some(due);
        self.forgive(due);
        Err(Error::AllFailed(errors))
    }

    /// If nobody answers it is hardly the fault of each of them: there may be
    /// no network. So each can be asked for more peers, too, as soon as the
    /// next round begins.
    fn forgive(&mut self, due: Instant) {
        for asked in self.asked.values_mut() {
            if let Asked::Failed { until } = asked {
                *until = due.min(*until);
            }
        }
    }

    /// Announces to another tier as well, for more peers than the tracker
    /// knows that [`announce`](Self::announce) has asked: to the first tier
    /// that [may be asked](Self::more_in), and there to the first tracker that
    /// answers. One that has answered is asked again after the least interval
    /// it has named, or else after its whole interval. One that gives no answer
    /// is left alone for a while, but no longer than those that
    /// [`announce`](Self::announce) has asked in vain. If there is nobody to
    /// ask, the error is
    /// [`Error::TooSoon`] or [`Error::NoTrackers`].
    ///
    /// Not for a private torrent: that uses one tracker at a time, and another
    /// one only when that fails (BEP 27).
    pub async fn announce_more(
        &mut self,
        progress: Progress,
        needs_peers: bool,
        limit: Duration,
    ) -> Result<Announced, Error> {
        let wait = self.more_in(needs_peers).ok_or(Error::NoTrackers)?;
        let is_free = |tier: &&[String]| self.tier_in(tier, needs_peers) == Some(Duration::ZERO);
        let Some(tier) = self.others().find(is_free) else {
            return Err(Error::TooSoon(wait));
        };
        let has_answered =
            |link: &&String| matches!(self.asked.get(*link), Some(Asked::Answered { .. }));
        let is_left_alone = |link: &&String| match self.asked.get(*link) {
            Some(Asked::Failed { until: then }) => !until(Some(*then)).is_zero(),
            _ => false,
        };
        // The one that knows this client, and the others only after it.
        let first = tier.iter().filter(has_answered);
        let rest = tier
            .iter()
            .filter(|link| !has_answered(link) && !is_left_alone(link));
        let links: Vec<String> = first.chain(rest).cloned().collect();
        let Round { answer, errors } = self.ask(&links, progress, limit).await;
        match answer {
            Some((link, reply)) => Ok(self.take(&link, reply, progress, true)),
            None => {
                if self.failures > 0
                    && let Some(due) = self.due
                {
                    self.forgive(due);
                }
                Err(Error::AllFailed(errors))
            }
        }
    }

    /// Announces to these, one after the other, until one answers.
    async fn ask(&mut self, links: &[String], progress: Progress, limit: Duration) -> Round {
        let mut turns = Turns::new(links.len(), &self.options, limit);
        let (mut answer, mut errors) = (None, Vec::new());
        for link in links {
            let Some(turn) = turns.next() else {
                errors.push(no_answer(link, Error::NotAsked));
                continue;
            };
            let announce = self.announce_for(link, progress);
            match in_time(turn, self.announce_to(link, &announce)).await {
                Ok(reply) => {
                    answer = Some((link.clone(), reply));
                    break;
                }
                Err(error) => {
                    let until = Instant::now() + LAST_RETRY;
                    self.asked.insert(link.clone(), Asked::Failed { until });
                    errors.push(no_answer(link, error));
                }
            }
        }
        Round { answer, errors }
    }

    /// Notes what a tracker has answered. `is_extra` if it was asked beside
    /// the one in use.
    fn take(&mut self, link: &str, reply: Reply, progress: Progress, is_extra: bool) -> Announced {
        let now = Instant::now();
        let more_from = now + reply.min_interval.unwrap_or(reply.interval);
        let is_udp = || Link::parse(link).is_some_and(|link| link.is_udp());
        let earliest = match reply.min_interval {
            None if !is_extra && !is_udp() => now + MIN_INTERVAL,
            _ => more_from,
        };
        let asked = Asked::Answered {
            earliest,
            more_from,
            due: now + reply.interval,
        };
        self.asked.insert(link.to_owned(), asked);
        self.tiers.answered(link);
        let known = self.known.entry(link.to_owned()).or_default();
        known.unfinished = progress.left > 0;
        // One that gives no new id still knows the old one.
        if reply.tracker_id.is_some() {
            known.tracker_id.clone_from(&reply.tracker_id);
        }
        let tracker = TrackerName::of(link);
        Announced { tracker, reply }
    }

    /// Tells every tracker that has answered that this client leaves, all at
    /// the same time and within `limit`. If none has, nothing is sent.
    ///
    /// Afterwards everything is forgotten, and an announce starts anew. The
    /// error names the trackers that did not confirm; they will notice by
    /// themselves that no more announces come.
    pub async fn stop(&mut self, progress: Progress, limit: Duration) -> Result<(), Error> {
        let limit = limit.min(MAX_LIMIT);
        let this = &*self;
        let mut goodbyes: Vec<Boxed<'_, Option<(TrackerName, Error)>>> = Vec::new();
        for link in this
            .tiers
            .iter()
            .filter(|link| this.known.contains_key(*link))
        {
            let mut announce = this.announce_for(link, progress);
            announce.event = Event::Stopped;
            announce.num_want = Some(0);
            goodbyes.push(Box::pin(async move {
                let result = in_time(limit, this.announce_to(link, &announce)).await;
                result.err().map(|error| no_answer(link, error))
            }));
        }
        let errors: Vec<_> = all(goodbyes).await.into_iter().flatten().collect();

        self.known.clear();
        self.current = None;
        self.due = None;
        self.asked.clear();
        self.failures = 0;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Error::AllFailed(errors))
        }
    }

    /// Asks for the counts of 1 to [`MAX_SCRAPE_HASHES`] torrents, of the
    /// first tracker that answers. Torrents it does not know may be missing
    /// from the result. This is no announce and changes nothing.
    pub async fn scrape(
        &self,
        info_hashes: &[InfoHash],
        limit: Duration,
    ) -> Result<Vec<(InfoHash, Swarm)>, Error> {
        if self.tiers.is_empty() {
            return Err(Error::NoTrackers);
        }
        if !(1..=MAX_SCRAPE_HASHES).contains(&info_hashes.len()) {
            return Err(Error::HashCount(info_hashes.len()));
        }
        let mut turns = Turns::new(self.tiers.len(), &self.options, limit);
        let mut errors = Vec::new();
        for link in self.tiers.iter() {
            let Some(turn) = turns.next() else {
                errors.push(no_answer(link, Error::NotAsked));
                continue;
            };
            match in_time(turn, self.scrape_from(link, info_hashes)).await {
                Ok(swarms) => return Ok(swarms),
                Err(error) => errors.push(no_answer(link, error)),
            }
        }
        Err(Error::AllFailed(errors))
    }

    /// Whether the current tracker still takes a finished download for an
    /// unfinished one.
    fn completion_is_news(&self, progress: Progress) -> bool {
        let current = self.current.as_ref();
        current.is_some_and(|link| self.is_completion_for(link, progress))
    }

    /// The same for the tracker behind `link`.
    fn is_completion_for(&self, link: &str, progress: Progress) -> bool {
        progress.left == 0 && self.known.get(link).is_some_and(|known| known.unfinished)
    }

    /// What the tracker behind `link` is to be told now.
    fn announce_for(&self, link: &str, progress: Progress) -> Announce {
        let known = self.known.get(link);
        let mut announce = Announce::new(self.info_hash, self.peer_id, self.port);
        announce.uploaded = progress.uploaded;
        announce.downloaded = progress.downloaded;
        announce.left = progress.left;
        announce.key = self.key;
        announce.num_want = self.options.num_want;
        announce.tracker_id = known.and_then(|known| known.tracker_id.clone());
        announce.event = match known {
            None => Event::Started,
            Some(known) if known.unfinished && progress.left == 0 => Event::Completed,
            Some(_) => Event::None,
        };
        announce
    }

    async fn announce_to(&self, link: &str, announce: &Announce) -> Result<Reply, Error> {
        let wording = |text: &[u8]| discreet(text, link);
        match Way::of(link)? {
            Way::Http => {
                let link = super::http::announce_url(link, announce)?;
                let body = http::get(&self.net, &link, &wording).await?;
                super::http::read_announce_worded(&body, &wording)
            }
            Way::Udp(host, port) => {
                let url_data = UrlData::of_link(link);
                let request = |connection_id, transaction_id| Request::Announce {
                    connection_id,
                    transaction_id,
                    announce: announce.clone(),
                    url_data: url_data.clone(),
                };
                let response = self.udp.ask(host, port, &request, &wording).await?;
                response.into_reply()
            }
        }
    }

    async fn scrape_from(
        &self,
        link: &str,
        info_hashes: &[InfoHash],
    ) -> Result<Vec<(InfoHash, Swarm)>, Error> {
        let wording = |text: &[u8]| discreet(text, link);
        match Way::of(link)? {
            Way::Http => {
                let link = super::http::scrape_url(link, info_hashes)?;
                let body = http::get(&self.net, &link, &wording).await?;
                let mut swarms = super::http::read_scrape_worded(&body, &wording)?;
                swarms.retain(|(info_hash, _)| info_hashes.contains(info_hash));
                Ok(swarms)
            }
            Way::Udp(host, port) => {
                let request = |connection_id, transaction_id| Request::Scrape {
                    connection_id,
                    transaction_id,
                    info_hashes: info_hashes.to_vec(),
                };
                match self.udp.ask(host, port, &request, &wording).await? {
                    Response::Scrape { swarms, .. } => {
                        Ok(info_hashes.iter().copied().zip(swarms).collect())
                    }
                    other => Err(other.unexpected()),
                }
            }
        }
    }
}

impl fmt::Debug for Announcer {
    /// Trackers appear by name only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known: Vec<_> = self
            .known
            .keys()
            .map(|link| TrackerName::of(link))
            .collect();
        f.debug_struct("Announcer")
            .field("info_hash", &self.info_hash)
            .field("tiers", &self.tiers)
            .field("known", &known)
            .field("due_in", &self.due_in())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// What came of asking several trackers.
struct Round {
    /// The link of the one that answered, and what it said.
    answer: Option<(String, Reply)>,
    errors: Vec<(TrackerName, Error)>,
}

/// How to reach a tracker.
enum Way<'a> {
    Http,
    /// Host and port.
    Udp(&'a str, u16),
}

impl<'a> Way<'a> {
    fn of(link: &'a str) -> Result<Self, Error> {
        let way = Link::parse(link).and_then(|link| {
            if link.is_http() {
                Some(Self::Http)
            } else if link.is_udp() {
                link.host_and_port()
                    .map(|(host, port)| Self::Udp(host, port))
            } else {
                None
            }
        });
        way.ok_or_else(|| Error::UnsupportedLink(TrackerName::of(link)))
    }
}

/// Shares the time of one round among the trackers that are left to ask.
struct Turns {
    deadline: Instant,
    longest: Duration,
    left: usize,
}

impl Turns {
    fn new(trackers: usize, options: &AnnouncerOptions, limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit.min(MAX_LIMIT),
            longest: options.tracker_limit,
            left: trackers,
        }
    }

    /// The time the next tracker gets. `None` when too little is left.
    fn next(&mut self) -> Option<Duration> {
        let time = until(Some(self.deadline));
        let share = time / u32::try_from(self.left.max(1)).unwrap_or(u32::MAX);
        self.left = self.left.saturating_sub(1);
        // An equal share is the whole for the last one, and at most half for
        // the others.
        let turn = share.max(FAIR_TURN.min(time / 2));
        (time >= LEAST_TURN).then(|| turn.min(self.longest))
    }
}

fn until(time: Option<Instant>) -> Duration {
    time.map_or(Duration::ZERO, |time| {
        time.saturating_duration_since(Instant::now())
    })
}

async fn in_time<T>(
    limit: Duration,
    answer: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    timeout(limit, answer).await.unwrap_or(Err(Error::TimedOut))
}

/// Logs that a tracker gave no answer and names it for the error of the
/// whole round.
fn no_answer(link: &str, error: Error) -> (TrackerName, Error) {
    let tracker = TrackerName::of(link);
    debug!(%tracker, %error, "no answer from a tracker");
    (tracker, error)
}

/// A tracker's own words, fit to be shown and without what they repeat of its
/// link. They are shortened last: a key that is cut in two is not found.
fn discreet(text: &[u8], link: &str) -> String {
    message(&without_secrets(text, link))
}

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Runs all of them at the same time, in this task, and gives their results
/// in order.
async fn all<T>(mut futures: Vec<Boxed<'_, T>>) -> Vec<T> {
    let mut results: Vec<Option<T>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        let mut waiting = false;
        for (future, result) in futures.iter_mut().zip(&mut results) {
            if result.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(value) => *result = Some(value),
                    Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The turns of `count` trackers that all use up theirs, in
    /// milliseconds.
    async fn turns(count: usize, limit: Duration) -> Vec<u128> {
        let mut turns = Turns::new(count, &AnnouncerOptions::default(), limit);
        let mut found = Vec::new();
        for _ in 0..count {
            let Some(turn) = turns.next() else { break };
            found.push(turn.as_millis());
            turns.deadline -= turn;
        }
        found
    }

    #[tokio::test]
    async fn time_is_shared_so_that_the_next_one_gets_a_part() {
        // The clock runs on during the test, so the numbers are a bit lower.
        for (count, limit, expected) in [
            (1, 4, &[4_000][..]),
            (2, 4, &[2_000, 2_000]),
            (3, 4, &[2_000, 1_000, 1_000]),
            (2, 8, &[4_000, 4_000]),
            (3, 12, &[5_000, 3_500, 3_500]),
            (2, 60, &[30_000, 30_000]),
            // No tracker gets more than its limit.
            (2, 600, &[45_000, 45_000]),
        ] {
            let found = turns(count, Duration::from_secs(limit)).await;
            assert_eq!(found.len(), expected.len(), "{found:?}");
            for (found, expected) in found.iter().zip(expected) {
                assert!((expected - 500..=*expected).contains(found), "{found}");
            }
        }
        // Many trackers and little time: the first ones get enough of it to
        // answer, and the last ones are left out.
        let found = turns(100, Duration::from_secs(5)).await;
        assert!((4..10).contains(&found.len()), "{found:?}");
        assert!(turns(2, Duration::ZERO).await.is_empty());
    }
}
