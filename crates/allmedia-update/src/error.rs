use std::{error, fmt, io, path::PathBuf, time::Duration};

use allmedia_net::NetError;
use allmedia_signed::{MAX_LEN, Refusal};

use crate::BadManifest;

/// Why there is no update to be had just now. The app that runs is not
/// touched by any of these.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// It would have come over plain `http`. Holds the address, without its
    /// query.
    Insecure(String),
    /// No reply, one that says no, or one that broke off.
    Net(NetError),
    /// The manifest took longer than [`Config::timeout`](crate::Config).
    TimedOut(Duration),
    /// The manifest is longer than a signed file can be.
    TooLarge,
    /// It is not a manifest to trust: not signed, not by the right key, or
    /// older than one that was seen before.
    Refused(Refusal),
    /// The manifest is properly signed, but what it says can't be used.
    Manifest(BadManifest),
    /// The file at the address does not have the size the manifest gives.
    WrongSize {
        expected: u64,
        /// What the server announced, or what came before the end. `None`:
        /// it went on beyond the size, and was not read further.
        found: Option<u64>,
    },
    /// The file has the right size and another content. It was deleted.
    WrongHash,
    /// A manifest that came after the release was offered has another file or
    /// version, or took it back. [`Updates::check`](crate::Updates::check)
    /// says what is offered now.
    Replaced,
    /// Another call is at work on the downloads in this folder, perhaps in
    /// another process: a download, or for a moment one that deletes files.
    Busy,
    /// The caller stopped it.
    Cancelled,
    /// Something in the folder could not be read or written. The disk may be
    /// full.
    Folder { path: PathBuf, source: io::Error },
}

/// [`Error::Busy`] and [`Error::Folder`] also stop an install, and are sentences
/// to be shown as they are, as those of [`InstallError`](crate::InstallError).
/// The others are about a check or a download, and for a log. That of
/// [`Error::Folder`] has the whole path, and with a long one more than 100
/// characters.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Insecure(link) => write!(f, "updates are fetched over https only, not {link}"),
            Self::Net(e) => e.fmt(f),
            Self::TimedOut(limit) => {
                write!(f, "the update manifest did not arrive within {limit:?}")
            }
            Self::TooLarge => write!(f, "the update manifest is larger than {MAX_LEN} bytes"),
            Self::Refused(e) => e.fmt(f),
            Self::Manifest(e) => e.fmt(f),
            Self::WrongSize { expected, found } => {
                write!(f, "the update should have {expected} bytes and has ")?;
                match found {
                    Some(found) => write!(f, "{found}"),
                    None => f.write_str("more"),
                }
            }
            Self::WrongHash => f.write_str("the update is not the file that was published"),
            Self::Replaced => f.write_str("this update is no longer the one that is offered"),
            Self::Busy => f.write_str(
                "The update is being downloaded or installed already. Try again in a moment.",
            ),
            Self::Cancelled => f.write_str("the download of the update was stopped"),
            Self::Folder { source, .. } if source.kind() == io::ErrorKind::StorageFull => {
                f.write_str("Not enough space for the update. Free up some space, then try again.")
            }
            Self::Folder { path, .. } => write!(
                f,
                "Can’t read or write {}. Check its disk and rights, then retry.",
                path.display()
            ),
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Net(e) => e.source(),
            Self::Folder { source, .. } => Some(source),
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

impl From<BadManifest> for Error {
    fn from(e: BadManifest) -> Self {
        Self::Manifest(e)
    }
}
