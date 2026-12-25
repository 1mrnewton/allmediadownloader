//! What can go wrong on either side. No message repeats what a partner sent.

use std::{error::Error as StdError, fmt, io, path::PathBuf};

use crate::request::Problem;

/// Why a process could not become the app, or a request was not delivered.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The folder of the socket is not safe to use.
    Folder {
        path: PathBuf,
        problem: FolderProblem,
    },
    /// The operating system refused something.
    Io {
        /// What was tried, as in "couldn't …".
        doing: &'static str,
        source: io::Error,
    },
    /// The request breaks a limit. Nothing was sent.
    Request(Problem),
    /// No app is running for this data folder. Nothing was sent.
    NotRunning,
    /// The app runs but did not answer in time. Nothing was sent.
    Unresponsive,
    /// The app that runs is of a build that speaks another version. Nothing
    /// was sent.
    Version { ours: u32, theirs: u32 },
    /// Whoever answered does not speak this protocol. Nothing was sent.
    Protocol,
    /// Whoever answered runs as another user. Nothing was sent.
    OtherUser,
    /// The request was sent and no answer came in time. The app may or may
    /// not have taken it.
    NoReply,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Folder { path, problem } => {
                write!(f, "the folder {} {problem}", path.display())
            }
            Self::Io { doing, source } => write!(f, "couldn't {doing}: {source}"),
            Self::Request(problem) => write!(f, "the request can't be sent: {problem}"),
            Self::NotRunning => f.write_str("the app is not running"),
            Self::Unresponsive => f.write_str("the app is running but does not respond"),
            Self::Version { ours, theirs } => write_version(f, "the running app", *ours, *theirs),
            Self::Protocol => f.write_str("the running app gave an answer that makes no sense"),
            Self::OtherUser => f.write_str("another user's program answered in place of the app"),
            Self::NoReply => f.write_str("the app did not say in time whether it took the request"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Request(problem) => Some(problem),
            _ => None,
        }
    }
}

/// What is wrong with a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FolderProblem {
    Symlink,
    NotAFolder,
    OtherOwner,
    /// Other users may put something into it.
    OpenToOthers,
}

impl fmt::Display for FolderProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Symlink => "is a symbolic link",
            Self::NotAFolder => "is not a folder",
            Self::OtherOwner => "belongs to another user",
            Self::OpenToOthers => "can be changed by other users",
        })
    }
}

/// Why the listener dropped a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientError {
    /// It did not send its messages in time.
    TooSlow,
    /// It left in the middle of a message.
    CutOff,
    /// It announced a message of this many bytes.
    TooLong(u32),
    /// What it sent is not this protocol.
    Protocol,
    /// It is of a build that speaks another version, and was told ours.
    Version { ours: u32, theirs: u32 },
    /// It runs as another user.
    OtherUser,
    /// The connection failed.
    Io(io::ErrorKind),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooSlow => f.write_str("the client did not send its request in time"),
            Self::CutOff => f.write_str("the client left in the middle of a message"),
            Self::TooLong(bytes) => write!(f, "the client announced a message of {bytes} bytes"),
            Self::Protocol => f.write_str("the client does not speak this protocol"),
            Self::Version { ours, theirs } => write_version(f, "the client", *ours, *theirs),
            Self::OtherUser => f.write_str("the client runs as another user"),
            Self::Io(kind) => write!(f, "the connection to the client failed: {kind}"),
        }
    }
}

impl StdError for ClientError {}

fn write_version(f: &mut fmt::Formatter<'_>, partner: &str, ours: u32, theirs: u32) -> fmt::Result {
    let age = if theirs > ours { "a newer" } else { "an older" };
    write!(
        f,
        "{partner} is {age} build: it speaks version {theirs}, this one version {ours}"
    )
}
