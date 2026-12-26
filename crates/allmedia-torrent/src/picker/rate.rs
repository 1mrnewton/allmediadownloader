//! How fast bytes come or go.

use std::time::Duration;

/// Bytes per second over the last `SECONDS` seconds, the running one
/// included.
///
/// It keeps one sum for each second. Times come from the caller and are
/// counted from any fixed moment; one that lies before the last one counts
/// as the last one.
#[derive(Debug, Clone)]
pub(super) struct Rate<const SECONDS: usize> {
    /// The bytes of second `s` are in `sums[s % SECONDS]`.
    sums: [u64; SECONDS],
    /// When the first bytes came.
    first: Option<Duration>,
    /// The latest time heard of.
    latest: Duration,
}

impl<const SECONDS: usize> Rate<SECONDS> {
    pub(super) fn new() -> Self {
        Self {
            sums: [0; SECONDS],
            first: None,
            latest: Duration::ZERO,
        }
    }

    /// Clears the seconds that have passed out of the window.
    fn advance(&mut self, now: Duration) {
        let (last, second) = (self.latest.as_secs(), now.as_secs());
        for passed in (last..second).take(SECONDS) {
            self.sums[((passed + 1) % SECONDS as u64) as usize] = 0;
        }
        self.latest = self.latest.max(now);
    }

    pub(super) fn add(&mut self, bytes: u64, now: Duration) {
        self.advance(now);
        self.first.get_or_insert(self.latest);
        let sum = &mut self.sums[(self.latest.as_secs() % SECONDS as u64) as usize];
        *sum = sum.saturating_add(bytes);
    }

    pub(super) fn per_second(&self, now: Duration) -> u64 {
        let Some(first) = self.first else {
            return 0;
        };
        let mut current = self.clone();
        current.advance(now);
        let latest = current.latest;
        let window = Duration::from_secs((latest.as_secs() + 1).saturating_sub(SECONDS as u64));
        // Less than a second says little about a second: a single block
        // would look like a fast peer.
        let span = (latest - window.max(first)).max(Duration::from_secs(1));
        let bytes: u128 = current.sums.iter().map(|sum| u128::from(*sum)).sum();
        u64::try_from(bytes * 1000 / span.as_millis()).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_steady_flow_is_measured_as_it_is() {
        let mut rate = Rate::<5>::new();
        assert_eq!(rate.per_second(ms(500)), 0);
        for tick in 0..200 {
            rate.add(1000, ms(7300 + tick * 100));
        }
        let speed = rate.per_second(ms(7300 + 200 * 100));
        assert!((9_800..=10_200).contains(&speed), "{speed}");
    }

    #[test]
    fn the_first_second_counts_as_a_whole_one() {
        let mut rate = Rate::<5>::new();
        rate.add(16_384, ms(90_000));
        assert_eq!(rate.per_second(ms(90_010)), 16_384);
        assert_eq!(rate.per_second(ms(92_000)), 8_192);
    }

    #[test]
    fn what_is_long_ago_does_not_count() {
        let mut rate = Rate::<5>::new();
        rate.add(5_000, ms(1_000));
        assert!(rate.per_second(ms(5_999)) > 0);
        assert_eq!(rate.per_second(ms(6_000)), 0);
        rate.add(5_000, ms(6_100));
        assert_eq!(rate.per_second(ms(6_000_000)), 0);
    }

    #[test]
    fn a_clock_that_goes_back_does_no_harm() {
        let mut rate = Rate::<5>::new();
        rate.add(1_000, ms(10_000));
        rate.add(1_000, ms(3_000));
        assert_eq!(rate.per_second(ms(0)), 2_000);
    }
}
