//! The task that talks to the trackers of a torrent.

use std::collections::BTreeMap;
use std::fmt;
use std::pin::pin;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, timeout};
use tracing::debug;

use super::Timing;
use crate::tracker::{Announced, Announcer, Error, LAST_RETRY, Progress, Tiers, TrackerName};

/// How long one round through all trackers may take.
const ROUND: Duration = Duration::from_secs(120);

/// What the owner of the torrent wants the trackers to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Wish {
    /// The torrent is running. If not, trackers are told that we left.
    pub(super) active: bool,
    /// More peers are needed than there are.
    pub(super) hungry: bool,
    /// Peers are needed, and there is nobody at all.
    pub(super) lonely: bool,
    /// Only one tracker may be used at a time (BEP 27).
    pub(super) is_private: bool,
    /// When there was last a peer that could help.
    pub(super) met: Option<Instant>,
    /// What was sent and received since the torrent was added, and what is
    /// missing.
    pub(super) progress: Progress,
}

impl Wish {
    /// True if the task has to hear of `new` at once. The counters and the
    /// time alone can wait for the next announce.
    pub(super) fn is_news(&self, new: &Self) -> bool {
        self.active != new.active
            || self.hungry != new.hungry
            || self.lonely != new.lonely
            || self.is_private != new.is_private
            || (self.progress.left == 0) != (new.progress.left == 0)
    }
}

/// What came of a round.
#[derive(Debug)]
pub(super) struct Report {
    pub(super) result: Result<Announced, Error>,
    /// How long until the next one.
    pub(super) next: Duration,
}

/// Announces as long as there is somebody who wants it. When `wishes` is
/// gone, or says that the torrent is not active, trackers get the time for a
/// goodbye to hear that we have left.
pub(super) async fn run(
    mut announcer: Announcer,
    mut wishes: watch::Receiver<Wish>,
    reports: mpsc::Sender<Report>,
    timing: Timing,
) {
    let goodbye = timing.goodbye;
    loop {
        // An error means that nobody is left to make a wish.
        if wishes.wait_for(|wish| wish.active).await.is_err() {
            return;
        }
        // Trackers count from `started` on.
        let start = wishes.borrow().progress;
        let has_answer = announce(&mut announcer, &mut wishes, &reports, start, timing).await;
        let end = Instant::now() + goodbye * 3 / 4;
        let progress = since(wishes.borrow().progress, start);
        if has_answer && progress.left == 0 {
            // A download that ends as soon as it is complete is one all the
            // same. If the tracker has heard of it, nothing is sent.
            let _ = announcer.announce(progress, goodbye / 4).await;
        }
        let rest = end.saturating_duration_since(Instant::now());
        // Also if none has answered: the next start is a new one.
        if let Err(error) = announcer.stop(progress, rest).await {
            debug!(%error, "a tracker did not hear that we left");
        }
    }
}

/// Announces until the torrent is no longer active. True if a tracker has
/// answered.
async fn announce(
    announcer: &mut Announcer,
    wishes: &mut watch::Receiver<Wish>,
    reports: &mpsc::Sender<Report>,
    start: Progress,
    timing: Timing,
) -> bool {
    let mut has_answer = false;
    let mut knows_complete = false;
    // Before this nobody else is asked for more peers than the first tracker
    // has named.
    let mut more_from = Instant::now();
    loop {
        let wish = *wishes.borrow_and_update();
        if !wish.active {
            return has_answer;
        }
        let is_complete = wish.progress.left == 0;
        // After a failure the pause has to grow, whoever is hungry.
        let is_served = announcer.is_served();
        let wait = if wish.hungry && is_served {
            announcer.due_in().min(announcer.allowed_in())
        } else {
            announcer.due_in()
        };
        // If it is time for both, the first one goes first.
        let more = match announcer.has_answer() && !wish.is_private {
            true => announcer.more_in(wish.hungry),
            false => None,
        };
        let pause = more_from.saturating_duration_since(Instant::now());
        let more = more.map(|more| more.max(pause));
        let completed = is_complete && !knows_complete;
        let is_due = wait.is_zero() || completed;
        let wait = more.map_or(wait, |more| more.min(wait));
        if !wait.is_zero() && !is_due {
            tokio::select! {
                () = sleep(wait) => {}
                changed = wishes.changed() => {
                    if changed.is_err() {
                        return has_answer;
                    }
                }
            }
            continue;
        }
        let result = {
            let progress = since(wish.progress, start);
            let mut asked = pin!(async {
                match is_due {
                    true => announcer.announce(progress, ROUND).await,
                    false => announcer.announce_more(progress, wish.hungry, ROUND).await,
                }
            });
            tokio::select! {
                result = &mut asked => result,
                // A tracker that has heard of us but could not say so would
                // never hear that we have left.
                () = inactive(wishes) => match timeout(timing.goodbye / 4, asked).await {
                    Ok(result) => result,
                    Err(_) => return has_answer,
                },
            }
        };
        if matches!(result, Err(Error::TooSoon(_))) {
            // It was complete from the start, or the tracker knows already.
            knows_complete = is_complete;
            continue;
        }
        knows_complete |= is_due && is_complete;
        has_answer |= result.is_ok();
        more_from = Instant::now() + timing.next_tier;
        let next = match (&result, is_due) {
            (_, true) => announcer.due_in(),
            (Ok(announced), false) => announced.reply.interval,
            (Err(_), false) if announcer.is_served() => LAST_RETRY,
            (Err(_), false) => announcer.due_in(),
        };
        if reports.send(Report { result, next }).await.is_err() {
            return has_answer;
        }
    }
}

