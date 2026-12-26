//! The task that talks to the trackers of a torrent.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep};
use tracing::debug;

use crate::tracker::{Announced, Announcer, Error, Progress, Tiers, TrackerName};

/// How long one round through all trackers may take.
const ROUND: Duration = Duration::from_secs(120);

/// What the owner of the torrent wants the trackers to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Wish {
    /// The torrent is running. If not, trackers are told that we left.
    pub(super) active: bool,
    /// More peers are needed than there are.
    pub(super) hungry: bool,
    /// What was sent and received since the torrent was added, and what is
    /// missing.
    pub(super) progress: Progress,
}

impl Wish {
    /// True if the task has to hear of `new` at once. The counters alone can
    /// wait for the next announce.
    pub(super) fn is_news(&self, new: &Self) -> bool {
        self.active != new.active
            || self.hungry != new.hungry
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
/// gone, or says that the torrent is not active, trackers get `goodbye` to
/// hear that we have left.
pub(super) async fn run(
    mut announcer: Announcer,
    mut wishes: watch::Receiver<Wish>,
    reports: mpsc::Sender<Report>,
    goodbye: Duration,
) {
    loop {
        // An error means that nobody is left to make a wish.
        if wishes.wait_for(|wish| wish.active).await.is_err() {
            return;
        }
        // Trackers count from `started` on.
        let start = wishes.borrow().progress;
        announce(&mut announcer, &mut wishes, &reports, start).await;
        let left = since(wishes.borrow().progress, start);
        if let Err(error) = announcer.stop(left, goodbye).await {
            debug!(%error, "a tracker did not hear that we left");
        }
    }
}

/// Announces until the torrent is no longer active.
async fn announce(
    announcer: &mut Announcer,
    wishes: &mut watch::Receiver<Wish>,
    reports: &mpsc::Sender<Report>,
    start: Progress,
) {
    let mut knows_complete = false;
    let mut has_failed = false;
    loop {
        let wish = *wishes.borrow_and_update();
        if !wish.active {
            return;
        }
        let is_complete = wish.progress.left == 0;
        // After a failure the pause has to grow, whoever is hungry.
        let wait = if wish.hungry && !has_failed {
            announcer.due_in().min(announcer.allowed_in())
        } else {
            announcer.due_in()
        };
        let completed = is_complete && !knows_complete;
        if !wait.is_zero() && !completed {
            tokio::select! {
                () = sleep(wait) => {}
                changed = wishes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            continue;
        }
        knows_complete = is_complete;
        let progress = since(wish.progress, start);
        let result = tokio::select! {
            result = announcer.announce(progress, ROUND) => result,
            () = inactive(wishes) => return,
        };
        if matches!(result, Err(Error::TooSoon(_))) {
            // It was complete from the start, or the tracker knows already.
            continue;
        }
        has_failed = result.is_err();
        let next = announcer.due_in();
        if reports.send(Report { result, next }).await.is_err() {
            return;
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

/// A tracker, as the details of a torrent show it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackerInfo {
    /// Its scheme and host. The rest of the link can hold a key.
    pub name: TrackerName,
    /// How it is going.
    pub state: TrackerState,
}

/// What a tracker did when it was asked last.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackerState {
    /// It has not been asked. That is so for all behind the first one that
    /// answers.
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
        /// How long until the trackers are asked again.
        next: Duration,
    },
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
                        next: report.next,
                    };
                    set(name, state);
                }
            }
            Err(error) => {
                for name in &self.names.clone() {
                    let state = TrackerState::Failed {
                        reason: error.to_string(),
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
            let mut state = TrackerState::Waiting;
            if let Some((known, due)) = self.states.get(&at) {
                state = known.clone();
                if let TrackerState::Working { next, .. } | TrackerState::Failed { next, .. } =
                    &mut state
                {
                    *next = due.saturating_duration_since(Instant::now());
                }
            }
            TrackerInfo {
                name: name.clone(),
                state,
            }
        };
        self.names.iter().enumerate().map(info).collect()
    }
}
