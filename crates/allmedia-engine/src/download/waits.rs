//! What connections wait for, and for how long.

use std::time::Duration;

use tokio::sync::watch;

use super::shared::{Shared, Signal};
use crate::EngineError;

/// How long to wait before retry number `failures` (1 = the first): the
/// base delay, doubled for each further failure in a row, at most 32 times.
pub(super) fn retry_wait(base: Duration, failures: u32) -> Duration {
    base * 2u32.pow(failures.clamp(1, 6) - 1)
}

/// The wait a server has asked for that turned a request away. One that is too
/// long to sit out doesn't get here.
pub(super) fn asked_wait(e: &EngineError) -> Duration {
    match e {
        EngineError::Net(e) => e.retry_after().unwrap_or_default(),
        _ => Duration::ZERO,
    }
}

/// Resolves once the download is paused or aborted. Drops the watch guard
/// immediately so the future stays `Send`.
pub(super) async fn stopped(rx: &mut watch::Receiver<Signal>) {
    let _ = rx.wait_for(|s| *s != Signal::Run).await.map(|_| ());
}

/// Resolves once the table has no range left that another connection could
/// take.
pub(super) async fn nothing_to_claim(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|claimable| !*claimable).await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Resolves when the watched value changes.
pub(super) async fn changed<T>(rx: &mut watch::Receiver<T>) {
    if rx.changed().await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Resolves while the source is being asked for a fresh link.
pub(super) async fn asking_for_a_link(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|refreshing| *refreshing).await.is_err() {
        // The download is gone, and so is whoever would have waited.
        std::future::pending::<()>().await;
    }
}

/// Sleeps, but wakes early on pause/abort, and when the server wants no more
/// requests. Returns `true` if stopped.
pub(super) async fn wait_or_stop(shared: &Shared, wait: Duration) -> bool {
    let mut rx = shared.signal.subscribe();
    tokio::select! {
        _ = tokio::time::sleep(wait) => false,
        _ = stopped(&mut rx) => true,
        _ = shared.limits.closed() => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_waits_double_up_to_a_cap() {
        let base = Duration::from_millis(500);
        let waits: Vec<u64> = (1..=8)
            .map(|n| retry_wait(base, n).as_millis() as u64)
            .collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 16000, 16000, 16000]);
        assert_eq!(retry_wait(Duration::from_millis(10), 3).as_millis(), 40);
    }
}
