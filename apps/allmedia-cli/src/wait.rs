//! What the user is told while nothing seems to happen.
//!
//! The core says what a download is doing; only the time that has passed is
//! measured here.

use std::time::{Duration, Instant};

use allmedia_core::{CoreHandle, JobId, JobProgress, JobState, JobView, Limiting, TorrentStage};

use crate::{
    torrent,
    ui::{self, Screen, waited},
};

/// What is going on while it isn't known yet what will be downloaded.
pub(crate) const LINK: &str = "Looking at the link…";
pub(crate) const TORRENT: &str = "Looking at the torrent…";
pub(crate) const MAGNET: &str = "Asking others what is in the torrent…";

/// Up to here a wait is nothing to talk about.
const PATIENCE: Duration = Duration::from_secs(10);

/// How often a look checks whether a server has asked for a wait.
const TICK: Duration = Duration::from_secs(1);

/// Says that a server turns requests away, and when it is asked again.
pub(crate) fn limited(by: &Limiting) -> String {
    let Limiting {
        host, status, wait, ..
    } = by;
    let what = match status.as_u16() {
        429 => "is limiting downloads",
        _ => "is too busy for now",
    };
    if wait.is_zero() {
        return format!("{host} {what}, still trying");
    }
    // One that is about to end is not over yet.
    let wait = waited(*wait + Duration::from_millis(999));
    format!("{host} {what}, waiting {wait}")
}

/// The time until it is known what is behind the link. A server may take its
/// time over that, or never answer.
#[derive(Debug)]
pub(crate) struct Look {
    what: &'static str,
    since: Instant,
    /// How long the wait has to be to be told next.
    next: Duration,
    /// How long it was when a server's limit was last looked for.
    looked: Duration,
    /// That a server asked for a wait has been told.
    is_limited: bool,
}

impl Look {
    /// Says at once that there is something going on.
    pub(crate) fn start(screen: &mut Screen, what: &'static str) -> Self {
        screen.passing(what);
        Self::new(what)
    }

    fn new(what: &'static str) -> Self {
        Self {
            what,
            since: Instant::now(),
            next: PATIENCE,
            looked: Duration::ZERO,
            is_limited: false,
        }
    }

    /// Starts again for the page of another item. On a terminal that is shown;
    /// elsewhere only a wait that is worth a line.
    pub(crate) fn again(screen: &mut Screen) -> Self {
        if screen.is_live() {
            screen.passing(LINK);
        }
        Self::new(LINK)
    }

    /// Comes back when there may be more to [`tell`](Self::tell).
    pub(crate) async fn goes_on(&self) {
        let next = self.next.min(self.looked + TICK);
        tokio::time::sleep_until((self.since + next).into()).await;
    }

    /// Says how long it has taken, once that is worth a word. That a server
    /// asked for a wait is, at once.
    pub(crate) fn tell(&mut self, screen: &mut Screen, by: Option<&Limiting>) {
        let time = self.since.elapsed();
        self.looked = time;
        let Some(words) = self.words(time, by) else {
            return;
        };
        screen.passing(words);
        self.next = if screen.is_live() {
            time + Duration::from_secs(1)
        } else {
            // Lines add up.
            time * 2
        };
    }

    /// What to say after `time`, if anything.
    fn words(&mut self, time: Duration, by: Option<&Limiting>) -> Option<String> {
        let is_news = by.is_some() && !self.is_limited;
        self.is_limited = by.is_some();
        if !is_news && time < self.next {
            return None;
        }
        let what = self.what;
        Some(match by {
            Some(by) => format!("{what} {}", limited(by)),
            None => format!("{what} still waiting after {}", waited(time)),
        })
    }

