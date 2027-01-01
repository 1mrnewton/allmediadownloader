//! What is known of a server that turns requests away for now, for whoever
//! shows a download that waits.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use reqwest::StatusCode;
use tokio::time::Instant;
use url::Url;

/// A server that turned a request away with 429 or 503.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limiting {
    /// Its name, without the port.
    pub host: String,
    /// 429: there were too many requests. 503: it has too much to do.
    pub status: StatusCode,
    /// How long it is from now until it is asked again. Zero while it is
    /// being asked.
    pub wait: Duration,
}

/// Where a client notes that a server turns requests away. Clones share the
/// note. There is one at a time, the latest.
#[derive(Debug, Clone, Default)]
pub(crate) struct LimitNotes(Arc<Mutex<Notes>>);

#[derive(Debug, Default)]
struct Notes {
    latest: Option<Note>,
    /// How many requests get what they asked for right now.
    served: usize,
}

#[derive(Debug)]
struct Note {
    host: String,
    status: StatusCode,
    until: Instant,
}

impl LimitNotes {
    /// See [`Net::limited`](crate::Net::limited).
    pub(crate) fn now(&self) -> Option<Limiting> {
        let notes = self.notes();
        let note = notes.latest.as_ref().filter(|_| notes.served == 0)?;
        Some(Limiting {
            host: note.host.clone(),
            status: note.status,
            wait: note.until.saturating_duration_since(Instant::now()),
        })
    }

    /// `url` was answered with `status`, and is asked again after `wait`.
    /// `None`: nobody waits to ask again.
    pub(crate) fn answered(&self, url: &Url, status: StatusCode, wait: Option<Duration>) {
        let host = url.host_str().filter(|_| is_overloaded(status));
        self.notes().latest = host.zip(wait).map(|(host, wait)| Note {
            host: host.to_owned(),
            status,
            until: after(wait),
        });
    }

    pub(crate) fn clear(&self) {
        self.notes().latest = None;
    }

    /// A request gets what it asked for, for as long as this lives.
    pub(crate) fn serve(&self) -> Served {
        self.notes().served += 1;
        Served(self.clone())
    }

    fn notes(&self) -> MutexGuard<'_, Notes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One answer on its way.
#[derive(Debug)]
pub(crate) struct Served(LimitNotes);

impl Drop for Served {
    fn drop(&mut self) {
        let mut notes = self.0.notes();
        notes.served -= 1;
        // Of a refusal from before that nobody waits for any more there is
        // nothing to tell.
        let now = Instant::now();
        notes.latest.take_if(|note| note.until <= now);
    }
}

/// Whether a server says with this status that it is asked too much.
fn is_overloaded(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    )
}

/// The moment `wait` from now. A server can ask for any number of seconds, and
/// one that no clock can hold is as good as a year.
fn after(wait: Duration) -> Instant {
    const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);
    Instant::now() + wait.min(YEAR)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_note_counts_down_until_another_answer_comes() {
        let notes = LimitNotes::default();
        let url = Url::parse("http://files.example:8080/a?key=1").unwrap();
        assert_eq!(notes.now(), None);

        notes.answered(
            &url,
            StatusCode::TOO_MANY_REQUESTS,
            Some(Duration::from_secs(20)),
        );
        let noted = |wait| Limiting {
            host: "files.example".into(),
            status: StatusCode::TOO_MANY_REQUESTS,
            wait: Duration::from_secs(wait),
        };
        assert_eq!(notes.now(), Some(noted(20)));
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(notes.clone().now(), Some(noted(5)));
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(notes.now(), Some(noted(0)));

        notes.answered(&url, StatusCode::BAD_GATEWAY, Some(Duration::ZERO));
        assert_eq!(notes.now(), None);
        notes.answered(&url, StatusCode::SERVICE_UNAVAILABLE, Some(Duration::MAX));
        assert!(notes.now().unwrap().wait > Duration::from_secs(1_000_000));
        notes.clear();
        assert_eq!(notes.now(), None);
    }

    #[test]
    fn a_refusal_that_nobody_waits_for_is_not_noted() {
        let notes = LimitNotes::default();
        let url = Url::parse("http://files.example/a").unwrap();
        let refused = |wait| notes.answered(&url, StatusCode::TOO_MANY_REQUESTS, wait);
        refused(Some(Duration::from_secs(20)));
        refused(None);
        assert_eq!(notes.now(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_told_while_a_request_is_served() {
        let notes = LimitNotes::default();
        let url = Url::parse("http://files.example/a").unwrap();
        let refused = |wait| {
            let wait = Some(Duration::from_secs(wait));
            notes.answered(&url, StatusCode::TOO_MANY_REQUESTS, wait);
        };
        let (first, second) = (notes.serve(), notes.serve());
        refused(20);
        drop(first);
        assert_eq!(notes.now(), None);
        // The one that was refused still waits.
        tokio::time::advance(Duration::from_secs(5)).await;
        drop(second);
        assert_eq!(notes.now().unwrap().wait, Duration::from_secs(15));

        // What was refused has gone on, or has been given up.
        let served = notes.serve();
        refused(0);
        drop(served);
        assert_eq!(notes.now(), None);
    }
}
