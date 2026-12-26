use std::fmt;

use allmedia_signed::Kind;

use crate::Version;

/// What a [`Fetcher`](crate::Fetcher) can bring: the payload of one kind of
/// signed file.
pub trait Content: Sized + PartialEq + Send + Sync + 'static {
    /// The kind a file has to be signed as. Its name is also the first part of
    /// the names of the files in the cache, so that several kinds can share a
    /// folder.
    const KIND: Kind;

    /// Reads the payload. It gets the bytes of a file only after its signature
    /// was found right.
    fn parse(payload: &[u8]) -> Result<Self, BadPayload>;

    /// Whether it is meant for this version of the app. If not, the app keeps
    /// what it has.
    fn is_for(&self, app: Version) -> bool;
}

/// Why the payload of a signed file can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadPayload {
    kind: Kind,
    why: String,
}

impl BadPayload {
    pub fn new(kind: Kind, why: impl Into<String>) -> Self {
        Self {
            kind,
            why: why.into(),
        }
    }
}

impl fmt::Display for BadPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a usable set of {}: {}", self.kind, self.why)
    }
}

impl std::error::Error for BadPayload {}
