use std::{
    cmp::Ordering,
    collections::VecDeque,
    time::{Duration, Instant},
};

/// A snapshot of one download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    /// `None` until the probe finishes, or when the server doesn't say.
    pub total: Option<u64>,
    /// Connections currently receiving data.
    pub connections: u16,
}

impl Progress {
    /// Completion between 0.0 and 1.0, if the total is known.
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total?;
        if total == 0 {
            return Some(1.0);
        }
        Some((self.downloaded as f64 / total as f64).min(1.0))
    }
}

/// The displayed speed looks back this far, and a silence as long is a stall.
/// It takes many writes to fill, as a connection writes every 250 ms or so.
const SPEED_WINDOW: Duration = Duration::from_secs(5);

/// The time left looks back further, to be calm.
const ETA_WINDOW: Duration = Duration::from_secs(30);

/// The displayed speed counts as another than the one behind the time left when
/// one is more than this many times the other. Less is the usual unevenness of a
/// link.
const OTHER_SPEED: f64 = 4.0 / 3.0;

/// The share of a window over which the weight rises at one end, and falls at
/// the other.
const EDGE: f64 = 0.2;

/// The start of a flow says little until it has lasted this long: two writes
/// close together would be a spike.
const SETTLED: Duration = Duration::from_secs(1);

/// Points kept are at least this far apart, however often the meter is fed.
const POINT_SPACING: Duration = Duration::from_millis(250);

/// Enough points for [`ETA_WINDOW`] at [`POINT_SPACING`], and a few more.
const MAX_POINTS: usize = 128;

/// What the counter had risen to, and when.
#[derive(Debug, Clone, Copy, Default)]
struct Point {
    /// Time since the first reading.
    at: Duration,
    bytes: u64,
}

/// Bytes the counter rose by, and the time since the rise before.
#[derive(Debug, Clone, Copy)]
struct Rise {
    from: Duration,
    to: Duration,
    bytes: f64,
}

impl Rise {
    fn wait(&self) -> Duration {
        self.to - self.from
    }

    /// Bytes per second.
    fn speed(&self) -> f64 {
        self.bytes / self.wait().as_secs_f64()
    }
}

/// Turns repeated `downloaded` readings into a speed and a time left. Call
/// [`SpeedMeter::sample`] on a timer, best every 100 ms.
///
/// The speed is an average over the last 5 s, or over the time since bytes began
/// to flow while that is shorter. Two things keep a steady transfer steady,
/// though connections add to the counter one write at a time:
///
/// - The bytes of a write count as arriving evenly since the write before, and
///   those of the next as already on their way.
/// - The first and last second of the 5 count less, so that a write enters and
///   leaves the average gradually.
///
/// The speed falls during a silence. Once nothing has been written for 5 s it is
/// a stall, with a speed of 0. A connection can write what it holds up to half a
/// second after the last byte came in, and the 5 s start there. After a stall
/// the averages start afresh. A transfer so slow that its writes are further
/// apart than that (16 KiB at under 3 KB/s) reads 0 between them.
///
/// The time left goes by an average over the last 30 s. That keeps it calm, but
/// after a change of speed the two would contradict each other for most of that
/// time. So once the displayed speed has been over a third above that average,
/// or over a quarter below it, for 5 s, and still is in the last second, the
/// change is taken to last: the average drops all but the last 5 s, and grows to
/// 30 s again from there. A pause or a burst of a few seconds is over by then
/// and changes little.
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    /// When the first reading was taken.
    origin: Option<Instant>,
    /// The first reading and the rises after it, oldest first. Never more than
    /// [`MAX_POINTS`].
    points: VecDeque<Point>,
    /// The last time the counter rose (or the first reading), and its value.
    latest: Point,
    /// The first time the counter rose, and its value.
    first: Option<Point>,
    /// When bytes began to flow: the first rise, or the one that ended the last
    /// stall.
    flowing_since: Duration,
    /// What came before this was at another speed, and says nothing about the
    /// time left.
    changed_since: Duration,
    /// Whether the displayed speed is above or below the one behind the time
    /// left, by [`OTHER_SPEED`], and since when.
    side: Ordering,
    side_since: Duration,
    /// The displayed speed, in bytes per second. 0 in a stall.
    speed: u64,
    /// The speed behind the time left. `None` while it is too early for one.
    eta_speed: Option<f64>,
}

impl SpeedMeter {
    pub fn new() -> Self {
        Self::with_points(VecDeque::with_capacity(MAX_POINTS))
    }

