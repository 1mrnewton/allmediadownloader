//! What a failed download means for the user: what is wrong, in words that
//! help, and what the same command does next.
//!
//! The core says what kind of failure it is, and what was saved. Whether that
//! is there is looked up on the disk, and it is no use without the record that
//! says which parts are there: a promise that progress was kept must not be
//! wrong.

use std::{
    fs::{File, Metadata},
    io::{ErrorKind, Write},
    path::Path,
};

use allmedia_core::{CoreError, FailureKind, JobState, JobView};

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

/// Why nothing can be done now, if there are finished ones among the `jobs` of
/// the last run and `folder`, where their files are, isn't there. Only when it
/// is does it show whether a file is gone and has to be downloaded again.
pub(crate) fn finished_away(jobs: &[JobView], folder: &Path) -> Option<Stop> {
    let is_finished = |job: &JobView| job.state == JobState::Completed;
    if folder.is_dir() || !jobs.iter().any(is_finished) {
        return None;
    }
    let why = format!("the folder {} isn't there", folder.display());
    let next = "What the last run finished is in it. If the folder is on a disk that is not \
                connected, connect that first. If it was deleted, make it again, and the same \
                command starts over.";
    Some(Stop::failed(why).with_next(next))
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
    if kind == Some(FailureKind::Unsupported)
        && let Some(holds) = list_of(reason)
    {
        let next = "`amd info <link>` lists them with their numbers. Then choose with \
                    `--items 1,3-5`, say, or take them all with `--items all`.";
        return failed(format!("this link holds {holds}"), Some(next.into()), false);
    }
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

/// How many items there are, as in `3 items`, if the core failed because the
/// link is one to a list. Only its words tell.
fn list_of(reason: &str) -> Option<&str> {
    let (holds, _) = reason.strip_prefix("this link holds ")?.split_once(',')?;
    Some(holds)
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
    let is_there = |path: &Path, holds_data: fn(&Metadata) -> bool| match path.metadata() {
        Ok(found) => holds_data(&found),
        // What can't be looked at just now is not gone.
        Err(e) => e.kind() != ErrorKind::NotFound,
    };
    is_there(Path::new(&partial), |m| m.len() > 0) || is_there(&parts, Metadata::is_dir)
}

/// What went wrong in the core itself, or why it couldn't save everything
/// when it stopped. It keeps its records in the data folder, which need not
/// be on the disk of the download.
pub(crate) fn core_words(e: &CoreError) -> String {
    const DATABASE: &str = "database error: ";
    /// What SQLite says when it can't write, or can't make a file it needs.
    /// A full disk is one reason among others.
    const VAGUE: [&str; 2] = ["disk I/O error", "unable to open database file"];

    let words = match e {
        CoreError::NotSaved(why) => why.clone(),
        e => e.to_string(),
    };
    let folder = paths::records();
    let shown = folder.display();
    // SQLite has the same words for both.
    if words.contains("database or disk is full") {
        return format!("the disk with {shown} is full");
    }
    // It has others when it can't make the files it needs beside the
    // database, and those say no more than that it didn't work.
    if words.contains(DATABASE)
        && let Some(why) = trouble(&folder)
    {
        return why;
    }
    let mut why = words.replace(DATABASE, &format!("the records in {shown} can't be used: "));
    // Trying showed nothing, and still it can be that: another program may
    // have made room in between.
    if VAGUE.iter().any(|vague| words.contains(vague)) {
        why += " (the disk may be full)";
    }
    plain(&why)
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
        return with_our_units(&reason);
    }
    let shown = folder.display();
    match trouble(folder) {
        Some(why) => why,
        None if reason.contains(&*folder.to_string_lossy()) => reason,
        None => format!("couldn't write in the folder {shown}: {reason}"),
    }
}

/// The core counts in units of 1024 too, and writes `KB` for what
/// [`ui::bytes`] writes as `KiB`. One message must not have both.
fn with_our_units(words: &str) -> String {
    let word = |word: &str| {
        let unit = word.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
        match unit {
            "KB" | "MB" | "GB" | "TB" | "PB" | "EB" => {
                format!("{}iB{}", &unit[..1], &word[unit.len()..])
            }
            _ => word.to_owned(),
        }
    };
    words.split(' ').map(word).collect::<Vec<_>>().join(" ")
}

/// What keeps files out of `folder`, if trying shows it. A folder that isn't
/// there is made when it is needed, in the nearest one that is.
fn trouble(folder: &Path) -> Option<String> {
    let shown = folder.display();
    let spot = folder.ancestors().find(|path| path.is_dir())?;
    match try_to_write(spot).err()? {
        ErrorKind::PermissionDenied if spot == folder => {
            Some(format!("no permission to write in the folder {shown}"))
        }
        ErrorKind::PermissionDenied => Some(format!(
            "couldn't make the folder {shown}: no permission to write in {}",
            spot.display()
        )),
        ErrorKind::ReadOnlyFilesystem => {
            Some(format!("couldn't write in {shown}: the disk is read-only"))
        }
        ErrorKind::StorageFull => Some(format!("the disk with {shown} is full")),
        _ => None,
    }
}

