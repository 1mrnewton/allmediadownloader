use std::{error, fmt, io, path::PathBuf, time::Duration};

use allmedia_net::NetError;
use allmedia_signed::{MAX_LEN, Refusal};

use crate::BadPayload;

/// Why there is nothing newer. What is in use stays in use.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file would have come over plain `http`. Holds the link, without
    /// its query.
    Insecure(String),
    /// No reply, or one that says no.
    Net(NetError),
    /// The server says no, and for how long it wants to be left alone
    /// (`Retry-After`). That is its own figure, and there is no limit to it.
    NotNow { after: Duration, refused: NetError },
    /// The whole fetch took longer than [`Config::timeout`](crate::Config).
    TimedOut(Duration),
    /// The reply is longer than a signed file can be.
    TooLarge,
    /// It is not a file to trust: not signed, not by the right key, or older
    /// than one that was seen before.
    Refused(Refusal),
    /// It is properly signed, but what it says can't be used.
    Payload(BadPayload),
    /// The cache could not be read or written.
    Cache { path: PathBuf, source: io::Error },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Insecure(link) => {
                write!(f, "signed files are fetched over https only, not {link}")
            }
            Self::Net(e) => e.fmt(f),
            Self::NotNow { after, refused } => {
                write!(f, "{refused}, not to be asked again for {after:?}")
            }
            Self::TimedOut(limit) => {
                write!(f, "the signed file did not arrive within {limit:?}")
            }
            Self::TooLarge => write!(f, "the reply is larger than {MAX_LEN} bytes"),
            Self::Refused(e) => e.fmt(f),
            Self::Payload(e) => e.fmt(f),
            Self::Cache { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Net(e) => e.source(),
            Self::NotNow { refused, .. } => refused.source(),
            Self::Cache { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<NetError> for Error {
    fn from(e: NetError) -> Self {
        Self::Net(e)
    }
}

impl From<Refusal> for Error {
    fn from(e: Refusal) -> Self {
        Self::Refused(e)
    }
}

impl From<BadPayload> for Error {
    fn from(e: BadPayload) -> Self {
        Self::Payload(e)
    }
}
