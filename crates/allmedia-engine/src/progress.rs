use std::time::Instant;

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

/// Turns repeated `downloaded` readings into a smoothed speed. Call
/// [`SpeedMeter::sample`] on a timer (e.g. every 100–500 ms).
#[derive(Debug, Clone)]
pub struct SpeedMeter {
    last: Option<(Instant, u64)>,
    bps: f64,
    /// Weight of the newest sample, 0..=1. Lower is smoother.
    alpha: f64,
}

impl SpeedMeter {
    pub fn new() -> Self {
        Self {
            last: None,
            bps: 0.0,
            alpha: 0.3,
        }
    }

    /// Feeds a reading and returns the smoothed speed in bytes per second.
    pub fn sample(&mut self, now: Instant, downloaded: u64) -> u64 {
        if let Some((t, bytes)) = self.last {
            let dt = now.saturating_duration_since(t).as_secs_f64();
            if dt > 0.0 {
                let instant = downloaded.saturating_sub(bytes) as f64 / dt;
                self.bps = if self.bps == 0.0 {
                    instant
                } else {
                    self.alpha * instant + (1.0 - self.alpha) * self.bps
                };
            }
        }
        self.last = Some((now, downloaded));
        self.bps as u64
    }

    /// Seconds left at the current speed.
    pub fn eta_secs(&self, progress: &Progress) -> Option<u64> {
        let total = progress.total?;
        let bps = self.bps as u64;
        if bps == 0 {
            return None;
        }
        Some(total.saturating_sub(progress.downloaded).div_ceil(bps))
    }
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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

    #[test]
    fn speed_smooths_and_gives_eta() {
        let mut m = SpeedMeter::new();
        let t0 = Instant::now();
        assert_eq!(m.sample(t0, 0), 0);
        assert_eq!(m.sample(t0 + Duration::from_secs(1), 1000), 1000);
        // A sudden jump to 2000 B/s moves the average only part of the way.
        let s = m.sample(t0 + Duration::from_secs(2), 3000);
        assert!(s > 1000 && s < 2000, "{s}");

        let p = Progress {
            downloaded: 3000,
            total: Some(3000 + s * 10),
            connections: 1,
        };
        assert_eq!(m.eta_secs(&p), Some(10));
    }
}
