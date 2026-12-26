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
    use std::{future::Future, pin::pin};

    use super::*;

    /// Bytes per second. What passes under it is measured in days, so a test
    /// that sees it wait does not depend on the machine's speed.
    const SLOW: u64 = 1;
    const MANY: u64 = 1_000_000;

    /// Whether `wait` is over by now.
    async fn is_over(wait: &mut (impl Future<Output = ()> + Unpin)) -> bool {
        tokio::select! {
            biased;
            () = wait => true,
            () = std::future::ready(()) => false,
        }
    }

    #[tokio::test]
    async fn the_tighter_of_the_two_limits_holds() {
        for (global, own) in [(SLOW, 0), (0, SLOW), (SLOW, SLOW)] {
            let (global, own) = (RateLimiter::new(global), RateLimiter::new(own));
            let limit = SharedLimit::new(&global, &own);
            let mut wait = pin!(limit.consume(MANY));
            assert!(!is_over(&mut wait).await, "{global:?} {own:?}");
            // It waits for that limit, and for nothing else.
            for limiter in [&global, &own] {
                let is_last = global.rate() + own.rate() == limiter.rate();
                limiter.set_rate(0);
                assert_eq!(is_over(&mut wait).await, is_last, "{global:?} {own:?}");
                if is_last {
                    break;
                }
            }
        }
        let limit = SharedLimit::new(&RateLimiter::unlimited(), &RateLimiter::unlimited());
        assert!(is_over(&mut pin!(limit.consume(MANY))).await);
    }

    /// How many the limit is divided between.
    fn shares(limiter: &RateLimiter) -> usize {
        format!("{limiter:?}").matches("Member {").count()
    }

    #[tokio::test]
    async fn a_dropped_stream_gives_its_part_back() {
        let global = RateLimiter::new(SLOW);
        let gone = SharedLimit::new(&global, &RateLimiter::unlimited());
        let stays = SharedLimit::new(&global, &RateLimiter::unlimited());
        // One each, whatever number of pieces are on their way.
        {
            let mut pieces = [gone.consume(MANY), gone.consume(MANY), stays.consume(MANY)];
            for piece in &mut pieces {
                assert!(!is_over(piece).await);
            }
            assert_eq!(shares(&global), 2);
        }
        drop(gone);
        assert_eq!(shares(&global), 1);
        drop(stays);
        assert_eq!(shares(&global), 0);
    }
}
