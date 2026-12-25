//! Points in time as milliseconds since 1970, which is what cookies count
//! from.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The end of the year 9999: past every date a cookie has, and still a
/// `SystemTime` on every system.
pub(crate) const MAX: u64 = 253_402_300_799_999;

pub(crate) fn to_millis(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).map_or(MAX, |millis| millis.min(MAX))
}

pub(crate) fn from_millis(millis: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis.min(MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_go_both_ways_and_stay_in_range() {
        for millis in [0, 1, 1_798_195_200_123, MAX] {
            assert_eq!(to_millis(from_millis(millis)), millis);
        }
        assert_eq!(to_millis(UNIX_EPOCH - Duration::from_secs(1)), 0);
        assert_eq!(to_millis(from_millis(u64::MAX)), MAX);
    }
}
