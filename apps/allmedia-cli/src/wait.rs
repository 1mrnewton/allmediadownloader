//! What the user is told while nothing seems to happen.
//!
//! The core says what a download is doing; only the time that has passed is
//! measured here.

use std::time::{Duration, Instant};

use allmedia_core::JobProgress;

use crate::ui::{Screen, waited};

const LOOKING: &str = "Looking at the link…";

/// Up to here a wait is nothing to talk about.
const PATIENCE: Duration = Duration::from_secs(10);

/// The time until it is known what is behind the link. A server may take its
/// time over that, or never answer.
#[derive(Debug)]
pub(crate) struct Look {
    since: Instant,
    /// How long the wait has to be to be told next.
    next: Duration,
}

impl Look {
    /// Says at once that there is something going on.
    pub(crate) fn start(screen: &mut Screen) -> Self {
        screen.passing(LOOKING);
        Self {
            since: Instant::now(),
            next: PATIENCE,
        }
    }

    /// Comes back when there is more to [`tell`](Self::tell).
    pub(crate) async fn goes_on(&self) {
        tokio::time::sleep_until((self.since + self.next).into()).await;
    }

    pub(crate) fn tell(&mut self, screen: &mut Screen) {
        let time = self.since.elapsed();
        screen.passing(format!("{LOOKING} still waiting after {}", waited(time)));
        self.next = if screen.is_live() {
            time + Duration::from_secs(1)
        } else {
            // Lines add up.
            time * 2
        };
    }

    /// Waits for `answer`, and tells how long that takes.
    pub(crate) async fn wait_for<T>(
        &mut self,
        screen: &mut Screen,
        answer: impl Future<Output = T>,
    ) -> T {
        let mut answer = std::pin::pin!(answer);
        loop {
            tokio::select! {
                answer = &mut answer => return answer,
                () = self.goes_on() => self.tell(screen),
            }
        }
    }
}

/// The core calls it a stall, with a speed of 0, when nothing was written for
/// this long. The speed is 0 at the start of a download too.
const STALL: Duration = Duration::from_secs(5);

/// A download writes 16 KiB at a time. Under a speed limit below this, the
/// pause between two writes can pass for a stall.
const CLEAR_LIMIT: u64 = 8 * 1024;

/// Whether a download that is running gets any data.
#[derive(Debug)]
pub(crate) struct Flow {
    /// How much there was at the last look, and since when.
    last: Option<(u64, Instant)>,
    has_moved: bool,
    is_clear: bool,
}

impl Flow {
    /// `limit` in bytes per second, 0 for none.
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            last: None,
            has_moved: false,
            is_clear: limit == 0 || limit >= CLEAR_LIMIT,
        }
    }

    /// What to say in place of the speed when nothing arrives any more.
    pub(crate) fn silence(&mut self, p: &JobProgress, now: Instant) -> Option<String> {
        let since = match self.last {
            Some((downloaded, since)) if downloaded == p.downloaded => since,
            last => {
                self.has_moved |= last.is_some();
                self.last = Some((p.downloaded, now));
                now
            }
        };
        let time = now.duration_since(since);
        let patience = if self.has_moved { STALL } else { PATIENCE };
        if p.speed > 0 || time < patience || !self.is_clear {
            return None;
        }
        let time = waited(time);
        Some(if self.has_moved {
            format!("server stopped sending {time} ago, still trying")
        } else {
            format!("no data from the server for {time}, still trying")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silence_is_told_when_it_is_one() {
        let start = Instant::now();
        let told = |limit, readings: &[(u64, u64, u64)]| {
            let mut flow = Flow::new(limit);
            let mut said = None;
            for &(secs, downloaded, speed) in readings {
                let p = JobProgress {
                    id: allmedia_core::JobId::new(),
                    downloaded,
                    total: None,
                    speed,
                    connections: 1,
                    eta_secs: None,
                    ranges: None,
                };
                said = flow.silence(&p, start + Duration::from_secs(secs));
            }
            said
        };
        // Nothing yet, or only what an earlier run saved.
        assert_eq!(told(0, &[(0, 0, 0), (9, 0, 0)]), None);
        let none = "no data from the server for 10 s, still trying";
        assert_eq!(told(0, &[(0, 0, 0), (10, 0, 0)]).unwrap(), none);
        assert_eq!(told(0, &[(0, 7, 0), (10, 7, 0)]).unwrap(), none);
        // It went well until then.
        let flow = [(0, 0, 0), (1, 5, 9)];
        assert_eq!(told(0, &[flow[0], flow[1], (5, 5, 0)]), None);
        assert_eq!(told(0, &[flow[0], flow[1], (7, 5, 1)]), None);
        assert_eq!(
            told(0, &[flow[0], flow[1], (7, 5, 0)]).unwrap(),
            "server stopped sending 6 s ago, still trying"
        );
        // It goes on.
        assert_eq!(told(0, &[flow[0], flow[1], (7, 5, 0), (8, 6, 0)]), None);
        // The limit makes the pauses.
        assert_eq!(told(1024, &[flow[0], flow[1], (17, 5, 0)]), None);
    }
}
