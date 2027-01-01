//! What is known of a server that turns requests away for now, for whoever
//! shows a download that waits.

use std::{
    sync::{Arc, Mutex, PoisonError},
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

/// Where the requests of one piece of work note that a server turns them away
/// ([`SendOptions::note_limits`]). Clones share the note.
///
/// There is one at a time, the latest. Any other answer and every failure of a
/// connection takes it back, so with several requests side by side it says
/// something only while nothing arrives.
///
/// [`SendOptions::note_limits`]: crate::SendOptions::note_limits
#[derive(Debug, Clone, Default)]
pub struct LimitNotes(Arc<Mutex<Option<Note>>>);

#[derive(Debug)]
struct Note {
    host: String,
    status: StatusCode,
    until: Instant,
}

impl LimitNotes {
    pub fn new() -> Self {
        Self::default()
    }

    /// The server that has turned away the latest request, if one has.
    pub fn now(&self) -> Option<Limiting> {
        let note = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        note.as_ref().map(|note| Limiting {
            host: note.host.clone(),
            status: note.status,
            wait: note.until.saturating_duration_since(Instant::now()),
        })
    }

    /// `url` was answered with `status`, and is asked again after `wait`.
    pub(crate) fn answered(&self, url: &Url, status: StatusCode, wait: Duration) {
        let host = url.host_str().filter(|_| is_overloaded(status));
        self.set(host.map(|host| Note {
            host: host.to_owned(),
            status,
            until: after(wait),
        }));
    }

    pub(crate) fn clear(&self) {
        self.set(None);
    }

    fn set(&self, note: Option<Note>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = note;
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
        let notes = LimitNotes::new();
        let url = Url::parse("http://files.example:8080/a?key=1").unwrap();
        assert_eq!(notes.now(), None);

        notes.answered(&url, StatusCode::TOO_MANY_REQUESTS, Duration::from_secs(20));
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

        notes.answered(&url, StatusCode::BAD_GATEWAY, Duration::ZERO);
        assert_eq!(notes.now(), None);
        notes.answered(&url, StatusCode::SERVICE_UNAVAILABLE, Duration::MAX);
        assert!(notes.now().unwrap().wait > Duration::from_secs(1_000_000));
        notes.clear();
        assert_eq!(notes.now(), None);
    }
}
