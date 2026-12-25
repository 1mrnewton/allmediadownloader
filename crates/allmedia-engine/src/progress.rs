use std::{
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

/// The displayed speed covers this much recent time.
///
/// Connections add to the counter one write buffer at a time, so a slow
/// transfer moves in steps that can be more than a second apart. Five seconds
/// hold several of those steps, and a stall still shows quickly.
const SPEED_WINDOW: Duration = Duration::from_secs(5);

/// The time left is worked out from this much recent time.
const ETA_WINDOW: Duration = Duration::from_secs(15);

/// No time left is given until bytes have been arriving for this long: two
/// arrivals close together say nothing about the rest of the download.
const ETA_MIN: Duration = Duration::from_secs(1);

/// After a silence this long the time left forgets what came before it.
/// Shorter silences are part of the average.
const FORGET_AFTER: Duration = Duration::from_secs(10);

/// Points kept are at least this far apart, however often the meter is fed.
const POINT_SPACING: Duration = Duration::from_millis(250);

/// Enough points for [`ETA_WINDOW`] at [`POINT_SPACING`], and a few more.
const MAX_POINTS: usize = 64;

/// The state of the counter when it was seen to rise.
#[derive(Debug, Clone, Copy, Default)]
struct Point {
    /// Time since the first reading.
    at: Duration,
    bytes: u64,
    /// How many times the counter has been seen to rise so far.
    arrivals: u64,
}

/// Turns repeated `downloaded` readings into a speed and a time left. Call
/// [`SpeedMeter::sample`] on a timer (e.g. every 100 ms to 1 s).
///
/// The speed is the bytes that arrived in the last few seconds divided by that
/// time, or by the time since the first reading while that is shorter. Bytes
/// reach the counter in bursts, so two details keep a steady transfer steady:
///
/// - A burst counts as having arrived evenly since the one before it. The
///   window then never gains or loses a whole burst at its old end.
/// - The time since the last burst counts only once it is longer than the
///   usual gap between bursts. Until then the next one is simply not due yet.
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    /// When the first reading was taken.
    origin: Option<Instant>,
    /// Older points, oldest first. Never more than [`MAX_POINTS`].
    points: VecDeque<Point>,
    /// The last time the counter rose (or the first reading).
    latest: Point,
    /// When bytes started arriving: the first arrival, or the first one after
    /// a long silence.
    flowing_since: Option<Duration>,
    /// The displayed speed, in bytes per second.
    speed: u64,
    /// The calmer average behind the time left. `None` if it is too early.
    eta_speed: Option<f64>,
}

impl SpeedMeter {
    pub fn new() -> Self {
        Self {
            origin: None,
            points: VecDeque::with_capacity(MAX_POINTS),
            latest: Point::default(),
            flowing_since: None,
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

        self.speed = self.average(now, now.saturating_sub(SPEED_WINDOW)).round() as u64;
        self.eta_speed = self
            .flowing_since
            .filter(|since| now.saturating_sub(*since) >= ETA_MIN)
            .map(|since| self.average(now, since.max(now.saturating_sub(ETA_WINDOW))));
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
        Some((left as f64 / speed).ceil() as u64)
    }

    fn restart(&mut self, now: Instant, downloaded: u64) {
        self.origin = Some(now);
        self.latest = Point {
            bytes: downloaded,
            ..Point::default()
        };
        self.points.clear();
        self.points.push_back(self.latest);
        self.flowing_since = None;
        self.speed = 0;
        self.eta_speed = None;
    }

    /// Notes that the counter rose to `bytes`.
    fn record(&mut self, now: Duration, bytes: u64) {
        let spaced = self
            .points
            .back()
            .is_none_or(|p| self.latest.at >= p.at + POINT_SPACING);
        // The time left is measured from `flowing_since`, so that point stays.
        if spaced || self.flowing_since == Some(self.latest.at) {
            if self.points.len() == MAX_POINTS {
                self.points.pop_front();
            }
            self.points.push_back(self.latest);
        }

        // `speed` is 0 only if a reading during the silence saw it. Without
        // that, the meter was just not fed for a while.
        let silent = self.speed == 0 && now - self.latest.at >= FORGET_AFTER;
        if self.flowing_since.is_none() || silent {
            self.flowing_since = Some(now);
        }
        self.latest = Point {
            at: now,
            bytes,
            arrivals: self.latest.arrivals + 1,
        };
    }

    /// Bytes per second from `start` to `now`.
    fn average(&self, now: Duration, start: Duration) -> f64 {
        let start = self.points.front().map_or(start, |p| start.max(p.at));
        if start >= self.latest.at {
            return 0.0;
        }
        let (bytes_before, arrivals_before) = self.counts_at(start);
        let bytes = self.latest.bytes as f64 - bytes_before;
        let arrivals = self.latest.arrivals as f64 - arrivals_before;

        let until_latest = (self.latest.at - start).as_secs_f64();
        let usual_gap = until_latest / arrivals;
        let until_now = now.saturating_sub(start).as_secs_f64();
        bytes / until_latest.max(until_now - usual_gap)
    }

    /// Bytes and arrivals up to `at`, on a straight line between the points
    /// around it.
    fn counts_at(&self, at: Duration) -> (f64, f64) {
        let mut after = self.latest;
        for before in self.points.iter().rev() {
            if before.at <= at {
                let part = (at - before.at).as_secs_f64() / (after.at - before.at).as_secs_f64();
                let between = |a: u64, b: u64| a as f64 + (b - a) as f64 * part;
                return (
                    between(before.bytes, after.bytes),
                    between(before.arrivals, after.arrivals),
                );
            }
            after = *before;
        }
        (after.bytes as f64, after.arrivals as f64)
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
        assert_eq!(m.sample(t0, 0), 0);
        assert_eq!(m.sample(t0 + Duration::from_secs(1), 1000), 1000);
        assert_eq!(m.sample(t0 + Duration::from_secs(2), 3000), 1500);

        // The time left counts from the first arrival: 2000 bytes in 1 s.
        let p = Progress {
            downloaded: 3000,
            total: Some(23_000),
            connections: 1,
        };
        assert_eq!(m.eta_secs(&p), Some(10));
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
        assert_eq!(m.speed, 1_000_000);
        // The points still reach back over the longer window.
        assert!(m.latest.at - m.points[0].at >= ETA_WINDOW);
    }
}
