//! Why a torrent does not run.

use std::fmt;
use std::sync::Arc;

use crate::picker::PickerError;
use crate::{InfoHash, NoRandomBytes, metainfo, storage};

/// Why a session cannot do as asked, or why a torrent has failed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Error {
    /// The torrent has ended, or the session has. Nothing can be asked of it
    /// any more.
    Stopped,
    /// The session has this torrent already.
    AlreadyAdded(InfoHash),
    /// The storage is for another torrent: it has other files or pieces.
    OtherStorage,
    /// The numbers of the peer protocol are too small for this torrent, or
    /// there is not one priority for each file.
    Picker(PickerError),
    /// The disk did not do what it had to. This is what a download fails
    /// with; [`resume`](super::TorrentHandle::resume) tries again.
    Storage(Arc<storage::Error>),
    /// Something broke in the middle of working with the disk.
    Crashed,
    /// The torrent is private and names no tracker, so nobody could tell us
    /// of its peers.
    PrivateWithoutTracker,
    /// It is not known yet what is in the torrent. It came as a magnet link,
    /// and no peer has given the details so far.
    NoDetails,
    /// It is known where the files go and which are wanted.
    AlreadyStarted,
    /// The details are those the magnet link names, but this is no torrent
    /// that can be downloaded.
    Details(metainfo::Error),
    /// The system gave no random bytes.
    NoRandomBytes,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("the torrent has been stopped"),
            Self::AlreadyAdded(info_hash) => {
                write!(f, "the session has the torrent {info_hash} already")
            }
            Self::OtherStorage => f.write_str("the storage belongs to another torrent"),
            Self::Picker(error) => error.fmt(f),
            Self::Storage(error) => error.fmt(f),
            Self::Crashed => f.write_str("reading or writing the files was broken off"),
            Self::PrivateWithoutTracker => f.write_str(
                "the torrent is private, so its peers come from its tracker only, \
                 and it names none",
            ),
            Self::NoDetails => f.write_str("it is not known yet what is in the torrent"),
            Self::AlreadyStarted => f.write_str("the torrent has started already"),
            Self::Details(error) => write!(f, "the torrent cannot be downloaded: {error}"),
            Self::NoRandomBytes => NoRandomBytes.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Picker(error) => Some(error),
            Self::Storage(error) => Some(error),
            Self::Details(error) => Some(error),
            _ => None,
        }
    }
}

impl From<PickerError> for Error {
    fn from(error: PickerError) -> Self {
        Self::Picker(error)
    }
}

impl From<storage::Error> for Error {
    fn from(error: storage::Error) -> Self {
        Self::Storage(Arc::new(error))
    }
}

impl From<NoRandomBytes> for Error {
    fn from(_: NoRandomBytes) -> Self {
        Self::NoRandomBytes
    }
}
