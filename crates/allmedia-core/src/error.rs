use std::{error::Error, fmt, path::PathBuf};

use allmedia_settings::Invalid;
use allmedia_store::{JobId, QueueId, StoreError};

use crate::{CookiesError, Failure, QueueProblem, failure::size};

#[derive(Debug)]
#[non_exhaustive]
pub enum CoreError {
    Store(StoreError),
    Net(allmedia_net::NetError),
    Io(String),
    /// The text is no link, or no link the core knows the kind of.
    InvalidUrl(String),
    /// A link of a kind the app cannot download yet: a file on an FTP server.
    /// Or a magnet link where only a page can be read
    /// ([`crate::CoreHandle::inspect`]). A UI can say which, and need not look at the text.
    UnsupportedLink {
        /// In small letters: `magnet`, `ftp`, `ftps` or `sftp`. More can be
        /// added.
        scheme: &'static str,
    },
    /// [`crate::CoreConfig::format`], [`crate::AddRequest::format`], a
    /// [`crate::Quality::Selector`] or a [`crate::Choice`] isn't a valid
    /// selector, or a choice names a format the job doesn't have.
    InvalidFormat(String),
    /// A [`crate::Choice::Items`] names no item, or one that the list
    /// doesn't have.
    InvalidItems(String),
    /// A [`crate::Choice::Items`] names more items than one link may become
    /// downloads.
    TooManyItems {
        max: usize,
    },
    /// A setting can't have this value ([`crate::CoreHandle::change_setting`]).
    InvalidSetting(Invalid),
    /// A download can't go to this folder ([`crate::CoreHandle::set_folder`]):
    /// it isn't a whole path.
    InvalidFolder(PathBuf),
    /// The link that the user has for a download leads to another file, or
    /// nobody can tell that it is the same
    /// ([`crate::CoreHandle::use_link`]). The download is as it was.
    AnotherFile {
        /// The size of what the link leads to, if its server says.
        found: Option<u64>,
        /// The size of the download's file, if it is known.
        wanted: Option<u64>,
    },
    NoSuchJob(JobId),
    /// There is no such queue, or not any more.
    NoSuchQueue(QueueId),
    /// A queue can't have this name or this number, or there are too many
    /// ([`crate::CoreHandle::add_queue`]).
    InvalidQueue(QueueProblem),
    /// The list has this torrent already, as this job.
    SameTorrent(JobId),
    /// The action doesn't apply in the job's current state (e.g. resuming a
    /// completed download).
    NotAllowed(&'static str),
    /// Pause all or resume all could not change every download it should
    /// have: `refused` of `of` stayed as they were (the log names each).
    /// The others were changed. `action` is `paused` or `resumed`.
    SomeRefused {
        action: &'static str,
        refused: usize,
        of: usize,
    },
    /// Looking at a link failed ([`crate::CoreHandle::inspect`],
    /// [`crate::CoreHandle::choices`]), or a choice can't be downloaded
    /// ([`crate::CoreHandle::choose`]): what kind of failure it is, and the
    /// words for the user.
    Failed(Failure),
    /// The cookies of a site can't be read, kept or removed
    /// ([`crate::CoreHandle::import_cookies`]). The words have nothing in them
    /// of what was read.
    Cookies(CookiesError),
    /// The core has stopped, but not everything was saved
    /// ([`crate::CoreHandle::shutdown`]). Says what went wrong.
    NotSaved(String),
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
            Self::UnsupportedLink { scheme } => {
                write!(f, "{scheme} links aren't supported yet")
            }
            // The parser's own words, which name the place in the selector.
            Self::InvalidFormat(e) => f.write_str(e),
            Self::InvalidItems(e) => f.write_str(e),
            Self::TooManyItems { max } => write!(f, "choose no more than {max} items"),
            Self::InvalidSetting(e) => e.fmt(f),
            Self::InvalidFolder(folder) => {
                write!(f, "{} isn't a whole path to a folder", folder.display())
            }
            Self::AnotherFile {
                found: Some(found),
                wanted: Some(wanted),
            } if found != wanted => {
                let mut sizes = [found, wanted].map(|bytes| size(*bytes, false));
                if sizes[0] == sizes[1] {
                    sizes = [found, wanted].map(|bytes| format!("{bytes} bytes"));
                }
                let [found, wanted] = sizes;
                write!(
                    f,
                    "this link leads to another file: {found} instead of {wanted}"
                )
            }
            Self::AnotherFile { .. } => f.write_str("this link leads to another file"),
            Self::NoSuchJob(id) => write!(f, "no download with id {id}"),
            Self::NoSuchQueue(_) => f.write_str("there is no such queue any more"),
            Self::InvalidQueue(problem) => problem.fmt(f),
            Self::SameTorrent(_) => f.write_str("this torrent is in the list already"),
            Self::NotAllowed(why) => f.write_str(why),
            Self::SomeRefused {
                action,
                refused,
                of,
            } => write!(f, "{refused} of {of} downloads couldn't be {action}"),
            Self::Failed(e) => e.fmt(f),
            Self::Cookies(e) => e.fmt(f),
            Self::NotSaved(why) => {
                write!(f, "the downloader stopped without saving everything: {why}")
            }
            Self::Shutdown => f.write_str("the downloader has stopped"),
        }
    }
}

impl Error for CoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Store(e) => Some(e),
            Self::Net(e) => Some(e),
            Self::Failed(e) => Some(e),
            Self::InvalidSetting(e) => Some(e),
            Self::Cookies(e) => Some(e),
            _ => None,
        }
    }
}

impl CoreError {
    /// Whether the core can't start because its database is open in another
    /// process: another copy of the app, which may be about to end.
    pub fn is_in_use(&self) -> bool {
        matches!(self, Self::Store(StoreError::InUse { .. }))
    }

    /// Whether the core can't use its database because the file is damaged or
    /// is no database. It fails every time, until the file is moved away.
    pub fn is_damaged(&self) -> bool {
        matches!(self, Self::Store(e) if e.is_damaged())
    }
}

impl From<StoreError> for CoreError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<Invalid> for CoreError {
    fn from(e: Invalid) -> Self {
        Self::InvalidSetting(e)
    }
}

impl From<QueueProblem> for CoreError {
    fn from(e: QueueProblem) -> Self {
        Self::InvalidQueue(e)
    }
}

impl From<allmedia_net::NetError> for CoreError {
    fn from(e: allmedia_net::NetError) -> Self {
        Self::Net(e)
    }
}
