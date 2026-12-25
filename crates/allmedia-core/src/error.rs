use std::{error::Error, fmt};

use allmedia_store::{JobId, StoreError};

#[derive(Debug)]
#[non_exhaustive]
pub enum CoreError {
    Store(StoreError),
    Net(allmedia_net::NetError),
    Io(String),
    InvalidUrl(String),
    /// [`crate::CoreConfig::format`] or [`crate::AddRequest::format`] isn't
    /// a valid selector.
    InvalidFormat(String),
    NoSuchJob(JobId),
    /// The action doesn't apply in the job's current state (e.g. resuming a
    /// completed download).
    NotAllowed(&'static str),
    /// The core has stopped.
    Shutdown,
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => e.fmt(f),
            Self::Net(e) => e.fmt(f),
            Self::Io(e) => write!(f, "{e}"),
            Self::InvalidUrl(e) => write!(f, "invalid link: {e}"),
            Self::InvalidFormat(e) => write!(f, "invalid format selector: {e}"),
            Self::NoSuchJob(id) => write!(f, "no download with id {id}"),
            Self::NotAllowed(why) => f.write_str(why),
            Self::Shutdown => f.write_str("the downloader has stopped"),
        }
    }
}

impl Error for CoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<StoreError> for CoreError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<allmedia_net::NetError> for CoreError {
    fn from(e: allmedia_net::NetError) -> Self {
        Self::Net(e)
    }
}
