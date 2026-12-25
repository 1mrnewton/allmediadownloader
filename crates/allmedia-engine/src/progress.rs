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

/// The time left follows the counter this gently. A few writes that land
/// together near the end would otherwise take seconds off it at once.
const ETA_EASE: Duration = Duration::from_secs(2);

/// The start of a flow says little until it has lasted this long: two writes
/// close together would be a spike.
const SETTLED: Duration = Duration::from_secs(1);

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
/// [`SpeedMeter::sample`] on a timer, best every 100 ms. Readings further apart
/// see a write later than it came: a transfer that writes every 2 s and is read
/// once a second can show up to 20% off.
///
/// The speed is an average over the last few seconds, or over the time since
/// the start while that is shorter.
///
/// Connections add to the counter one write at a time, each at its own pace.
/// The meter expects no more than writes of up to 256 KiB. With those, the
/// counter of a slow transfer can stand still for ten seconds, or rise twice in
/// a tenth of one. Two things keep a steady transfer steady:
///
/// - The average is weighted: the middle of the window counts most and its ends
///   hardly at all. A write then enters and leaves it gradually. In a plain
///   average each write would step in at one end and out at the other.
/// - While the window spans only a few writes, the bytes of each count as
///   arriving evenly since the one before, and those of the next as already on
///   their way.
///
/// The window is 5 s from 1.6 MiB/s up, and grows to 30 s for slower transfers.
/// The speed falls during a silence, and one as long as the window is a stall,
/// with a speed of 0. After a stall the averages start afresh.
///
/// When connections finish they write what is left in their buffers. If those
/// are large for the speed, the last seconds can read up to 20% too fast.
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
    /// When the last stall ended.
    resumed: Duration,
    /// When the last reading was taken.
    read: Duration,
    /// The displayed speed, in bytes per second. 0 in a stall.
    speed: u64,
    /// What the time left is worked out from. `None` if it is too early.
    eta: Option<Eta>,
}

/// The calmer figures behind the time left.
#[derive(Debug, Clone, Copy)]
struct Eta {
    /// Bytes per second.
    speed: f64,
    /// The counter, but rising evenly.
    arrived: f64,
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
            resumed: Duration::ZERO,
            read: Duration::ZERO,
            speed: 0,
            eta: None,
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
        let now = now.saturating_duration_since(origin).max(self.read);
        // A rise with no time passed is left for the next reading to find.
        if downloaded > self.latest.bytes && now > self.latest.at {
            self.record(now, downloaded);
        }
        let step = now - std::mem::replace(&mut self.read, now);
        let Some(first) = self.first else {
            return 0;
        };

        let window = self.window();
        self.speed = if now - self.latest.at >= window {
            0
        } else {
            self.average(now, window, self.since(SPEED_WINDOW))
                .0
                .round() as u64
        };

        let flowing = now - first.at.max(self.resumed);
        let before = self.eta.take();
        if flowing >= SETTLED {
            let window = (window * 6).min(LONGEST_ETA_WINDOW);
            // The wait for the first write says little about the rest: the
            // server may have been slow to answer. It is left out as soon as
            // there is enough without it.
            let mut since = self.since(SETTLED);
            if self.latest.at - first.at >= first.at * 2 {
                since = since.max(first.at);
            }
            let (speed, pending) = self.average(now, window, since);
            let counted = self.latest.bytes as f64 + pending;
            let arrived = before.map_or(counted, |before| {
                let expected = before.arrived + speed * step.as_secs_f64();
                let kept = (-step.as_secs_f64() / ETA_EASE.as_secs_f64()).exp();
                counted + (expected - counted) * kept
            });
            self.eta = Some(Eta { speed, arrived });
        }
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
        let eta = self.eta.filter(|eta| eta.speed > 0.0)?;
        if progress.downloaded >= total {
            return Some(0);
        }
        let secs = (total as f64 - eta.arrived) / eta.speed;
        // Rounds up, but a hair over a whole second is that second. Otherwise a
        // figure on the edge would flip back and forth.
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
            self.first = Some(rise);
        } else if now - self.latest.at >= self.window() {
            self.resumed = now;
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

    /// How far back an average may look: to the start, or to the end of the last
    /// stall once bytes have flowed for `enough` since.
    fn since(&self, enough: Duration) -> Duration {
        if self.latest.at >= self.resumed + enough {
            self.resumed
        } else {
            Duration::ZERO
        }
    }

    /// How far the displayed speed looks back: the time [`WINDOW_BYTES`] took
    /// to arrive, within bounds. A silence does not make it longer.
    fn window(&self) -> Duration {
        let since = self.since(SPEED_WINDOW);
        let mut taken = Duration::ZERO;
        let mut arrived = 0;
        for p in self.points.iter().rev().take_while(|p| p.at >= since) {
            (taken, arrived) = (self.latest.at - p.at, self.latest.bytes - p.bytes);
            if arrived >= WINDOW_BYTES {
                break;
            }
        }
        let secs = taken.as_secs_f64() * WINDOW_BYTES as f64 / arrived.max(1) as f64;
        Duration::from_secs_f64(secs.min(LONGEST_WINDOW.as_secs_f64())).max(SPEED_WINDOW)
    }

    /// The weighted average speed over the last `window`, but not from before
    /// `since`. Also the bytes that have arrived for the next write by now,
    /// going by the longest wait for one.
    fn average(&self, now: Duration, window: Duration, since: Duration) -> (f64, f64) {
        let start = now.saturating_sub(window).max(since);
        let length = (now - start).as_secs_f64();
        let rises = || self.rises().take_while(|rise| rise.to > start);
        let Some(longest) = rises().max_by_key(Rise::wait) else {
            return (0.0, 0.0);
        };
        let waited = (now - self.latest.at).min(longest.wait());
        let next = Rise {
            from: self.latest.at,
            to: self.latest.at + waited,
            bytes: longest.speed() * waited.as_secs_f64(),
        };

        // Where a time lies in the window, from 0 to 1.
        let place = |at: Duration| at.saturating_sub(start).as_secs_f64() / length;
        let speed = if start > since && longest.wait().as_secs_f64() * 4.0 < length {
            // Enough writes that each can count when it was seen.
            rises()
                .map(|rise| rise.bytes * (1.0 - (TAU * place(rise.to)).cos()) / length)
                .sum()
        } else {
            // The share of the weight that lies before a time.
            let share = |at: Duration| place(at) - (TAU * place(at)).sin() / TAU;
            rises()
                .chain((!waited.is_zero()).then_some(next))
                .map(|rise| rise.speed() * (share(rise.to) - share(rise.from)))
                .sum()
        };
        (speed, next.bytes)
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
