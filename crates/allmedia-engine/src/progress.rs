use std::{
    collections::VecDeque,
    f64::consts::TAU,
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

/// The displayed speed looks back at least this far: over several writes of a
/// usual transfer, and a stall still shows quickly.
const SPEED_WINDOW: Duration = Duration::from_secs(5);

/// A slow transfer needs a longer look back, up to this. Beyond it a transfer
/// that has stopped would look alive for too long.
const LONGEST_WINDOW: Duration = Duration::from_secs(30);

/// In between, the window is the time the last 8 MiB took. That is four write
/// buffers of 256 KiB from each of eight connections (the engine's defaults).
/// With that many it hardly matters how the writes of different connections
/// fall. Two of each leave the speed up to 30% off.
const WINDOW_BYTES: u64 = 8 * 1024 * 1024;

/// The time left looks back six times as far as the speed, up to this.
const LONGEST_ETA_WINDOW: Duration = Duration::from_secs(60);

/// No time left is given until bytes have been arriving for this long: two
/// arrivals close together say nothing about the rest of the download.
const ETA_MIN: Duration = Duration::from_secs(1);

/// The first burst counts as at least this much time. Alone it says nothing
/// about how long it took to gather, and a short wait would make it a spike.
const FIRST_BURST: Duration = Duration::from_secs(1);

/// Points kept are at least this far apart, however often the meter is fed.
const POINT_SPACING: Duration = Duration::from_millis(250);

/// Enough points for [`LONGEST_ETA_WINDOW`] at [`POINT_SPACING`], and a few
/// more.
const MAX_POINTS: usize = 256;

/// What the counter had risen to, and when.
#[derive(Debug, Clone, Copy, Default)]
struct Point {
    /// Time since the first reading.
    at: Duration,
    bytes: u64,
}

/// Turns repeated `downloaded` readings into a speed and a time left. Call
/// [`SpeedMeter::sample`] on a timer, best every 100 ms. Readings further apart
/// see a write later than it came: a transfer that writes every 2 s and is read
/// once a second can show up to 20% off.
///
/// The speed is the bytes that arrived in the last few seconds divided by that
/// time, or by the time since they started arriving while that is shorter.
///
/// Connections add to the counter one write buffer at a time, each at its own
/// pace. On a slow transfer the counter can stand still for ten seconds, or
/// rise twice in a tenth of one. Two things keep a steady transfer steady:
///
/// - The average is weighted: the middle of the window counts most and its ends
///   hardly at all. A write then enters and leaves it gradually. In a plain
///   average each write would step in at one end and out at the other.
/// - While the window holds only two or three writes, at the start or with one
///   very slow connection, the bytes of a rise count as arriving evenly since
///   the rise before.
///
/// The window is 5 s from 1.6 MiB/s up, and grows to 30 s for slower transfers.
/// A silence as long as the window is a stall, with a speed of 0. So is one of
/// 5 s or more that is three times as long as any other in the window.
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    /// When the first reading was taken.
    origin: Option<Instant>,
    /// The first reading and the rises after it, oldest first. Never more than
    /// [`MAX_POINTS`].
    points: VecDeque<Point>,
    /// The last time the counter rose (or the first reading), and its value.
    latest: Point,
    /// When the counter first rose, and by how much.
    first: Option<Point>,
    /// Whether the last reading saw a stall.
    stalled: bool,
    /// When the last stall ended.
    stall_ended: Option<Duration>,
    /// When bytes started arriving, at first or after a stall. The time left
    /// does not look further back.
    flowing_since: Duration,
    /// How much of the silence since the last rise is a usual wait for the next
    /// write, in which bytes still arrive.
    waiting: Duration,
    /// The displayed speed, in bytes per second.
    speed: u64,
    /// The calmer average behind the time left. `None` if it is too early.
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
            stalled: false,
            stall_ended: None,
            flowing_since: Duration::ZERO,
            waiting: Duration::ZERO,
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
        let now = now.saturating_duration_since(origin);
        // A rise with no time passed is left for the next reading to find.
        if downloaded > self.latest.bytes && now > self.latest.at {
            self.record(now, downloaded);
        }
        let Some(first) = self.first else {
            return 0;
        };

        let window = self.window();
        let silence = now.saturating_sub(self.latest.at);
        let start = now.saturating_sub(window);
        let gap = self.longest_gap(start);
        // The first few writes do not show the pace yet.
        let patience = if start >= first.at {
            (gap * 3).clamp(SPEED_WINDOW, window)
        } else {
            window
        };
        self.stalled = silence >= patience;
        self.waiting = silence.min(gap);
        self.speed = if self.stalled {
            0
        } else {
            self.average(first, now, start).round() as u64
        };
        let window = (window * 6).min(LONGEST_ETA_WINDOW);
        let start = now.saturating_sub(window);
        self.eta_speed = (now.saturating_sub(self.flowing_since) >= ETA_MIN).then(|| {
            let since = self.flowing_since;
            if start <= since && self.latest.at > first.at {
                // Stricter than for the speed, so that the switch to counting
                // each write when it was seen does not show in the time left.
                self.weighted_over(now, since, 6.0)
            } else {
                self.average(first, now, start)
            }
        });
        self.speed
    }

    /// Seconds left at the average speed of a longer stretch than the one
    /// [`SpeedMeter::sample`] reports. `None` while nothing arrives, while the
    /// total is unknown, and in the first moments of a download.
    pub fn eta_secs(&self, progress: &Progress) -> Option<u64> {
        let total = progress.total?;
        if self.speed == 0 {
            return None;
        }
        let speed = self.eta_speed.filter(|s| *s > 0.0)?;
        let left = total.saturating_sub(progress.downloaded);
        if left == 0 {
            return Some(0);
        }
        // Counts down between two writes too. Rounds up, but a hair over a
        // whole second is that second. Otherwise a figure on the edge would
        // flip back and forth.
        let secs = left as f64 / speed - self.waiting.as_secs_f64();
        Some((secs - 0.1).ceil().max(1.0) as u64)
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
        if self.first.is_none() {
            self.first = Some(Point {
                at: now,
                bytes: bytes - self.latest.bytes,
            });
            self.flowing_since = now;
        } else if self.stalled {
            // The time left starts afresh. Unless bytes flowed for less time
            // than this silence since the one before: then silences are how
            // the transfer runs now.
            let silence = now - self.latest.at;
            let paced = |ended: Duration| self.latest.at - ended < silence;
            if !self.stall_ended.is_some_and(paced) {
                self.flowing_since = now;
            }
            self.stall_ended = Some(now);
        }
        // Keeps the first rise, and one that a silence follows.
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

    /// How far the displayed speed looks back: the time [`WINDOW_BYTES`] took
    /// to arrive, within bounds. A silence does not make it longer.
    fn window(&self) -> Duration {
        let mut taken = Duration::ZERO;
        let mut arrived = 0;
        for p in self.points.iter().rev() {
            (taken, arrived) = (self.latest.at - p.at, self.latest.bytes - p.bytes);
            if arrived >= WINDOW_BYTES {
                break;
            }
        }
        let secs = taken.as_secs_f64() * WINDOW_BYTES as f64 / arrived.max(1) as f64;
        Duration::from_secs_f64(secs.min(LONGEST_WINDOW.as_secs_f64())).max(SPEED_WINDOW)
    }

    /// The longest time between two rises since `start`.
    fn longest_gap(&self, start: Duration) -> Duration {
        self.rises()
            .take_while(|(_, after)| after.at > start)
            .map(|(before, after)| after.at - before.at)
            .max()
            .unwrap_or_default()
    }

    /// Bytes per second from `start` to `now`, or from when bytes started
    /// arriving if that is later.
    fn average(&self, first: Point, now: Duration, start: Duration) -> f64 {
        if self.latest.at <= first.at {
            let burst = first.bytes as f64 / FIRST_BURST.as_secs_f64();
            return self.weighted_evenly(now, Duration::ZERO).min(burst);
        }
        if start >= first.at {
            return self.weighted_over(now, start, 2.5);
        }
        // How long the first burst took to gather is not known: it may have
        // been waiting, or the server was slow to answer. So the lower average
        // counts, with or without that burst and the time before it.
        self.weighted_evenly(now, start)
            .min(self.weighted_evenly(now, first.at))
    }

    /// The weighted average speed between `start` and `now`. Bytes are spread
    /// over the wait before them if that time is shorter than `waits` times the
    /// longest wait in it.
    fn weighted_over(&self, now: Duration, start: Duration, waits: f64) -> f64 {
        if self.longest_gap(start).mul_f64(waits) > now.saturating_sub(start) {
            self.weighted_evenly(now, start)
        } else {
            self.weighted(now, start)
        }
    }

    /// The weighted average speed between `start` and `now`, each rise counted
    /// when it was seen.
    fn weighted(&self, now: Duration, start: Duration) -> f64 {
        let length = now.saturating_sub(start).as_secs_f64();
        self.rises()
            .take_while(|(_, after)| after.at > start)
            .map(|(before, after)| {
                let x = (after.at - start).as_secs_f64() / length;
                (after.bytes - before.bytes) as f64 * (1.0 - (TAU * x).cos()) / length
            })
            .sum()
    }

    /// The same, with the bytes of each rise spread over the time since the
    /// one before.
    fn weighted_evenly(&self, now: Duration, start: Duration) -> f64 {
        let length = now.saturating_sub(start).as_secs_f64();
        // The share of the weight that lies before `at`.
        let share = |at: Duration| {
            let x = (at.saturating_sub(start).as_secs_f64() / length).min(1.0);
            x - (TAU * x).sin() / TAU
        };
        let speed: f64 = self
            .rises()
            .take_while(|(_, after)| after.at > start)
            .map(|(before, after)| {
                let secs = (after.at - before.at).as_secs_f64();
                let weight = share(after.at) - share(before.at);
                (after.bytes - before.bytes) as f64 / secs * weight
            })
            .sum();
        // The usual wait for the next write says nothing about the speed.
        let unknown = share(self.latest.at + self.waiting) - share(self.latest.at);
        if unknown < 1.0 {
            speed / (1.0 - unknown)
        } else {
            0.0
        }
    }

    /// The rises kept, newest first, each with the point before it.
    fn rises(&self) -> impl Iterator<Item = (Point, Point)> {
        let after = std::iter::once(self.latest).chain(self.points.iter().rev().copied());
        self.points
            .iter()
            .rev()
            .copied()
            .zip(after)
            .filter(|(before, after)| after.at > before.at)
    }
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
        // The lower of 3000 bytes in 2 s and, from the first rise on, 2000 in 1.
        assert_eq!(m.sample(at(2), 3000), 1500);
        // The middle of the 3 s counts most.
        assert_eq!(m.sample(at(3), 5000), 1804);

        let p = Progress {
            downloaded: 5000,
            total: Some(20_000),
            connections: 1,
        };
        assert_eq!(m.eta_secs(&p), Some(8));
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
        assert!(m.latest.at - m.points[0].at >= LONGEST_ETA_WINDOW);
    }
}