    fn with_points(points: VecDeque<Point>) -> Self {
        Self {
            origin: None,
            points,
            latest: Point::default(),
            first: None,
            flowing_since: Duration::ZERO,
            changed_since: Duration::ZERO,
            side: Ordering::Equal,
            side_since: Duration::ZERO,
            speed: 0,
            eta_speed: None,
        }
    }

    /// Feeds a reading and returns the current speed in bytes per second. A
    /// `downloaded` lower than before means the download started over, and
    /// the meter does too.
    pub fn sample(&mut self, now: Instant, downloaded: u64) -> u64 {
        let origin = match self.origin {
            Some(origin) if downloaded >= self.latest.bytes => origin,
            _ => {
                self.restart(now, downloaded);
                return 0;
            }
        };
        let now = now.saturating_duration_since(origin).max(self.latest.at);
        // A rise with no time passed is left for the next reading to find.
        if downloaded > self.latest.bytes && now > self.latest.at {
            self.record(now, downloaded);
        }
        if self.first.is_none() {
            return 0;
        }
        self.speed = if now - self.latest.at >= SPEED_WINDOW {
            0
        } else {
            self.average(now, SPEED_WINDOW, self.flowing_since).round() as u64
        };
        self.notice_change(now);
        self.eta_speed = (now - self.flowing_since >= SETTLED).then(|| self.long_average(now));
        self.speed
    }

    /// Seconds left at the average speed of a longer stretch than the one
    /// [`SpeedMeter::sample`] reports, or of the same one soon after a lasting
    /// change of speed. `None` while nothing arrives, while the total is
    /// unknown, and in the first moments of a download.
    pub fn eta_secs(&self, progress: &Progress) -> Option<u64> {
        let total = progress.total?;
        if self.speed == 0 {
            return None;
        }
        let speed = self.eta_speed?;
        let left = total.saturating_sub(progress.downloaded);
        if left == 0 {
            return Some(0);
        }
        // Rounds up, but a hair over a whole second is that second. Otherwise a
        // figure on the edge would flip back and forth.
        Some((left as f64 / speed - 0.1).ceil().max(1.0) as u64)
    }

    fn restart(&mut self, now: Instant, downloaded: u64) {
        // Keeps the ring's memory.
        let mut points = std::mem::take(&mut self.points);
        points.clear();
        *self = Self::with_points(points);
        self.origin = Some(now);
        self.latest.bytes = downloaded;
        self.points.push_back(self.latest);
    }

    /// Notes that the counter rose to `bytes`.
    fn record(&mut self, now: Duration, bytes: u64) {
        let rise = Point { at: now, bytes };
        if self.first.is_none() || now - self.latest.at >= SPEED_WINDOW {
            self.flowing_since = now;
        }
        self.first.get_or_insert(rise);
        // Keeps the first rise, and one that a silence follows: its bytes would
        // otherwise count as arriving during the silence.
        let last = self.points.back().map_or(Duration::ZERO, |p| p.at);
        let spaced =
            self.latest.at >= last + POINT_SPACING || now >= self.latest.at + POINT_SPACING;
        if self.latest.at > last && (spaced || self.points.len() == 1) {
            if self.points.len() == MAX_POINTS {
                self.points.pop_front();
            }
            self.points.push_back(self.latest);
        }
        self.latest = rise;
    }

