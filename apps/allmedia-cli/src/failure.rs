//! What a failed download means for the user: what is wrong, in words that
//! help, and what the same command does next.
//!
//! The core says what kind of failure it is, and what was saved. Whether that
//! is there is looked up on the disk, and it is no use without the record that
//! says which parts are there: a promise that progress was kept must not be
//! wrong.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use allmedia_core::{CoreError, FailureKind, JobView};

use crate::{paths, stop::Stop, ui};

/// What to say about a failure, and whether the next run can use what is
/// there.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failed {
    pub(crate) stop: Stop,
    pub(crate) keep: bool,
}

/// What there is of a download that has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Left {
    Nothing,
    /// What was saved is there.
    There,
    /// Something was saved, and its folder isn't there now. Nobody can tell
    /// whether it was deleted or is on a disk that is not connected.
    Away,
}

impl Left {
    /// `folder` is where the file of `job` goes.
    pub(crate) fn of(job: &JobView, folder: &Path) -> Self {
        if saved(job) == 0 {
            Self::Nothing
        } else if !folder.is_dir() {
            Self::Away
        } else if has_data(job) {
            Self::There
        } else {
            Self::Nothing
        }
    }
}

/// The bytes a stopped job has, or had when its folder was last there.
pub(crate) fn saved(job: &JobView) -> u64 {
    match job.downloaded {
        0 => job.details.out_of_reach.unwrap_or(0),
        bytes => bytes,
    }
}

/// What becomes of the saved part of `job` when it is [`Left::Away`]. Goes
/// behind words that name the folder.
pub(crate) fn away(job: &JobView, unsaved: Option<&str>) -> String {
    let saved = ui::of_total(saved(job), job.total);
    match unsaved {
        None => format!(
            "The saved part ({saved}) was in it. If the folder comes back, \
             the same command goes on from there."
        ),
        Some(why) => format!(
            "The saved part ({saved}) was in it, and the progress couldn't be saved: {why}. \
             The next run may start over."
        ),
    }
}

/// Explains why `job` failed. `reason` is what the core says, `had_data`
/// whether there were any bytes at some time, now or from an earlier run,
/// `folder` where the file was to go, and `unsaved` why the progress couldn't
/// be saved ([`core_words`]).
pub(crate) fn explain(
    job: &JobView,
    reason: &str,
    had_data: bool,
    folder: &Path,
    unsaved: Option<&str>,
) -> Failed {
    let kind = job.details.failure;
    let failed = |why: String, next: Option<String>, keep| {
        let stop = Stop::failed(why);
        let stop = match next {
            Some(next) => stop.with_next(next),
            None => stop,
        };
        Failed { stop, keep }
    };
    let left = Left::of(job, folder);
    let shown = folder.display();
    if kind == Some(FailureKind::Disk) && had_data && !folder.is_dir() {
        let next = match left {
            Left::Away => away(job, unsaved),
            // It went away in the middle of the download. The core doesn't
            // trust the partial file after that, should it come back.
            _ => "What was downloaded went with it, so the same command starts over. \
                  If the folder is on a disk that is not connected, connect that first."
                .into(),
        };
        return failed(format!("the folder {shown} is gone"), Some(next), true);
    }
    let why = match kind {
        Some(FailureKind::Disk) => disk(reason, folder),
        _ => reason.to_owned(),
    };
    if kind == Some(FailureKind::FileChanged) {
        let next = "What was downloaded is of the old file and can't be used. \
                    Run the same command to download the new one.";
        return failed(why, Some(next.into()), false);
    }
    match left {
        Left::There => {}
        Left::Away => {
            let next = away(job, unsaved);
            let next = format!("The folder {shown} isn't there now. {next}");
            return failed(why, Some(next), true);
        }
        Left::Nothing => {
            let next = had_data
                .then(|| "Nothing could be kept, so the same command starts over.".to_owned());
            return failed(why, next, false);
        }
    }
    let kept = ui::of_total(saved(job), job.total);
    let mut next = match (unsaved, kind) {
        (Some(why), _) => {
            format!("The progress ({kept}) couldn't be saved: {why}. The next run may start over.")
        }
        (_, Some(FailureKind::FormatGone)) => {
            format!("Progress kept ({kept}), in case the format comes back.")
        }
        (_, Some(FailureKind::LinkExpired)) => format!(
            "Progress kept ({kept}) for this link. Run the same command to retry; \
             a new link starts over."
        ),
        _ => format!("Progress kept ({kept}). Run the same command to retry."),
    };
    if kind == Some(FailureKind::FormatGone) {
        next += " To take another format, choose it with -f; `amd info` lists them.";
    }
    failed(why, Some(next), true)
}

