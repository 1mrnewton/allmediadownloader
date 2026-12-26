//! Which versions of HTTP a server has, as far as its answers have told.
//!
//! Parts of a file that are fetched side by side need a connection each
//! ([`SendOptions::file_part`](crate::SendOptions::file_part)). What that
//! takes depends on the server. This remembers it for each origin.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

use reqwest::Version;
use url::Origin;

/// How long a server that hangs up on HTTP/1.1 is not asked with it again.
/// Most that do so allow no more connections just then.
const SPARED: Duration = Duration::from_secs(5 * 60);

/// How a server turned down a request that offered nothing but HTTP/1.1, and
/// then answered the same over HTTP/2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum No {
    /// It said that the version is the reason.
    Said,
    /// The connection failed. That can have any reason.
    HungUp,
}

/// What is known of a server that is offered nothing but HTTP/1.1.
#[derive(Debug, Clone, Copy, Default)]
enum Http1 {
    #[default]
    Unknown,
    /// It has answered. A failure after that is about something else.
    Works,
    Refused,
    HungUp(Instant),
}

/// What is known of one server.
#[derive(Debug, Clone, Copy, Default)]
struct Server {
    /// It was offered HTTP/2 and took HTTP/1.1.
    takes_http1: bool,
    http1: Http1,
}

#[derive(Debug, Default)]
pub(crate) struct Versions(Mutex<HashMap<Origin, Server>>);

impl Versions {
    fn servers(&self) -> MutexGuard<'_, HashMap<Origin, Server>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a part of a file has to be asked for with HTTP/1.1 alone to get
    /// a connection of its own, and that may work.
    ///
    /// `false` where the server takes HTTP/1.1 anyway: over that, no two
    /// requests share a connection. The client that offers both then has one
    /// open from the first look at the file. A second client can't use it, and
    /// would open one more than the server may allow.
    pub(crate) fn is_worth_insisting(&self, origin: &Origin, now: Instant) -> bool {
        let server = self.servers().get(origin).copied().unwrap_or_default();
        !server.takes_http1
            && match server.http1 {
                Http1::Unknown | Http1::Works => true,
                Http1::Refused => false,
                Http1::HungUp(at) => now.saturating_duration_since(at) >= SPARED,
            }
    }

    /// The server was offered HTTP/2 and HTTP/1.1 and answered with `version`.
    pub(crate) fn chose(&self, origin: Origin, version: Version) {
        self.servers().entry(origin).or_default().takes_http1 = version != Version::HTTP_2;
    }

    /// The server answered HTTP/1.1 when offered nothing else.
    pub(crate) fn http1_works(&self, origin: Origin) {
        self.servers().entry(origin).or_default().http1 = Http1::Works;
    }

    /// The server turned HTTP/1.1 down and answered over HTTP/2. Returns
    /// whether that is held against it: not if HTTP/1.1 has ever worked there.
    /// Of parts that are asked for at the same time, one can well be turned
    /// away while the others are not.
    pub(crate) fn http1_failed(&self, origin: Origin, no: No, now: Instant) -> bool {
        let mut servers = self.servers();
        let http1 = &mut servers.entry(origin).or_default().http1;
        match (*http1, no) {
            (Http1::Works | Http1::Refused, _) => return false,
            (_, No::Said) => *http1 = Http1::Refused,
            (_, No::HungUp) => *http1 = Http1::HungUp(now),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::*;

    fn origin() -> Origin {
        Url::parse("https://files.example/").unwrap().origin()
    }

    #[test]
    fn one_failure_does_not_outweigh_an_answer() {
        let now = Instant::now();
        // Whichever of two parts comes first.
        for works_first in [true, false] {
            for no in [No::HungUp, No::Said] {
                let versions = Versions::default();
                if works_first {
                    versions.http1_works(origin());
                }
                assert_eq!(versions.http1_failed(origin(), no, now), !works_first);
                if !works_first {
                    assert!(!versions.is_worth_insisting(&origin(), now));
                    versions.http1_works(origin());
                }
                assert!(versions.is_worth_insisting(&origin(), now));
            }
        }
    }

    #[test]
    fn who_hangs_up_is_asked_again_later_and_who_says_no_is_not() {
        let now = Instant::now();
        for (no, later) in [(No::HungUp, true), (No::Said, false)] {
            let versions = Versions::default();
            assert!(versions.is_worth_insisting(&origin(), now));
            assert!(versions.http1_failed(origin(), no, now));
            assert!(!versions.is_worth_insisting(&origin(), now));
            assert!(!versions.is_worth_insisting(&origin(), now + SPARED / 2));
            assert_eq!(versions.is_worth_insisting(&origin(), now + SPARED), later);
        }
    }

    #[test]
    fn who_takes_http1_need_not_be_pressed() {
        let now = Instant::now();
        let versions = Versions::default();
        versions.http1_works(origin());
        versions.chose(origin(), Version::HTTP_11);
        assert!(!versions.is_worth_insisting(&origin(), now));
        // It has got HTTP/2 meanwhile.
        versions.chose(origin(), Version::HTTP_2);
        assert!(versions.is_worth_insisting(&origin(), now));
    }
}
