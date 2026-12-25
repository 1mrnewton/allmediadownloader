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

/// The displayed speed looks back at least this far: over several writes of a
/// usual transfer, and a stall still shows quickly.
const SPEED_WINDOW: Duration = Duration::from_secs(5);

/// The windows grow with the time between writes, up to this. Beyond it a
/// transfer that has stopped would look alive for too long.
const LONGEST_WINDOW: Duration = Duration::from_secs(30);

/// No time left is given until bytes have been arriving for this long: two
/// arrivals close together say nothing about the rest of the download.
const ETA_MIN: Duration = Duration::from_secs(1);

/// The first burst counts as at least this much time. Alone it says nothing
/// about how long it took to gather, and a short wait would make it a spike.
const FIRST_ROUND: Duration = Duration::from_secs(1);

/// Points kept are at least this far apart, however often the meter is fed.
const POINT_SPACING: Duration = Duration::from_millis(250);

/// Enough points for [`LONGEST_WINDOW`] at [`POINT_SPACING`], and a few more.
const MAX_POINTS: usize = 128;

/// What had arrived when a round began, without that round's own bytes.
#[derive(Debug, Clone, Copy, Default)]
struct Point {
    /// Time since the first reading.
    at: Duration,
    bytes: u64,
}

/// A time in which the counter stood still.
#[derive(Debug, Clone, Copy, Default)]
struct Gap {
    length: Duration,
    ended: Duration,
}

/// How long a round took and what it brought.
#[derive(Debug, Clone, Copy, Default)]
struct Pace {
    length: Duration,
    bytes: u64,
}

