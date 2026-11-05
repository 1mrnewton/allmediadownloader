use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// A token-bucket speed limit in bytes per second, shared by every connection
/// that holds a clone. `0` means unlimited. The rate can change while
/// downloads run (the UI's speed slider).
///
/// Bursts are capped at a quarter second of traffic, so a limit kicks in
/// right away instead of after a large initial burst.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<Bucket>>,
}

#[derive(Debug)]
struct Bucket {
    rate: u64,
    /// Can go negative: a big chunk is let through, then the caller waits off
    /// the debt. That keeps reads simple (we never split a chunk).
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Bucket {
                rate: bytes_per_sec,
                tokens: 0.0,
                last: Instant::now(),
            })),
        }
    }

    pub fn unlimited() -> Self {
        Self::new(0)
    }

    pub fn rate(&self) -> u64 {
        self.lock().rate
    }

    pub fn set_rate(&self, bytes_per_sec: u64) {
        let mut b = self.lock();
        b.rate = bytes_per_sec;
        b.tokens = b.tokens.min(Self::burst(bytes_per_sec));
    }

    /// Accounts for `bytes` just received and waits as long as needed to stay
    /// under the limit.
    pub async fn consume(&self, bytes: u64) {
        let wait = self.debit(bytes, Instant::now());
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Takes `bytes` from the bucket and returns how long the caller must wait.
    fn debit(&self, bytes: u64, now: Instant) -> Duration {
        let mut b = self.lock();
        if b.rate == 0 {
            b.last = now;
            return Duration::ZERO;
        }
        let rate = b.rate as f64;
        let elapsed = now.saturating_duration_since(b.last).as_secs_f64();
        b.tokens = (b.tokens + elapsed * rate).min(Self::burst(b.rate));
        b.last = now;
        b.tokens -= bytes as f64;
        if b.tokens >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-b.tokens / rate)
        }
    }

    fn burst(rate: u64) -> f64 {
        rate as f64 / 4.0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Bucket> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::unlimited()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_never_waits() {
        let r = RateLimiter::unlimited();
        assert_eq!(r.debit(u64::MAX / 2, Instant::now()), Duration::ZERO);
    }

    #[test]
    fn waits_off_debt_at_the_set_rate() {
        // t0 before the bucket's own clock, so no time passes in between
        // (on a busy machine even a millisecond would add tokens).
        let t0 = Instant::now();
        let r = RateLimiter::new(1000);
        r.debit(0, t0);
        // Empty bucket: 500 bytes at 1000 B/s → wait 0.5 s.
        let w = r.debit(500, t0);
        assert!((w.as_secs_f64() - 0.5).abs() < 1e-6, "{w:?}");
    }

    #[test]
    fn refills_over_time_up_to_burst() {
        let r = RateLimiter::new(1000);
        let t0 = Instant::now();
        r.debit(0, t0);
        // 10 s idle refills only up to the 250-byte burst.
        let w = r.debit(250, t0 + Duration::from_secs(10));
        assert_eq!(w, Duration::ZERO);
        let w = r.debit(100, t0 + Duration::from_secs(10));
        assert!((w.as_secs_f64() - 0.1).abs() < 1e-6, "{w:?}");
    }

    #[test]
    fn rate_can_change_live() {
        let r = RateLimiter::new(1000);
        r.set_rate(0);
        assert_eq!(r.debit(1_000_000, Instant::now()), Duration::ZERO);
        assert_eq!(r.rate(), 0);
    }
}
