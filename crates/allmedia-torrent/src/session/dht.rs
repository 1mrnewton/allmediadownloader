//! The task that looks for the peers of a torrent in the DHT.
//!
//! The node is one for the whole session. Each public torrent has a task
//! that looks there at its start, then at a regular interval, and as soon as
//! the torrent has nobody to talk to. Each search also says that we are a
//! peer, which nodes remember for half an hour.
//!
//! While a torrent stays without peers the pauses between its searches grow
//! from [`Timing::dht_retry`] to [`Timing::dht_search`]: one that nobody has
//! would otherwise keep the network busy for ever. So would one whose peers
//! are all gone while the DHT still names them. That is why only a peer that
//! was there makes the pauses short again, and not an address.
//!
//! [`Timing::dht_retry`]: super::Timing::dht_retry
//! [`Timing::dht_search`]: super::Timing::dht_search

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use super::Timing;
use super::trackers::{TrackerState, Wish};
use crate::InfoHash;
use crate::dht::{Dht, Stopped};

/// News of a search.
#[derive(Debug)]
pub(super) enum Report {
    /// Somebody has the torrent, or so it is said.
    Peer(SocketAddr),
    /// The search has ended. So many nodes have answered, and the next search
    /// comes after this time.
    Ended { answers: usize, next: Duration },
    /// The torrent is alone, so the next search comes after this time
    /// already.
    Sooner { next: Duration },
}

/// Searches as long as there is somebody who wants it. Nodes cannot be told
/// that we have left; they forget it by themselves.
pub(super) async fn run(
    dht: Dht,
    info_hash: InfoHash,
    port: NonZeroU16,
    mut wishes: watch::Receiver<Wish>,
    reports: mpsc::Sender<Report>,
    timing: Timing,
) {
    // Each start is a new one.
    while wishes.wait_for(|wish| wish.active).await.is_ok() {
        tokio::select! {
            // It ends when the node or the owner of the torrent is gone.
            _ = search(&dht, info_hash, port, wishes.clone(), &reports, timing) => return,
            _ = wishes.wait_for(|wish| !wish.active) => {}
        }
    }
}

async fn search(
    dht: &Dht,
    info_hash: InfoHash,
    port: NonZeroU16,
    mut wishes: watch::Receiver<Wish>,
    reports: &mpsc::Sender<Report>,
    timing: Timing,
) -> Result<(), Stopped> {
    let mut pauses = Pauses::new(timing);
    loop {
        let mut search = dht.announce(info_hash, port).await?;
        while let Some(peer) = search.next().await {
            let sent = reports.send(Report::Peer(peer)).await;
            sent.map_err(|_| Stopped)?;
        }
        let answers = search.finish().await?.answers;
        let ended = Instant::now();
        let last = ended + timing.dht_search;
        let wish = *wishes.borrow_and_update();
        let mut due = last;
        if answers == 0 || wish.lonely {
            // If it is the nodes that are gone, it does not help that there
            // are peers.
            due = ended + pauses.next(wish.met.filter(|_| wish.lonely));
        }
        let next = due - ended;
        let report = Report::Ended { answers, next };
        reports.send(report).await.map_err(|_| Stopped)?;
        if due == last {
            tokio::select! {
                () = sleep_until(last) => {}
                lonely = async { wishes.wait_for(|wish| wish.lonely).await.map(|wish| *wish) } => {
                    // Not sooner than that, however often peers come and go.
                    let met = lonely.map_err(|_| Stopped)?.met;
                    due = last.min(ended + pauses.next(met));
                    let next = due.saturating_duration_since(Instant::now());
                    let sooner = reports.send(Report::Sooner { next }).await;
                    sooner.map_err(|_| Stopped)?;
                }
            }
        }
        sleep_until(due).await;
    }
}

/// The pauses between the searches for a torrent that is alone.
///
/// Addresses that a search gives are no reason to search again soon: often
/// nobody is there any more. So the pauses only begin anew when there was a
/// peer.
#[derive(Debug)]
struct Pauses {
    timing: Timing,
    next: Duration,
    /// When the last one was asked for.
    since: Instant,
}

