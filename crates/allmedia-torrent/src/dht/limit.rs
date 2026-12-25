//! How many queries are answered.
//!
//! The sender of a UDP packet can be made up. A small query with somebody
//! else's address brings that somebody a larger answer, so an open DHT node
//! could be used to flood others. The limits keep that not worth anyone's
//! while.

use std::collections::BTreeMap;
use std::net::SocketAddrV4;
use std::time::Duration;

/// The most queries of one address answered in one second. A node that looks
/// something up asks another one once.
pub const MAX_REPLIES_PER_ADDRESS: u32 = 10;

/// The most queries answered in one second in all.
pub const MAX_REPLIES: usize = 1_000;

const WINDOW: Duration = Duration::from_secs(1);

/// Counts the answers of the current second. It starts from nothing with
/// each second, so its size has an end: one entry for each answer at most.
#[derive(Debug, Default)]
pub(super) struct ReplyLimit {
    since: Duration,
    total: usize,
    counts: BTreeMap<SocketAddrV4, u32>,
}

impl ReplyLimit {
    /// True if a query of this address may be answered now; then it counts
    /// as answered.
    pub(super) fn admit(&mut self, address: SocketAddrV4, now: Duration) -> bool {
        if now.saturating_sub(self.since) >= WINDOW {
            self.since = now;
            self.total = 0;
            self.counts.clear();
        }
        if self.total >= MAX_REPLIES {
            return false;
        }
        let count = self.counts.entry(address).or_default();
        if *count >= MAX_REPLIES_PER_ADDRESS {
            return false;
        }
        *count += 1;
        self.total += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(n: usize) -> SocketAddrV4 {
        let [.., c, d] = n.to_be_bytes();
        format!("9.9.{c}.{d}:0").parse().unwrap()
    }

    #[test]
    fn an_address_gets_ten_answers_in_a_second() {
        let mut limit = ReplyLimit::default();
        let mut admitted = |now| (0..100).filter(|_| limit.admit(address(1), now)).count() as u32;
        assert_eq!(admitted(Duration::ZERO), MAX_REPLIES_PER_ADDRESS);
        assert_eq!(admitted(WINDOW - Duration::from_millis(1)), 0);
        assert_eq!(admitted(WINDOW), MAX_REPLIES_PER_ADDRESS);
        assert!(limit.admit(address(2), WINDOW));
    }

    #[test]
    fn all_together_get_a_thousand_and_take_no_more_room_than_that() {
        let mut limit = ReplyLimit::default();
        let admitted = (0..50_000)
            .filter(|n| limit.admit(address(*n), Duration::ZERO))
            .count();
        assert_eq!(admitted, MAX_REPLIES);
        assert_eq!(limit.counts.len(), MAX_REPLIES);
        assert!(limit.admit(address(1), WINDOW));
        assert_eq!(limit.counts.len(), 1);
    }
}