    /// Waits for `answer` from `core`, and tells how long that takes.
    pub(crate) async fn wait_for<T>(
        &mut self,
        screen: &mut Screen,
        core: &CoreHandle,
        answer: impl Future<Output = T>,
    ) -> T {
        let mut answer = std::pin::pin!(answer);
        loop {
            tokio::select! {
                answer = &mut answer => return answer,
                () = self.goes_on() => self.tell(screen, core.limited().as_ref()),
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

    /// What to say in place of the speed when nothing arrives any more. With
    /// a server that asked for a wait, `by`, that is the reason, and it is
    /// said at once.
    pub(crate) fn silence(
        &mut self,
        p: &JobProgress,
        by: Option<&Limiting>,
        now: Instant,
    ) -> Option<String> {
        let quiet_for = self.quiet_for(p, now);
        if let Some(by) = by.filter(|_| p.speed == 0) {
            return Some(limited(by));
        }
        let time = waited(quiet_for?);
        Some(if self.has_moved {
            format!("server stopped sending {time} ago, still trying")
        } else {
            format!("no data from the server for {time}, still trying")
        })
    }

    /// For how long nothing has arrived, if that is worth a word.
    fn quiet_for(&mut self, p: &JobProgress, now: Instant) -> Option<Duration> {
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
        let is_told = p.speed == 0 && time >= patience && self.is_clear;
        is_told.then_some(time)
    }
}

/// How often the progress is drawn: in place on a terminal, and as a line of
/// its own.
const DRAW_LIVE: Duration = Duration::from_millis(200);
const DRAW_LINES: Duration = Duration::from_secs(5);

/// Shows how far the download that is running has come.
#[derive(Debug)]
pub(crate) struct Meter {
    /// In bytes per second, 0 for none.
    limit: u64,
    flow: Flow,
    /// The download that `flow` is about.
    job: Option<JobId>,
    last_draw: Option<Instant>,
}

impl Meter {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            limit,
            flow: Flow::new(limit),
            job: None,
            last_draw: None,
        }
    }

    /// Draws `p`, which is the progress of `job` or of what it is about to
    /// be, unless that was done a moment ago. `place` is where the
    /// download stands among several, or empty; what is said of each of those
    /// at the end is all that has to stay of it. `by` is the server that asked
    /// for a wait, if one did.
    pub(crate) fn draw(
        &mut self,
        screen: &mut Screen,
        by: Option<&Limiting>,
        place: &str,
        p: &JobProgress,
        job: &JobView,
    ) {
        if self.job.replace(p.id) != Some(p.id) {
            self.flow = Flow::new(self.limit);
        }
        let now = Instant::now();
        let torrent = job.details.torrent.as_ref();
        let silence = match torrent {
            None => self.flow.silence(p, by, now),
            Some(torrent) => {
                let time = self.flow.quiet_for(p, now).map(waited);
                time.map(|time| torrent::silence(torrent, p, &time))
            }
        };
        let every = if screen.is_live() {
            DRAW_LIVE
        } else {
            DRAW_LINES
        };
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < every)
        {
            return;
        }
        self.last_draw = Some(now);
        let amount = ui::amount(p, torrent.is_some());
        if let Some(TorrentStage::Checking { percent, .. }) = torrent.map(|t| t.stage) {
            screen.passing(format_args!(
                "{place}{percent:3}%  checking the files that are there…"
            ));
        } else if job.state == JobState::Finalizing {
            // Everything is there, so nothing arrives any more.
            screen.passing(format_args!("{place}{amount}  putting the file together…"));
        } else if let Some(silence) = silence {
            // On a line of 80 characters there is room for two of the three.
            let place = if place.is_empty() {
                format!("{amount}  ")
            } else {
                place.to_owned()
            };
            screen.passing(format_args!("{place}{silence}"));
        } else if place.is_empty() {
            screen.lasting(ui::status(p, torrent.is_some()));
        } else {
            let status = ui::status(p, torrent.is_some());
            screen.passing(format_args!("{place}{status}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::StatusCode;

    use super::*;

    #[test]
    fn a_silence_is_told_when_it_is_one() {
        let start = Instant::now();
        let told_by = |by: Option<&Limiting>, limit, readings: &[(u64, u64, u64)]| {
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
                said = flow.silence(&p, by, start + Duration::from_secs(secs));
            }
            said
        };
        let told = |limit, readings: &[_]| told_by(None, limit, readings);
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
        // The server has said why, and that needs no patience.
        let by = limiting(429, 20_000);
        let why = "files.example is limiting downloads, waiting 20 s";
        let all = [(0, 0, 0), (1, 0, 0)];
        assert_eq!(told_by(Some(&by), 0, &all).unwrap(), why);
        let stalled = [flow[0], flow[1], (6, 5, 0)];
        assert_eq!(told_by(Some(&by), 0, &stalled).unwrap(), why);
        // Other connections still get something.
        assert_eq!(told_by(Some(&by), 0, &flow), None);
    }

    fn limiting(status: u16, millis: u64) -> Limiting {
        Limiting {
            host: "files.example".into(),
            status: StatusCode::from_u16(status).expect("a status"),
            wait: Duration::from_millis(millis),
        }
    }

    #[test]
    fn a_limit_is_told_with_its_reason() {
        for (status, millis, words) in [
            (429, 20_000, "is limiting downloads, waiting 20 s"),
            (429, 300, "is limiting downloads, waiting 1 s"),
            (429, 0, "is limiting downloads, still trying"),
            (503, 180_000, "is too busy for now, waiting 3 min"),
        ] {
            let told = limited(&limiting(status, millis));
            assert_eq!(told, format!("files.example {words}"));
        }
    }

    #[test]
    fn a_look_tells_a_limit_at_once_and_not_every_second() {
        let secs = Duration::from_secs;
        let by = limiting(429, 20_000);
        let why = "Looking at the link… files.example is limiting downloads, waiting 20 s";
        let mut look = Look::new(LINK);
        assert_eq!(look.words(secs(1), None), None);
        assert_eq!(look.words(secs(2), Some(&by)).as_deref(), Some(why));
        look.next = secs(4);
        assert_eq!(look.words(secs(3), Some(&by)), None);
        assert_eq!(look.words(secs(4), Some(&by)).as_deref(), Some(why));
        look.next = secs(8);
        assert_eq!(look.words(secs(7), None), None);
        let slow = "Looking at the link… still waiting after 8 s";
        assert_eq!(look.words(secs(8), None).as_deref(), Some(slow));
    }
}