/// Turns repeated `downloaded` readings into a speed and a time left. Call
/// [`SpeedMeter::sample`] on a timer (e.g. every 100 ms to 1 s).
///
/// The speed is the bytes that arrived in the last few seconds divided by that
/// time, or by the time since they started arriving while that is shorter.
///
/// Connections add to the counter one write buffer at a time, and those that
/// started together write together. On a slow transfer the counter can stand
/// still for ten seconds and then rise by eight buffers. So the meter works in
/// rounds. A round begins with the first burst after a gap of the usual
/// length, and lasts until the next one begins. Its bytes count as arriving
/// evenly over it. The round still running is taken to be as long as the one
/// before. A steady transfer then reads steady wherever the window's ends fall.
///
/// The window is at least two rounds long. A silence that fills it is a stall,
/// with a speed of 0.
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    /// When the first reading was taken.
    origin: Option<Instant>,
    /// Starts of earlier rounds, oldest first. Never more than [`MAX_POINTS`].
    points: VecDeque<Point>,
    /// The start of the round still running. `None` before the first burst.
    round: Option<Point>,
    /// The last time the counter rose (or the first reading), and its value.
    latest: Point,
    /// The longest gap between bursts lately.
    usual_gap: Gap,
    /// The round before the one still running. For the first one, a guess from
    /// the wait before it, without bytes.
    pace: Pace,
    /// Whether the last reading saw a stall.
    stalled: bool,
    /// The last silence that was a stall, and the start of the round after it.
    stall: Option<(Gap, Point)>,
    /// When bytes started arriving, at first or after a stall. The time left
    /// does not look further back.
    flowing_since: Duration,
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
            round: None,
            latest: Point::default(),
            usual_gap: Gap::default(),
            pace: Pace::default(),
            stalled: false,
            stall: None,
            flowing_since: Duration::ZERO,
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
        let Some(round) = self.round else {
            return 0;
        };

        let window = (self.pace.length * 2).clamp(SPEED_WINDOW, LONGEST_WINDOW);
        self.stalled = now.saturating_sub(self.latest.at) >= window;
        self.speed = if self.stalled {
            0
        } else {
            // A round's bytes count until one round after they arrived. The
            // average is shorter by that much, so it is 0 when the window ends.
            let span = window.saturating_sub(self.pace.length).max(ETA_MIN);
            self.average(round, now, now.saturating_sub(span)).round() as u64
        };
        // Three times as long, so that one burst hardly moves the time left.
        let window = (window * 3).min(LONGEST_WINDOW);
        self.eta_speed = (now.saturating_sub(self.flowing_since) >= ETA_MIN).then(|| {
            self.average(
                round,
                now,
                now.saturating_sub(window).max(self.flowing_since),
            )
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
        // Rounds up, but a hair over a whole second is that second. Otherwise a
        // figure on the edge would flip back and forth.
        Some((left as f64 / speed - 0.1).ceil().max(0.0) as u64)
    }

    fn restart(&mut self, now: Instant, downloaded: u64) {
        // Keeps the ring's memory.
        let mut points = std::mem::take(&mut self.points);
        points.clear();
        *self = Self::with_points(points);
        self.origin = Some(now);
        self.latest.bytes = downloaded;
    }

    /// Notes that the counter rose to `bytes`.
    fn record(&mut self, now: Duration, bytes: u64) {
        let gap = Gap {
            length: now - self.latest.at,
            ended: now,
        };
        let next = Point {
            at: now,
            bytes: self.latest.bytes,
        };
        // A silence no reading saw is one in which the meter was not fed.
        let stalled = self.stalled && !self.join_second_stall(gap, next);
        match self.round {
            None => {
                self.usual_gap = gap;
                self.pace.length = gap.length.max(FIRST_ROUND);
                self.flowing_since = now;
                self.round = Some(next);
            }
            Some(round) if stalled => {
                // The round before the stall ended when it was due to, and the
                // pace stays what it was. The time left starts afresh.
                self.keep(round);
                self.keep(Point {
                    at: (round.at + self.pace.length).min(now),
                    bytes: next.bytes,
                });
                self.flowing_since = now;
                self.round = Some(next);
            }
            Some(round) if self.is_usual(gap) => {
                self.usual_gap = gap;
                self.pace = Pace {
                    length: now - round.at,
                    bytes: next.bytes - round.bytes,
                };
                let spaced = |p: &Point| round.at >= p.at + POINT_SPACING;
                if self.points.back().is_none_or(spaced) {
                    self.keep(round);
                }
                self.round = Some(next);
            }
            Some(_) => {}
        }
        self.latest = Point { at: now, bytes };
    }

    /// Whether the silence that just ended followed another one so closely
    /// that this is how the transfer runs now, and not a stall. If so, all
    /// that arrived between the two was one round.
    fn join_second_stall(&mut self, gap: Gap, next: Point) -> bool {
        let Some((before, start)) = self.stall.replace((gap, next)) else {
            return false;
        };
        if self.latest.at - before.ended > before.length {
            return false;
        }
        while self.points.back().is_some_and(|p| p.at >= start.at) {
            self.points.pop_back();
        }
        self.round = Some(start);
        true
    }

    /// Whether a gap is at least half the longest of late: readings a second
    /// apart see a gap of two seconds as anything from one to three. Any gap
    /// counts once bytes have arrived for twice the longest without another.
    fn is_usual(&self, gap: Gap) -> bool {
        let usual = self.usual_gap;
        gap.length * 2 >= usual.length || gap.ended - usual.ended > usual.length * 2
    }

    fn keep(&mut self, point: Point) {
        if self.points.len() == MAX_POINTS {
            self.points.pop_front();
        }
        self.points.push_back(point);
    }

    /// Bytes per second from `start` to `now`, or from when bytes started
    /// arriving if that is later. A stall in between counts.
    fn average(&self, round: Point, now: Duration, start: Duration) -> f64 {
        let since_round = now.saturating_sub(round.at);
        let Some(first) = self.points.front() else {
            let bytes = (self.latest.bytes - round.bytes) as f64;
            return bytes / self.pace.length.max(since_round).as_secs_f64();
        };
        let start = start.max(first.at);
        let bytes = self.bytes_at(round, now) - self.bytes_at(round, start);
        bytes / now.saturating_sub(start).as_secs_f64()
    }

    /// Bytes counted as arrived by `at`: on a straight line between the starts
    /// of rounds, and at the pace of the last round in the one still running.
    fn bytes_at(&self, round: Point, at: Duration) -> f64 {
        if at >= round.at {
            let into = (at - round.at).as_secs_f64();
            let due = self.pace.length.as_secs_f64();
            // It may already have run longer than the round before.
            let length = due.max((self.latest.at - round.at).as_secs_f64());
            let arrived = (self.latest.bytes - round.bytes) as f64;
            let expected = (self.pace.bytes as f64 * into / due).min(arrived);
            return round.bytes as f64 + expected.max(arrived * (into / length).min(1.0));
        }
        let mut after = round;
        for before in self.points.iter().rev() {
            if before.at <= at {
                let part = (at - before.at).as_secs_f64() / (after.at - before.at).as_secs_f64();
                return before.bytes as f64 + (after.bytes - before.bytes) as f64 * part;
            }
            after = *before;
        }
        after.bytes as f64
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
        // The 2000 new bytes count over the second that follows them.
        assert_eq!(m.sample(at(2), 3000), 1000);
        assert_eq!(m.sample(at(3), 5000), 1500);

        let p = Progress {
            downloaded: 5000,
            total: Some(20_000),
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
        assert!(m.latest.at - m.points[0].at >= LONGEST_WINDOW);
    }
}