impl Pauses {
    fn new(timing: Timing) -> Self {
        Self {
            timing,
            next: timing.dht_retry,
            since: Instant::now(),
        }
    }

    /// The time from the end of a search to the next one. `met` is when there
    /// was last a peer that could help.
    fn next(&mut self, met: Option<Instant>) -> Duration {
        if met.is_some_and(|met| met >= self.since) {
            self.next = self.timing.dht_retry;
        }
        self.since = Instant::now();
        let pause = self.next.min(self.timing.dht_search);
        self.next = pause * 2;
        pause
    }
}

/// What the details of a torrent show of the DHT.
#[derive(Debug, Default)]
pub(super) struct Line {
    /// Peers found by the search that is under way.
    found: usize,
    last: Option<(TrackerState, Instant)>,
}

impl Line {
    pub(super) fn note(&mut self, report: &Report) {
        match report {
            Report::Peer(_) => {
                self.found += 1;
                if self.last.is_none() {
                    // The first search takes a while.
                    self.set(self.found, Duration::ZERO);
                }
            }
            Report::Ended { answers: 0, next } => {
                self.found = 0;
                let state = TrackerState::Failed {
                    reason: "no node of the DHT has answered".to_owned(),
                    is_refusal: false,
                    next: *next,
                };
                self.last = Some((state, Instant::now() + *next));
            }
            Report::Ended { next, .. } => {
                let found = std::mem::take(&mut self.found);
                self.set(found, *next);
            }
            Report::Sooner { next } => {
                if let Some((_, due)) = &mut self.last {
                    *due = Instant::now() + *next;
                }
            }
        }
    }

    fn set(&mut self, peers: usize, next: Duration) {
        let state = TrackerState::Working {
            peers,
            seeds: None,
            downloading: None,
            warning: None,
            next,
        };
        self.last = Some((state, Instant::now() + next));
    }

    pub(super) fn state(&self) -> TrackerState {
        let Some((state, due)) = &self.last else {
            return TrackerState::Waiting;
        };
        state.with_next(due.saturating_duration_since(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pauses_grow_until_there_was_a_peer() {
        let mut pauses = Pauses::new(Timing {
            dht_retry: Duration::from_secs(10),
            dht_search: Duration::from_secs(60),
            ..Timing::default()
        });
        let before = pauses.since.checked_sub(Duration::from_secs(1));
        let mut next = |met| pauses.next(met).as_secs();
        assert_eq!([None; 5].map(&mut next), [10, 20, 40, 60, 60]);
        // That was long ago.
        assert_eq!(next(before), 60);
        let now = Some(Instant::now());
        assert_eq!(next(now), 10);
        // One is not a reason twice.
        std::thread::sleep(Duration::from_millis(1));
        assert_eq!([None; 2].map(&mut next), [20, 40]);
        assert_eq!(next(now), 60);
    }

    #[test]
    fn the_line_says_how_many_the_last_search_has_found() {
        let peer = || Report::Peer("10.0.0.1:1".parse().unwrap());
        let found = |line: &Line| match line.state() {
            TrackerState::Working { peers, .. } => Some(peers),
            _ => None,
        };
        let next = Duration::from_secs(60);
        let mut line = Line::default();
        assert_eq!(line.state(), TrackerState::Waiting);
        line.note(&peer());
        assert_eq!(found(&line), Some(1));
        line.note(&peer());
        line.note(&Report::Ended { answers: 5, next });
        assert_eq!(found(&line), Some(2));
        // The next one is under way.
        line.note(&peer());
        assert_eq!(found(&line), Some(2));
        line.note(&Report::Ended { answers: 5, next });
        assert_eq!(found(&line), Some(1));
        let sooner = Duration::from_secs(5);
        line.note(&Report::Sooner { next: sooner });
        assert_eq!(found(&line), Some(1));
        let state = line.state();
        assert!(matches!(state, TrackerState::Working { next, .. } if next <= sooner));
        line.note(&Report::Ended { answers: 0, next });
        let state = line.state();
        assert!(matches!(state, TrackerState::Failed { next, .. } if next > Duration::ZERO));
    }
}