    /// Makes the time left forget the speed before a change that has lasted.
    fn notice_change(&mut self, now: Duration) {
        let average = self.long_average(now);
        let side = |speed: f64| {
            if speed > average * OTHER_SPEED {
                Ordering::Greater
            } else if speed * OTHER_SPEED < average {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        };
        let shown = side(self.speed as f64);
        if shown != self.side {
            self.side = shown;
            self.side_since = now;
        }
        // A reading may come from before the one that set `side_since`.
        if shown.is_eq() || now.saturating_sub(self.side_since) < SPEED_WINDOW {
            return;
        }
        // A pause or burst of 4 s is in the displayed speed for over 5 s, but
        // no longer in the last second.
        if side(self.average(now, SETTLED, self.flowing_since)) == shown {
            // From here the two are averages over the same time.
            self.changed_since = now - SPEED_WINDOW;
        }
    }

    /// The speed behind the time left.
    fn long_average(&self, now: Duration) -> f64 {
        let since = self.flowing_since.max(self.changed_since);
        self.average(now, ETA_WINDOW, since)
    }

    /// The weighted average speed over the last `window`, or since `since` if
    /// that is later.
    fn average(&self, now: Duration, window: Duration, since: Duration) -> f64 {
        // Over a second of rises at least.
        let since = since.min(self.latest.at.saturating_sub(SETTLED));
        let start = now.saturating_sub(window).max(since);
        let length = (now - start).as_secs_f64();
        let rises = || self.rises().take_while(|rise| rise.to > start);
        // The bytes of the next write come in as fast as those of the one that
        // took longest, and for no longer than it took.
        let Some(longest) = rises().max_by_key(Rise::wait) else {
            return 0.0;
        };
        let waited = (now - self.latest.at).min(longest.wait());
        let next = Rise {
            from: self.latest.at,
            to: self.latest.at + waited,
            bytes: longest.speed() * waited.as_secs_f64(),
        };
        let before = |at: Duration| weight_before(at.saturating_sub(start).as_secs_f64() / length);
        rises()
            .chain((!waited.is_zero()).then_some(next))
            .map(|rise| rise.speed() * (before(rise.to) - before(rise.from)))
            .sum()
    }

    /// The rises kept, newest first.
    fn rises(&self) -> impl Iterator<Item = Rise> {
        // How long the first one took to gather is not known: it may have been
        // waiting. So it counts as no faster than what came after it, or while
        // it is alone, as no faster than if it had taken a second.
        let first = self.first.unwrap_or_default();
        let after = Rise {
            from: first.at,
            to: self.latest.at,
            bytes: (self.latest.bytes - first.bytes) as f64,
        };
        let newer = std::iter::once(self.latest).chain(self.points.iter().rev().copied());
        let older = self.points.iter().rev().copied();
        older
            .zip(newer)
            .filter(|(older, newer)| newer.at > older.at)
            .map(move |(older, newer)| {
                let mut rise = Rise {
                    from: older.at,
                    to: newer.at,
                    bytes: (newer.bytes - older.bytes) as f64,
                };
                if rise.to == first.at {
                    let fastest = if after.wait().is_zero() {
                        rise.bytes / SETTLED.as_secs_f64()
                    } else {
                        after.speed()
                    };
                    rise.bytes = rise.bytes.min(fastest * rise.wait().as_secs_f64());
                }
                rise
            })
    }
}

/// The share of a window's weight that lies before `place`, which runs from 0 to
/// 1. The weight is even but for the [`EDGE`] at either end.
fn weight_before(place: f64) -> f64 {
    let ramp = |place: f64| place * place / (2.0 * EDGE);
    let sum = if place < EDGE {
        ramp(place)
    } else if place <= 1.0 - EDGE {
        place - EDGE / 2.0
    } else {
        1.0 - EDGE - ramp(1.0 - place)
    };
    sum / (1.0 - EDGE)
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction() {
        let p = Progress {
            downloaded: 250,
            total: Some(1000),
            connections: 1,
        };
        assert_eq!(p.fraction(), Some(0.25));
        assert_eq!(Progress { total: None, ..p }.fraction(), None);
        assert_eq!(
            Progress {
                total: Some(0),
                downloaded: 0,
                ..p
            }
            .fraction(),
            Some(1.0)
        );
    }

    // Replaces a test that wanted a jump in the readings to move the speed by a
    // set share of the jump. The speed is now an exact average, so this checks
    // the exact figure. Behaviour over time is covered in `tests/meter.rs`.
    #[test]
    fn speed_is_bytes_over_time_and_gives_eta() {
        let mut m = SpeedMeter::new();
        let t0 = Instant::now();
        let at = |secs| t0 + Duration::from_secs(secs);
        assert_eq!(m.sample(at(0), 0), 0);
        assert_eq!(m.sample(at(1), 1000), 1000);
        // From the first rise on: how long it took to gather is not known.
        assert_eq!(m.sample(at(2), 3000), 2000);
        assert_eq!(m.sample(at(3), 5000), 2000);
        // The last of the 3 s counts less than its third.
        assert_eq!(m.sample(at(4), 10_000), 2875);

        let p = Progress {
            downloaded: 10_000,
            total: Some(30_000),
            connections: 1,
        };
        assert_eq!(m.eta_secs(&p), Some(7));
        assert_eq!(m.eta_secs(&Progress { total: None, ..p }), None);
    }

    #[test]
    fn memory_stays_fixed_however_often_it_is_fed() {
        let mut m = SpeedMeter::new();
        let t0 = Instant::now();
        let room = m.points.capacity();
        for ms in 0..120_000u64 {
            m.sample(t0 + Duration::from_millis(ms), ms * 1000);
            assert!(m.points.len() <= MAX_POINTS);
        }
        assert_eq!(m.points.capacity(), room);
        assert!(m.speed.abs_diff(1_000_000) < 10);
        // The points still reach back over the longer window.
        assert!(m.latest.at - m.points[0].at >= ETA_WINDOW);
    }
}
