use std::{error::Error, fmt, io};

use allmedia_net::NetError;

/// Why a download stopped. Pausing is not an error; see `Outcome::Paused`.
#[derive(Debug)]
#[non_exhaustive]
pub enum EngineError {
    Net(NetError),
    Io(io::Error),
    /// The server broke the HTTP range contract (wrong `Content-Range`, a 200
    /// to a range request mid-download, a body shorter than promised, ...).
    Protocol(String),
    /// The link stopped working (401/403/410) and the source couldn't give a
    /// fresh one.
    LinkExpired,
}

impl EngineError {
    pub(crate) fn protocol(msg: impl Into<String>) -> Self {
        Self::Protocol(msg.into())
    }

    /// The server is refusing more work from us right now (429 Too Many
    /// Requests, 503 Service Unavailable).
    pub(crate) fn is_overloaded(&self) -> bool {
        matches!(
            self,
            Self::Net(e) if matches!(
                e.status(),
                Some(allmedia_net::StatusCode::TOO_MANY_REQUESTS | allmedia_net::StatusCode::SERVICE_UNAVAILABLE)
            )
        )
    }

    /// Worth retrying the same request after a pause.
    pub(crate) fn is_transient(&self) -> bool {
        match self {
            Self::Net(NetError::Transport(_)) => true,
            Self::Net(e) => e
                .status()
                .is_some_and(allmedia_net::RetryPolicy::is_retryable_status),
            Self::Protocol(_) => true, // usually a dropped connection mid-body
            Self::Io(_) | Self::LinkExpired => false,
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Net(e) => e.fmt(f),
            Self::Io(e) => write!(f, "disk error: {e}"),
            Self::Protocol(msg) => write!(f, "server error: {msg}"),
            Self::LinkExpired => f.write_str("the download link expired and couldn't be refreshed"),
        }
    }
}

impl Error for EngineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Net(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for EngineError {
    fn from(e: NetError) -> Self {
        Self::Net(e)
    }
}

impl From<io::Error> for EngineError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