/// Whether anything that was downloaded for the job is on the disk: the
/// partial file, or the folder with the parts of a file that is made of
/// several. The core names both after the job's file.
fn has_data(job: &JobView) -> bool {
    let Some(dest) = &job.dest else {
        return false;
    };
    let mut partial = dest.clone().into_os_string();
    partial.push(".amdpart");
    let parts = dest.with_file_name(format!(".amd-{}", job.id));
    std::fs::metadata(PathBuf::from(partial)).is_ok_and(|m| m.len() > 0) || parts.is_dir()
}

/// What went wrong in the core itself, or why it couldn't save everything
/// when it stopped. It keeps its records in the data folder, which need not
/// be on the disk of the download.
pub(crate) fn core_words(e: &CoreError) -> String {
    let words = match e {
        CoreError::NotSaved(why) => why.clone(),
        e => e.to_string(),
    };
    // SQLite has the same words for both.
    if words.contains("database or disk is full") {
        return format!("the disk with {} is full", paths::data().display());
    }
    plain(&words.replace("database error: ", ""))
}

/// The words of the system or the core without what helps only a programmer.
pub(crate) fn plain(words: &str) -> String {
    let words = words.strip_prefix("disk error: ").unwrap_or(words);
    let Some((before, rest)) = words.split_once(" (os error ") else {
        return words.to_owned();
    };
    match rest.split_once(')') {
        Some((code, after)) if code.bytes().all(|b| b.is_ascii_digit()) => {
            format!("{before}{}", plain(after))
        }
        _ => words.to_owned(),
    }
}

/// Why a file couldn't be written into `folder`, which it names. `reason` is
/// often no more than "Permission denied".
fn disk(reason: &str, folder: &Path) -> String {
    let reason = plain(reason);
    // About the disk as a whole, and it says what to do.
    if reason.starts_with("not enough space") || reason.starts_with("the disk ") {
        return reason;
    }
    // The folder is made by the download, in the nearest one that exists.
    let is_there = folder.is_dir();
    let spot = folder.ancestors().find(|path| path.is_dir());
    let shown = folder.display();
    match spot.map(|spot| (spot, try_to_write(spot))) {
        Some((_, Err(ErrorKind::PermissionDenied))) if is_there => {
            format!("no permission to write in the folder {shown}")
        }
        Some((spot, Err(ErrorKind::PermissionDenied))) => format!(
            "couldn't make the folder {shown}: no permission to write in {}",
            spot.display()
        ),
        Some((_, Err(ErrorKind::ReadOnlyFilesystem))) => {
            format!("couldn't write in {shown}: the disk is read-only")
        }
        _ if reason.contains(&*folder.to_string_lossy()) => reason,
        _ => format!("couldn't write in the folder {shown}: {reason}"),
    }
}

/// Makes an empty file in `folder` and takes it away again. Only that tells
/// whether it is allowed: rights are not all there is to it.
fn try_to_write(folder: &Path) -> Result<(), ErrorKind> {
    let file = folder.join(format!(".amd-try-{}", std::process::id()));
    std::fs::File::create_new(&file).map_err(|e| e.kind())?;
    std::fs::remove_file(&file).map_err(|e| e.kind())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_of_the_system_lose_their_number() {
        for (words, want) in [
            (
                "disk error: Permission denied (os error 13)",
                "Permission denied",
            ),
            (
                "couldn't move a: No space (os error 28) (it is at b)",
                "couldn't move a: No space (it is at b)",
            ),
            (
                "HTTP 404 Not Found (os error x)",
                "HTTP 404 Not Found (os error x)",
            ),
            ("server error: (os error 1", "server error: (os error 1"),
        ] {
            assert_eq!(plain(words), want);
        }
    }

    #[test]
    fn a_lack_of_room_is_said_as_it_is() {
        let words = "not enough space on the disk: 2.0 GB needed, 1.0 GB free";
        assert_eq!(disk(words, Path::new("/x")), words);
    }
}
