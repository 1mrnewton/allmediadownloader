//! Why a torrent can't be downloaded, in the terms of the core.
//!
//! That nobody is there to download from is not among them: the torrent goes
//! on looking, and [`super::TorrentTrouble`] says so meanwhile.

use std::{
    io,
    path::{Path, PathBuf},
};

use allmedia_torrent::{metainfo, session, storage};

use crate::{
    Failure, FailureFacts, FailureKind,
    failure::{DiskProblem, TorrentProblem},
};

fn failure(kind: FailureKind, problem: TorrentProblem, words: impl Into<String>) -> Failure {
    let facts = FailureFacts {
        torrent: Some(problem),
        ..FailureFacts::default()
    };
    Failure::new(kind, words).with(facts)
}

/// Nobody has said what is behind a magnet link.
pub(crate) fn no_details() -> Failure {
    failure(
        FailureKind::Network,
        TorrentProblem::NoDetails,
        "nobody who has this torrent could be reached to ask what is in it; try again later",
    )
}

pub(crate) fn unreadable(e: &metainfo::Error) -> Failure {
    failure(
        FailureKind::Unsupported,
        TorrentProblem::Unreadable,
        format!("the torrent file can't be read: {e}"),
    )
}

pub(crate) fn file_unreadable(path: &Path, e: &io::Error) -> Failure {
    failure(
        FailureKind::Unsupported,
        TorrentProblem::Unreadable,
        format!("couldn't read {}: {e}", path.display()),
    )
}

pub(crate) fn not_a_file(path: &Path) -> Failure {
    failure(
        FailureKind::Unsupported,
        TorrentProblem::Unreadable,
        format!("couldn't read {}: it is not a file", path.display()),
    )
}

pub(crate) fn too_large() -> Failure {
    failure(
        FailureKind::Unsupported,
        TorrentProblem::Unreadable,
        "the torrent file can't be read: it is far too large for one",
    )
}

pub(crate) fn already_in_list() -> Failure {
    let words = "this torrent is in the list already";
    failure(FailureKind::Other, TorrentProblem::AlreadyInList, words)
}

/// The link of a job leads to another torrent than before.
pub(crate) fn another_torrent() -> Failure {
    Failure::new(
        FailureKind::FileChanged,
        "the link leads to another torrent now",
    )
}

/// Files that were complete are not any more.
pub(crate) fn damaged() -> Failure {
    failure(
        FailureKind::Other,
        TorrentProblem::DataDamaged,
        "the files have changed since they were downloaded; try again to download the damaged \
         parts anew",
    )
}

/// How many files are named. A torrent can have thousands.
const NAMED: usize = 5;

/// Files that the torrent has downloaded are not any more as they were. The
/// next try writes to them.
pub(crate) fn changed(paths: &[PathBuf]) -> Failure {
    let named = paths.iter().take(NAMED);
    let named: Vec<_> = named.map(|path| path.display().to_string()).collect();
    let more = match paths.len().saturating_sub(NAMED) {
        0 => String::new(),
        more => format!(" and {more} more of the files"),
    };
    let named = named.join(", ") + &more;
    let words = match paths.len() {
        1 => format!(
            "{named} has changed since it was downloaded; try again to download its damaged parts \
             anew, or leave this file out"
        ),
        _ => format!(
            "{named} have changed since they were downloaded; try again to download the damaged \
             parts anew, or leave these files out"
        ),
    };
    failure(FailureKind::Other, TorrentProblem::DataDamaged, words)
}

/// More files are wanted, and for that the torrent would write to one that
/// somebody has changed.
pub(crate) fn would_be_written_over(path: &Path) -> Failure {
    let words = format!(
        "{} has changed since it was downloaded, and would be written over; move it away or leave \
         this file out",
        path.display()
    );
    failure(FailureKind::Other, TorrentProblem::DataDamaged, words)
}

/// A file that was there before the torrent is not any more as it was.
pub(crate) fn theirs_changed(path: &Path) -> Failure {
    let words = format!(
        "{} was there before the torrent and has changed since, so nothing is written to it; put \
         the old one back, move it away or leave this file out",
        path.display()
    );
    failure(FailureKind::Other, TorrentProblem::DataDamaged, words)
}

/// Another file is at the place of one that was complete.
pub(crate) fn replaced(path: &Path) -> Failure {
    let words = format!(
        "{} isn't the file that was downloaded any more, so nothing is written to it; move it away \
         or leave this file out",
        path.display()
    );
    failure(FailureKind::Other, TorrentProblem::DataDamaged, words)
}

/// Something is at the place of a file, and it is not known to be right.
pub(crate) fn in_the_way(path: &Path) -> Failure {
    let words = format!(
        "there is a file {} already, and it isn't known to be the one of the torrent; move it away \
         or leave this file out",
        path.display()
    );
    Failure::disk(DiskProblem::Other, words)
}

/// The folder with what was downloaded is not there.
pub(crate) fn folder_missing(folder: &Path) -> Failure {
    let words = format!("the folder {} isn't there", folder.display());
    Failure::disk(DiskProblem::MissingFolder, words)
}

pub(crate) fn stopped() -> Failure {
    Failure::new(FailureKind::Internal, "the downloader is stopping")
}

pub(crate) fn of_session(e: &session::Error) -> Failure {
    use session::Error as E;
    match e {
        E::Storage(e) => of_storage(e),
        E::Details(e) => unreadable(e),
        E::PrivateWithoutTracker => Failure::new(FailureKind::Unsupported, e.to_string()),
        _ => Failure::new(FailureKind::Internal, e.to_string()),
    }
}

pub(crate) fn of_storage(e: &storage::Error) -> Failure {
    use storage::Error as E;
    let problem = match e {
        E::InTheWay(path) => return in_the_way(path),
        E::DiskFull(_) => DiskProblem::Full { room: None },
        E::NoPermission(_) => DiskProblem::NoPermission,
        E::Missing(_) => DiskProblem::MissingFolder,
        E::Io { source, .. } => DiskProblem::from(source),
        E::Symlink(_) | E::NotAFolder(_) | E::NotAFile(_) | E::NotOurs(_) => DiskProblem::Other,
        E::SamePlace { .. } | E::PieceTooLong(_) => {
            return Failure::new(FailureKind::Unsupported, e.to_string());
        }
        _ => return Failure::new(FailureKind::Internal, e.to_string()),
    };
    Failure::disk(problem, e.to_string())
}

/// Whether files are not where they were.
pub(crate) fn is_files_gone(e: &session::Error) -> bool {
    matches!(e, session::Error::Storage(e) if matches!(**e, storage::Error::Missing(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_that_does_not_do_its_part_is_the_same_failure_as_elsewhere() {
        let full = || io::Error::from(io::ErrorKind::StorageFull);
        for (error, problem) in [
            (
                storage::Error::DiskFull("a".into()),
                DiskProblem::Full { room: None },
            ),
            (
                storage::Error::NoPermission("a".into()),
                DiskProblem::NoPermission,
            ),
            (
                storage::Error::Missing("a".into()),
                DiskProblem::MissingFolder,
            ),
            (
                storage::Error::Io {
                    path: "a".into(),
                    source: full(),
                },
                DiskProblem::Full { room: None },
            ),
        ] {
            let failure = of_storage(&error);
            assert_eq!(failure.kind, FailureKind::Disk, "{error}");
            assert_eq!(failure.facts.disk, Some(problem), "{error}");
        }
    }
}
