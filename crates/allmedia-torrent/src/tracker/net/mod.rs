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

/// The longest wait after no tracker answered.
const LAST_RETRY: Duration = Duration::from_secs(30 * 60);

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
    /// Before this the current tracker wants to hear of events only.
    earliest: Option<Instant>,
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
            earliest: None,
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
        until(self.earliest)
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
    /// yet, nothing is sent and the error is [`Error::TooSoon`].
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

        let mut turns = Turns::new(&self.tiers, &self.options, limit);
        let mut errors = Vec::new();
        let mut answer = None;
        for link in self.tiers.iter() {
            let Some(turn) = turns.next() else {
                errors.push(no_answer(link, Error::NotAsked));
                continue;
            };
            let announce = self.announce_for(link, progress);
            match in_time(turn, self.announce_to(link, &announce)).await {
                Ok(reply) => {
                    answer = Some((link.to_owned(), reply));
                    break;
                }
                Err(error) => errors.push(no_answer(link, error)),
            }
        }

        let now = Instant::now();
        let Some((link, reply)) = answer else {
            let pause = FIRST_RETRY.saturating_mul(1 << self.failures.min(10));
            self.failures = self.failures.saturating_add(1);
            self.due = Some(now + pause.min(LAST_RETRY));
            // Whoever set this does not answer any more.
            self.earliest = None;
            return Err(Error::AllFailed(errors));
        };
        self.failures = 0;
        self.due = Some(now + reply.interval);
        let least = match reply.min_interval {
            Some(least) => least,
            None if Link::parse(&link).is_some_and(|link| link.is_udp()) => reply.interval,
            None => MIN_INTERVAL,
        };
        self.earliest = Some(now + least);
        self.tiers.answered(&link);
        let known = self.known.entry(link.clone()).or_default();
        known.unfinished = progress.left > 0;
        // One that gives no new id still knows the old one.
        if reply.tracker_id.is_some() {
            known.tracker_id.clone_from(&reply.tracker_id);
        }
        let tracker = TrackerName::of(&link);
        self.current = Some(link);
        Ok(Announced { tracker, reply })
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
        self.earliest = None;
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
        let mut turns = Turns::new(&self.tiers, &self.options, limit);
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
        let known = self.current.as_ref().and_then(|link| self.known.get(link));
        progress.left == 0 && known.is_some_and(|known| known.unfinished)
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
    fn new(tiers: &Tiers, options: &AnnouncerOptions, limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit.min(MAX_LIMIT),
            longest: options.tracker_limit,
            left: tiers.len(),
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
        let links = (0..count).map(|number| format!("udp://t{number}.example:80"));
        let tiers = Tiers::new([links], |_| 0);
        let mut turns = Turns::new(&tiers, &AnnouncerOptions::default(), limit);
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
