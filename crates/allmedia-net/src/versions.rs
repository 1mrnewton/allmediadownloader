//! Which versions of HTTP a server has, as far as its answers have told.
//!
//! Parts of a file that are fetched side by side need a connection each
//! ([`SendOptions::file_part`](crate::SendOptions::file_part)). What that
//! takes depends on the server. This remembers it for each origin.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
};

use reqwest::Version;
use url::Origin;

/// What is known of one server.
#[derive(Debug, Clone, Copy, Default)]
struct Server {
    /// It was offered HTTP/2 and took HTTP/1.1.
    takes_http1: bool,
    /// Whether it answers HTTP/1.1 when that is all it is offered.
    http1: Option<bool>,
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
    pub(crate) fn is_worth_insisting(&self, origin: &Origin) -> bool {
        let server = self.servers().get(origin).copied().unwrap_or_default();
        !server.takes_http1 && server.http1 != Some(false)
    }

    /// The server was offered HTTP/2 and HTTP/1.1 and answered with `version`.
    pub(crate) fn chose(&self, origin: Origin, version: Version) {
        self.servers().entry(origin).or_default().takes_http1 = version != Version::HTTP_2;
    }

    /// The server answered HTTP/1.1, or would not, when offered nothing else.
    pub(crate) fn answers_http1(&self, origin: Origin, answers: bool) {
        self.servers().entry(origin).or_default().http1 = Some(answers);
    }
}
