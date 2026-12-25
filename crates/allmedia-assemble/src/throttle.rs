//! The engine's speed limits, for a stream.

use allmedia_engine::{RateLimiter, RateShare};
use allmedia_stream::{BoxFuture, Throttle};

/// Puts a stream under the limits the engine's own downloads are under: an
/// even part of the engine-wide one, and the assembly's own.
///
/// It holds one share for as long as it lives, whatever number of pieces the
/// stream fetches at the same time. Dropping it gives the share back to the
/// downloads that still run.
#[derive(Debug)]
pub(crate) struct SharedLimit {
    global: RateShare,
    own: RateLimiter,
}

impl SharedLimit {
    pub(crate) fn new(global: &RateLimiter, own: &RateLimiter) -> Self {
        Self {
            global: global.share(),
            own: own.clone(),
        }
    }
}

impl Throttle for SharedLimit {
    fn consume(&self, bytes: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            tokio::join!(self.global.consume(bytes), self.own.consume(bytes));
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// The seconds two streams' worth of traffic takes to pass.
    async fn seconds(global: u64, own: u64, bytes: u64) -> f64 {
        let global = RateLimiter::new(global);
        let limit = SharedLimit::new(&global, &RateLimiter::new(own));
        let start = Instant::now();
        for _ in 0..10 {
            limit.consume(bytes / 10).await;
        }
        start.elapsed().as_secs_f64()
    }

    #[tokio::test]
    async fn the_tighter_of_the_two_limits_holds() {
        // Half a second at 100 kB/s, less the burst that passes at once.
        assert!(seconds(100_000, 0, 50_000).await > 0.2);
        assert!(seconds(0, 100_000, 50_000).await > 0.2);
        assert!(seconds(0, 0, 50_000).await < 0.1);
    }

    #[tokio::test]
    async fn a_dropped_stream_gives_its_part_back() {
        let global = RateLimiter::new(100_000);
        let gone = SharedLimit::new(&global, &RateLimiter::unlimited());
        let stays = SharedLimit::new(&global, &RateLimiter::unlimited());
        drop(gone);
        let start = Instant::now();
        stays.consume(60_000).await;
        // On its own it gets all of the limit: 0.6 s, not 1.2.
        assert!(start.elapsed() < Duration::from_millis(1000));
    }
}
