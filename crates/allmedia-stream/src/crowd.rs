//! Servers that turn requests away with 429 or 503 and name no time, or only
//! short ones that led to nothing.
//!
//! As long as anything arrives, a request that was turned away is repeated: a
//! server may allow fewer connections than there are workers. One at a time
//! does that, in its [`Turn`], so that it is not a crowd that knocks. When
//! nothing arrives at all, a few such turns are all there is, for the whole
//! fetch and not for each piece.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::NetError;
use tokio::{sync::OwnedMutexGuard, time::Instant};

use crate::answer::LONGEST_RETRY_DELAY;

/// How many requests in a row, each of them repeated by
/// [`Net`](allmedia_net::Net), a server can turn away before the fetch ends.
/// They count for all pieces together, and from the last byte on that any of
/// them got.
const CYCLES: u32 = 3;

/// The right to ask a server again that turned a request away. Dropped as soon
/// as there is an answer.
pub(crate) type Turn = OwnedMutexGuard<()>;

#[derive(Debug, Default)]
pub(crate) struct Crowd {
    turn: Arc<tokio::sync::Mutex<()>>,
    row: Mutex<Row>,
    received: AtomicU64,
    receiving: AtomicUsize,
}

/// The requests that were turned away in a row.
#[derive(Debug, Default)]
struct Row {
    /// Since one of those that had their turn was answered.
    refusals: u32,
    /// Since the last byte.
    fruitless: u32,
    /// What had been received then.
    received: u64,
    /// The server said itself that it is not to be asked before this.
    not_before: Option<Instant>,
}

impl Crowd {
    /// A request was turned away with `answer`. `had_turn`: it was the one that
    /// was sent for all. Returns whether that was once too often, for somebody
    /// who repeats a request `retries` times.
    pub(crate) fn refused(&self, had_turn: bool, retries: u32, answer: &NetError) -> bool {
        let received = self.received.load(Ordering::SeqCst);
        let is_receiving = self.receiving.load(Ordering::SeqCst) > 0;
        let mut row = self.row();
        // The first refusals come side by side and are one.
        if had_turn || row.refusals == 0 {
            row.refusals = row.refusals.saturating_add(1);
        }
        row.not_before = (answer.retry_after()).and_then(|wait| Instant::now().checked_add(wait));
        if is_receiving || row.received != received {
            row.received = received;
            row.fruitless = 0;
        }
        if !is_receiving && (had_turn || row.fruitless == 0) {
            row.fruitless += 1;
        }
        row.fruitless >= CYCLES.min(retries.saturating_add(1))
    }

    /// Waits until it is this one's turn to ask again, and then for as long as
    /// the server should be left alone: `delay`, doubled with every refusal.
    pub(crate) async fn turn(&self, delay: Duration) -> Turn {
        let turn = Arc::clone(&self.turn).lock_owned().await;
        let (pause, not_before) = {
            let row = self.row();
            let doubled = 2u32.saturating_pow(row.refusals.saturating_sub(1));
            (delay.saturating_mul(doubled), row.not_before)
        };
        let until = Instant::now() + pause.min(LONGEST_RETRY_DELAY);
        tokio::time::sleep_until(not_before.map_or(until, |time| time.max(until))).await;
        turn
    }

    /// One that had its turn was answered: the next may ask.
    pub(crate) fn served(&self, turn: Option<Turn>) {
        if turn.is_some() {
            self.row().refusals = 0;
        }
    }

    /// An answer is being received for as long as this lives.
    pub(crate) fn receive(&self) -> Receiving<'_> {
        self.receiving.fetch_add(1, Ordering::SeqCst);
        Receiving(self)
    }

    fn row(&self) -> MutexGuard<'_, Row> {
        self.row.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One answer on its way.
#[derive(Debug)]
pub(crate) struct Receiving<'a>(&'a Crowd);

impl Receiving<'_> {
    /// So many bytes more.
    pub(crate) fn add(&self, bytes: usize) {
        self.0.received.fetch_add(bytes as u64, Ordering::SeqCst);
    }
}

impl Drop for Receiving<'_> {
    fn drop(&mut self) {
        self.0.receiving.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::StatusCode;

    use super::*;

    fn answer(retry_after: Option<u64>) -> NetError {
        NetError::Status {
            status: StatusCode::TOO_MANY_REQUESTS,
            url: Box::new("http://media.example/".parse().expect("a url")),
            retry_after: retry_after.map(Duration::from_secs),
        }
    }

    #[test]
    fn refusals_count_only_while_nothing_arrives() {
        let crowd = Crowd::default();
        // Side by side, and then one after the other.
        assert!(!crowd.refused(false, 6, &answer(None)));
        assert!(!crowd.refused(false, 6, &answer(None)));
        assert!(!crowd.refused(false, 6, &answer(None)));
        assert!(!crowd.refused(true, 6, &answer(None)));
        crowd.receive().add(1);
        assert!(!crowd.refused(true, 6, &answer(None)));
        let receiving = crowd.receive();
        for _ in 0..20 {
            assert!(!crowd.refused(true, 6, &answer(None)));
        }
        drop(receiving);
        assert!(!crowd.refused(true, 6, &answer(None)));
        assert!(!crowd.refused(true, 6, &answer(None)));
        assert!(crowd.refused(true, 6, &answer(None)));
        // No more often than the caller wants at all.
        assert!(Crowd::default().refused(false, 0, &answer(None)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_comes_later_every_time_and_not_before_the_server_says() {
        let crowd = Crowd::default();
        let delay = Duration::from_millis(250);
        let mut waits = Vec::new();
        for (had_turn, asked) in [(false, None), (true, None), (true, Some(20)), (true, None)] {
            crowd.refused(had_turn, 6, &answer(asked));
            let begun = Instant::now();
            let turn = crowd.turn(delay).await;
            waits.push(begun.elapsed().as_millis());
            drop(turn);
        }
        assert_eq!(waits, [250, 500, 20_000, 2000]);

        // One at a time, and from the start again once there was an answer.
        let turn = crowd.turn(Duration::ZERO).await;
        let next = tokio::time::timeout(Duration::from_secs(60), crowd.turn(delay));
        assert!(next.await.is_err());
        crowd.served(Some(turn));
        crowd.refused(false, 6, &answer(None));
        let begun = Instant::now();
        let _turn = crowd.turn(delay).await;
        assert_eq!(begun.elapsed(), delay);
    }
}
