//! What one download knows of a server that gives it nothing for now, and when
//! it stops asking.
//!
//! A server can say with `Retry-After` how long it wants to be left alone. Up
//! to a length that is for [`Net`] to say
//! ([`RetryPolicy::max_delay`](allmedia_net::RetryPolicy::max_delay)) that is
//! sat out below. One that asks for more is [closed](Limits::close) until
//! then: a connection that gets data goes on, and no other is opened.
//!
//! One that names no time is asked again as often as [`CYCLES`] says, for as
//! long as nothing at all arrives.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use allmedia_net::{LimitNotes, Net, NetError, Url};
use tokio::{sync::watch, time::Instant};

use crate::EngineError;

/// How many requests in a row, each of them repeated by [`Net`], a server can
/// turn away with 429 or 503 before the download ends. They count for all its
/// connections together, and from the last byte on that any of them got.
pub(crate) const CYCLES: u32 = 3;

/// An end of time for a wait that no clock can hold.
const YEAR: Duration = Duration::from_secs(365 * 24 * 60 * 60);

#[derive(Debug, Default)]
pub(crate) struct Limits {
    state: watch::Sender<State>,
    fruitless: Mutex<Fruitless>,
    /// What [`Net`] is waiting for at the moment.
    pub(crate) notes: LimitNotes,
}

#[derive(Debug, Default)]
struct State {
    /// The server the download asks now.
    at: Option<Server>,
    closed: Vec<Closed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Server {
    host: String,
    port: Option<u16>,
}

impl Server {
    fn of(url: &Url) -> Option<Self> {
        Some(Self {
            host: url.host_str()?.to_owned(),
            port: url.port_or_known_default(),
        })
    }
}

/// A server that is not asked any more, until the time it has named.
#[derive(Debug)]
struct Closed {
    server: Server,
    until: Instant,
    /// What it said.
    answer: NetError,
}

/// The requests in a row that brought nothing.
#[derive(Debug, Default)]
struct Fruitless {
    cycles: u32,
    /// What the download had then.
    downloaded: u64,
}

impl State {
    fn is_closed(&self) -> bool {
        let now = Instant::now();
        self.closed
            .iter()
            .any(|closed| Some(&closed.server) == self.at.as_ref() && closed.until > now)
    }
}

impl Limits {
    /// The download asks for `url` from now on.
    pub(crate) fn ask(&self, url: &Url) {
        self.state.send_modify(|state| state.at = Server::of(url));
    }

    /// The server of `asked` wants to be left alone for `wait`, which was its
    /// `answer`.
    pub(crate) fn close(&self, asked: &Url, answer: NetError, wait: Duration) {
        let Some(server) = Server::of(asked) else {
            return;
        };
        let until = Instant::now() + wait.min(YEAR);
        self.state.send_modify(|state| {
            let known = state.closed.iter().find(|closed| closed.server == server);
            // Several connections are told the same. The longest counts.
            if known.is_some_and(|known| known.until > until) {
                return;
            }
            state.closed.retain(|closed| closed.server != server);
            state.closed.push(Closed {
                server,
                until,
                answer,
            });
        });
    }

    /// Whether the download's server wants to be left alone now.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.borrow().is_closed()
    }

    /// Resolves when it does.
    pub(crate) async fn closed(&self) {
        let mut state = self.state.subscribe();
        // An error can't come: this has the sender.
        let _ = state.wait_for(State::is_closed).await;
    }

    /// How a download ends whose server wants to be left alone, now that no
    /// connection gets anything from it any more. `None`: it doesn't, or the
    /// time is over.
    pub(crate) fn end(&self) -> Option<EngineError> {
        let mut ended = None;
        self.state.send_if_modified(|state| {
            if state.is_closed() {
                let at = state.at.as_ref();
                let here = |closed: &Closed| Some(&closed.server) == at;
                ended = (state.closed.iter().position(here)).map(|i| state.closed.remove(i));
            }
            false
        });
        ended.map(|closed| EngineError::RateLimited {
            wait: Some(closed.until.saturating_duration_since(Instant::now())),
            answer: closed.answer,
        })
    }

    /// The server turned a request away, with nobody else at work. Whether that
    /// is once too often, for a download that has so many bytes.
    pub(crate) fn is_over(&self, downloaded: u64) -> bool {
        let mut fruitless = self.fruitless();
        if fruitless.downloaded != downloaded {
            *fruitless = Fruitless {
                cycles: 0,
                downloaded,
            };
        }
        fruitless.cycles += 1;
        fruitless.cycles >= CYCLES
    }

    fn fruitless(&self) -> MutexGuard<'_, Fruitless> {
        self.fruitless
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// How long the server behind this failure wants to be left alone, if that is
/// too long to sit it out.
pub(crate) fn long_wait(net: &Net, e: &NetError) -> Option<Duration> {
    let is_for_now = allmedia_net::RetryPolicy::is_retryable_status(e.status()?);
    e.retry_after()
        .filter(|wait| is_for_now && !net.sits_out(*wait))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_net::StatusCode;

    use super::*;

    fn url(link: &str) -> Url {
        Url::parse(link).unwrap()
    }

    fn answer(at: &Url) -> NetError {
        NetError::Status {
            status: StatusCode::TOO_MANY_REQUESTS,
            url: Box::new(at.clone()),
            retry_after: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_is_closed_for_as_long_as_it_says_and_no_other_is() {
        let limits = Limits::default();
        let (here, there) = (url("http://a.example/1"), url("http://a.example:81/1"));
        limits.ask(&here);
        limits.close(&here, answer(&here), Duration::from_secs(60));
        limits.close(&here, answer(&here), Duration::from_secs(40));
        assert!(limits.is_closed());
        limits.closed().await;

        // A fresh link can lead somewhere else, and back.
        limits.ask(&there);
        assert!(!limits.is_closed() && limits.end().is_none());
        limits.ask(&url("http://a.example/2"));
        tokio::time::advance(Duration::from_secs(50)).await;
        assert!(limits.is_closed());
        tokio::time::advance(Duration::from_secs(10)).await;
        assert!(!limits.is_closed() && limits.end().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_end_says_how_much_of_the_wait_is_left() {
        let limits = Limits::default();
        let here = url("http://a.example/1");
        limits.ask(&here);
        for (asked, left) in [
            (Duration::from_secs(3600), Duration::from_secs(3500)),
            (Duration::MAX, YEAR - Duration::from_secs(100)),
        ] {
            limits.close(&here, answer(&here), asked);
            tokio::time::advance(Duration::from_secs(100)).await;
            match limits.end() {
                Some(EngineError::RateLimited { wait, .. }) => assert_eq!(wait, Some(left)),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn the_third_time_without_a_new_byte_is_once_too_often() {
        let limits = Limits::default();
        assert!(!limits.is_over(0) && !limits.is_over(0) && limits.is_over(0));
        let limits = Limits::default();
        assert!(!limits.is_over(0) && !limits.is_over(0));
        assert!(!limits.is_over(5) && !limits.is_over(5) && limits.is_over(5));
    }
}