/// Waits until the torrent is no longer active, or gone.
async fn inactive(wishes: &mut watch::Receiver<Wish>) {
    let _ = wishes.wait_for(|wish| !wish.active).await;
}

/// The counters since a moment.
fn since(now: Progress, start: Progress) -> Progress {
    Progress {
        uploaded: now.uploaded.saturating_sub(start.uploaded),
        downloaded: now.downloaded.saturating_sub(start.downloaded),
        left: now.left,
    }
}

/// Somebody who is asked for peers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PeerFinder {
    /// A tracker, by its scheme and host. The rest of the link can hold a
    /// key.
    Tracker(TrackerName),
    /// The distributed hash table.
    Dht,
}

impl fmt::Display for PeerFinder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tracker(name) => name.fmt(f),
            Self::Dht => f.write_str("DHT"),
        }
    }
}

/// A tracker or the DHT, as the details of a torrent show it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackerInfo {
    /// Who it is.
    pub name: PeerFinder,
    /// How it is going.
    pub state: TrackerState,
}

/// What a tracker or the DHT did when it was asked last.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackerState {
    /// It has not been asked. That is so for all behind the first one that
    /// answers, as long as that names enough peers.
    Waiting,
    /// It answered.
    Working {
        /// How many peers it named.
        peers: usize,
        /// How many peers it knows that have everything.
        seeds: Option<u32>,
        /// How many peers it knows that are downloading.
        downloading: Option<u32>,
        /// What it wants the user to know.
        warning: Option<String>,
        /// How long until it is asked again.
        next: Duration,
    },
    /// It gave no answer, or refused.
    Failed {
        /// Why.
        reason: String,
        /// It did answer, and does not serve this torrent or this client. The
        /// others gave no answer that could be used.
        is_refusal: bool,
        /// How long until the trackers are asked again.
        next: Duration,
    },
}

impl TrackerState {
    /// The same with another time until the next round.
    pub(super) fn with_next(&self, until: Duration) -> Self {
        let mut state = self.clone();
        if let Self::Working { next, .. } | Self::Failed { next, .. } = &mut state {
            *next = until;
        }
        state
    }
}

/// What is known about the trackers of a torrent.
#[derive(Debug, Default)]
pub(super) struct TrackerList {
    names: Vec<TrackerName>,
    states: BTreeMap<usize, (TrackerState, Instant)>,
}

impl TrackerList {
    pub(super) fn new(tiers: &Tiers) -> Self {
        let mut names: Vec<TrackerName> = Vec::new();
        for link in tiers.iter() {
            let name = TrackerName::of(link);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Self {
            names,
            states: BTreeMap::new(),
        }
    }

    pub(super) fn note(&mut self, report: &Report) {
        let due = Instant::now() + report.next;
        let mut set = |name: &TrackerName, state| {
            if let Some(at) = self.names.iter().position(|known| known == name) {
                self.states.insert(at, (state, due));
            }
        };
        match &report.result {
            Ok(announced) => {
                let reply = &announced.reply;
                let state = TrackerState::Working {
                    peers: reply.peers.len(),
                    seeds: reply.complete,
                    downloading: reply.incomplete,
                    warning: reply.warning.clone(),
                    next: report.next,
                };
                set(&announced.tracker, state);
            }
            Err(Error::AllFailed(errors)) => {
                for (name, error) in errors {
                    let state = TrackerState::Failed {
                        reason: error.to_string(),
                        is_refusal: matches!(error, Error::Failure(_)),
                        next: report.next,
                    };
                    set(name, state);
                }
            }
            Err(error) => {
                for name in &self.names.clone() {
                    let state = TrackerState::Failed {
                        reason: error.to_string(),
                        is_refusal: matches!(error, Error::Failure(_)),
                        next: report.next,
                    };
                    set(name, state);
                }
            }
        }
    }

    /// All of them, in the order of the torrent, with the times as of now.
    pub(super) fn list(&self) -> Vec<TrackerInfo> {
        let info = |(at, name): (usize, &TrackerName)| {
            let known = self.states.get(&at);
            let state = known.map_or(TrackerState::Waiting, |(state, due)| {
                state.with_next(due.saturating_duration_since(Instant::now()))
            });
            TrackerInfo {
                name: PeerFinder::Tracker(name.clone()),
                state,
            }
        };
        self.names.iter().enumerate().map(info).collect()
    }
}
