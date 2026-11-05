use std::{error::Error, fmt};

use reqwest::StatusCode;
use url::Url;

/// Errors from the HTTP layer. Written by hand instead of with `thiserror` to
/// keep the dependency tree small.
#[derive(Debug)]
#[non_exhaustive]
pub enum NetError {
    /// The client could not be built from the config (bad proxy URL, TLS setup).
    Config(String),
    /// The URL has no host, so it can't be fetched or rate-limited.
    NoHost(Url),
    /// Connection, TLS, timeout or body read failure.
    Transport(reqwest::Error),
    /// The server answered with a non-success status (after any retries).
    /// The engine reacts to some of these, e.g. 403/410 trigger a link refresh.
    Status { status: StatusCode, url: Url },
}

impl NetError {
    /// The status code, if the server answered at all.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            Self::Transport(e) => e.status(),
            _ => None,
        }
    }

    /// The link probably expired or lost its signature. Worth re-extracting
    /// rather than failing the job.
    pub fn is_link_expired(&self) -> bool {
        matches!(
            self.status(),
            Some(StatusCode::FORBIDDEN | StatusCode::GONE | StatusCode::UNAUTHORIZED)
        )
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "invalid network config: {msg}"),
            Self::NoHost(url) => write!(f, "URL has no host: {url}"),
            Self::Transport(e) => write!(f, "network error: {e}"),
            Self::Status { status, url } => write!(f, "server returned {status} for {url}"),
        }
    }
}

impl Error for NetError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(e) => Some(e),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for NetError {
    fn from(e: reqwest::Error) -> Self {
        Self::Transport(e)
    }
}
