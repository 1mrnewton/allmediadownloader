use std::{fmt, io, sync::Arc};

use allmedia_net::NetError;

/// Why it is not known whether there is a picture. Cheap to clone: all who
/// wait for one picture get the same answer.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// The server was not reached or the connection broke off. This machine
    /// may be offline, or in a network that gives the host's name an address of
    /// its own. The text names the link without its query.
    Network(Arc<NetError>),
    /// The folder can't be read or written.
    Folder(Arc<io::Error>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(e) => write!(f, "{e}"),
            Self::Folder(e) => write!(f, "the folder for thumbnails can't be used: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Network(e) => Some(e.as_ref()),
            Self::Folder(e) => Some(e.as_ref()),
        }
    }
}

impl From<NetError> for Error {
    fn from(e: NetError) -> Self {
        Self::Network(Arc::new(e))
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Folder(Arc::new(e))
    }
}