/// How much [`try_to_write`] writes. A full disk is not full to the last
/// byte: on APFS, 64 KiB went through in some of the runs in which SQLite had
/// just failed for want of room, 256 KiB and 1 MiB in none.
const TRIAL: usize = 1024 * 1024;

/// Makes a file in `folder` and takes it away again. Only that tells whether
/// it is allowed, as rights are not all there is to it, and whether there is
/// room.
fn try_to_write(folder: &Path) -> Result<(), ErrorKind> {
    let path = folder.join(format!(".amd-try-{}", std::process::id()));
    let mut file = File::create_new(&path).map_err(|e| e.kind())?;
    // Some systems find out only when it goes to the disk.
    let written = file.write_all(&vec![0; TRIAL]).and(file.sync_all());
    drop(file);
    written
        .and(std::fs::remove_file(&path))
        .map_err(|e| e.kind())
}

#[cfg(test)]
mod tests {
    use allmedia_core::{JobDetails, JobId};

    use super::*;

    const KIB: u64 = 1024;

    /// A failed job whose folder was away at the last try.
    fn away_job(kind: FailureKind) -> JobView {
        let mut details = JobDetails::default();
        details.failure = Some(kind);
        details.out_of_reach = Some(KIB);
        JobView {
            id: JobId::new(),
            url: "https://x.test/a.bin".into(),
            name: "a.bin".into(),
            dest: Some("/no/such/folder/a.bin".into()),
            state: JobState::Failed { reason: "x".into() },
            total: Some(4 * KIB),
            downloaded: 0,
            created_at: 0,
            details,
        }
    }

    #[test]
    fn a_saved_part_in_a_folder_that_is_away_is_kept_whatever_the_failure() {
        let folder = Path::new("/no/such/folder");
        for (kind, start) in [
            (
                FailureKind::NotFound,
                "The folder /no/such/folder isn't there now. ",
            ),
            (
                FailureKind::Network,
                "The folder /no/such/folder isn't there now. ",
            ),
            (FailureKind::Disk, ""),
        ] {
            for (unsaved, end) in [
                (
                    None,
                    ". If the folder comes back, the same command goes on from there.",
                ),
                (
                    Some("no room"),
                    ", and the progress couldn't be saved: no room. The next run may start over.",
                ),
            ] {
                let failed = explain(&away_job(kind), "x", true, folder, unsaved);
                assert!(failed.keep, "{kind:?}");
                let next = failed.stop.words().unwrap().next.clone().unwrap();
                let part = "The saved part (1.0 KiB of 4.0 KiB) was in it";
                assert_eq!(next, format!("{start}{part}{end}"));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_part_that_cannot_be_looked_at_is_not_gone() {
        use std::{fs, fs::Permissions, os::unix::fs::PermissionsExt};

        let exe = std::env::current_exe().unwrap();
        let name = format!("amd-locked-{}", std::process::id());
        let folder = exe.with_file_name(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("a.bin.amdpart"), "x").unwrap();
        let mut job = away_job(FailureKind::Disk);
        job.dest = Some(folder.join("a.bin"));

        fs::set_permissions(&folder, Permissions::from_mode(0o000)).unwrap();
        assert_eq!(Left::of(&job, &folder), Left::There);
        fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(folder.join("a.bin.amdpart")).unwrap();
        assert_eq!(Left::of(&job, &folder), Left::Nothing);
        fs::remove_dir(&folder).unwrap();
        assert_eq!(Left::of(&job, &folder), Left::Away);
    }

    #[test]
    fn vague_words_of_the_database_name_the_likely_reason() {
        for (words, may_be_full) in [
            ("disk I/O error", true),
            ("unable to open database file", true),
            ("no such table: jobs", false),
        ] {
            // The words of the core for an error of the database.
            let why = core_words(&CoreError::NotSaved(format!("database error: {words}")));
            assert!(why.contains(words), "{why}");
            assert_eq!(
                why.ends_with(" (the disk may be full)"),
                may_be_full,
                "{why}"
            );
        }
    }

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
        // The units are the ones that this tool writes everywhere.
        for (words, want) in [
            (
                "not enough space on the disk: 4.6 TB needed, 1.0 GB free; \
                 free up 4.6 TB and try again",
                "not enough space on the disk: 4.6 TiB needed, 1.0 GiB free; \
                 free up 4.6 TiB and try again",
            ),
            (
                "the disk was full for a moment; 9.0 MB are free now, so try again",
                "the disk was full for a moment; 9.0 MiB are free now, so try again",
            ),
            (
                "not enough space on the disk: 1.5 KB needed, 7 B free",
                "not enough space on the disk: 1.5 KiB needed, 7 B free",
            ),
        ] {
            assert_eq!(disk(words, Path::new("/x")), want);
        }
    }
}
