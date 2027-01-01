//! What a failed download means for the user: what is wrong, in words that
//! help, and what the same command does next.
//!
//! The core says what kind of failure it is, and what was saved. Whether that
//! is there is looked up on the disk, and it is no use without the record that
//! says which parts are there: a promise that progress was kept must not be
//! wrong.

use std::{
    fmt,
    fs::{File, Metadata},
    io::{ErrorKind, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use allmedia_core::{
    CoreError, DiskFull, DiskProblem, FailureKind, JobState, JobView, TorrentProblem, local_offset,
};
use allmedia_engine::free_space;

use crate::{
    dest, ffmpeg, paths,
    stop::Stop,
    ui::{self, Size},
};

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
    /// The folder isn't there now, or is another one ([`gone`]). Nobody can
    /// tell whether it was deleted or is on a disk that is not connected.
    /// What was saved is in it. If that is nothing ([`saved`]), there is a
    /// partial file in it that only the record knows of, and the next run
    /// takes its place.
    Away,
}

impl Left {
    /// `folder` is where the file of `job` goes.
    pub(crate) fn of(job: &JobView, folder: &Path) -> Self {
        let is_dir = folder.is_dir();
        if !may_have_some(job) {
            Self::Nothing
        } else if is_dir && has_data(job) {
            match saved(job) {
                0 => Self::Nothing,
                _ => Self::There,
            }
        // The core has looked when the download ended. If it was away then,
        // a folder that is there now says nothing about it.
        } else if !is_dir || job.downloaded == 0 {
            Self::Away
        } else {
            Self::Nothing
        }
    }
}

/// Whether a stopped job has something in its folder, or may have in one that
/// is away: see [`Left::Away`]. Its record is all there is to find it by.
pub(crate) fn may_have_some(job: &JobView) -> bool {
    job.downloaded > 0 || job.details.out_of_reach.is_some()
}

/// The bytes a stopped job has, or had when its folder was last there.
pub(crate) fn saved(job: &JobView) -> u64 {
    match job.downloaded {
        0 => job.details.out_of_reach.unwrap_or(0),
        bytes => bytes,
    }
}

/// What to do when a folder with something in it is gone.
pub(crate) const COMES_BACK: &str = "Connect its disk again, or put the folder back";

/// Names a folder that is gone with what was in it, to go behind an article.
/// There can be another one by now: the download of another item has made it,
/// or the disk that is gone was connected at one that stays.
pub(crate) fn gone(folder: &Path) -> String {
    let shown = folder.display();
    match folder.is_dir() {
        false => format!("folder {shown} is gone"),
        true => format!("folder {shown} is gone, and another one is in its place"),
    }
}

/// What to say of a `job` that is [`Left::Away`] and has ended for another
/// reason than that.
pub(crate) fn away(job: &JobView, folder: &Path, unsaved: Option<&str>) -> String {
    if saved(job) == 0 {
        return away_with_nothing(folder);
    }
    let next = was_in_it(job, unsaved);
    match folder.is_dir() {
        false => format!("The folder {} isn't there now. {next}", folder.display()),
        true => format!("The {}. {next}", gone(folder)),
    }
}

/// What to say when the folder went away in the middle of the download, and
/// there is nothing in it that the next run could use.
pub(crate) fn away_with_nothing(folder: &Path) -> String {
    let (gone, or_made) = match folder.is_dir() {
        false => (", and nothing", "; if it was deleted, make it again"),
        true => (". Nothing", ""),
    };
    format!(
        "The {}{gone} could be kept, so the same command starts over. \
         If the folder was on a disk, connect that first{or_made}.",
        self::gone(folder)
    )
}

/// What becomes of the saved part of `job` when it is [`Left::Away`]. Goes
/// behind words that name the folder.
fn was_in_it(job: &JobView, unsaved: Option<&str>) -> String {
    if saved(job) == 0 {
        // Nor could it be used, wherever the folder is: a server without
        // ranges, say.
        return "What was downloaded went with it, so the same command starts over. \
                If the folder is on a disk that is not connected, connect that first."
            .into();
    }
    let saved = ui::of_total(saved(job), Size::of(job));
    match unsaved {
        None => format!(
            "The saved part ({saved}) was in it. {COMES_BACK}, and the same command goes on \
             from there."
        ),
        Some(why) => format!(
            "The saved part ({saved}) was in it, and the progress couldn't be saved: {why}. \
             The next run may start over."
        ),
    }
}

/// Why nothing is done now: the last run left something of its `jobs` in
/// `folder`, and that is still away. To start over in its place would cost what
/// was saved, and leave the old file on the disk for good. Whoever wants that
/// deletes the `record`.
pub(crate) fn still_away(jobs: &[JobView], folder: &Path, record: &Path) -> Stop {
    // The last run can have saved others in the folder that is there now.
    let is_in_it = |job: &JobView| match job.state {
        JobState::Completed => !job.dest.as_deref().is_some_and(Path::exists),
        _ => saved(job) > 0 && Left::of(job, folder) != Left::There,
    };
    let has_some = jobs.iter().any(is_in_it);
    let record = record.display();
    let next = match jobs {
        _ if !has_some => format!(
            "The last run left a file in it that can't be used. Connect its disk first, and the \
             same command starts over there. To start over without it, delete {record}."
        ),
        [
            JobView {
                state: JobState::Completed,
                dest: Some(file),
                ..
            },
        ] => format!(
            "The finished file, {}, was in it. {COMES_BACK}, and run the same command again. To \
             start over instead, delete {record}.",
            file.display()
        ),
        [job] => format!(
            "{} To start over instead, delete {record}.",
            was_in_it(job, None)
        ),
        _ => format!(
            "What the last run saved was in it. {COMES_BACK}, and the same command goes on from \
             there. To start over instead, delete {record}."
        ),
    };
    Stop::failed(format!("the {}", gone(folder))).with_next(next)
}

/// Whether a file that the last run has finished isn't where that put it.
pub(crate) fn has_lost_file(jobs: &[JobView]) -> bool {
    let is_lost = |job: &JobView| {
        job.state == JobState::Completed && job.dest.as_deref().is_some_and(dest::is_gone)
    };
    jobs.iter().any(is_lost)
}

/// What to do when a file was complete, and isn't in the `folder` it was saved
/// in any more.
pub(crate) fn file_went_away(folder: &Path) -> String {
    let shown = folder.display();
    match folder.is_dir() {
        true => format!(
            "The same command downloads it again. If the folder {shown} was on a disk that is \
             not connected now, connect that first."
        ),
        false => format!(
            "The {} too. If it was on a disk, connect that again. If it was deleted, make it \
             again, and the same command starts over.",
            gone(folder)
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
    let next = "What the last run finished was in it. If the folder is on a disk that is not \
                connected, connect that first. If it was deleted, make it again, and the same \
                command starts over.";
    Some(Stop::failed(why).with_next(next))
}

/// When a server that asked to be left alone may be asked again. As the start
/// of a sentence.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RetryAfter {
    /// Within a day: the time on the clock.
    Time(String),
    /// That would not say on which day.
    MoreThanADay,
}

impl fmt::Display for RetryAfter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Time(time) => write!(f, "Try again after {time}"),
            Self::MoreThanADay => {
                f.write_str("Try again in more than 24 hours, as the server asks")
            }
        }
    }
}

impl RetryAfter {
    /// For a server that wants to be left alone until `retry_at`, in Unix
    /// seconds. `None` when that is over.
    pub(crate) fn of(retry_at: Option<i64>) -> Option<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let now = i64::try_from(now.as_secs()).ok()?;
        Self::at(retry_at?, now, local_offset)
    }

    /// The same at `now`, with clocks that are `offset` ahead of UTC.
    fn at(at: i64, now: i64, offset: impl Fn(i64) -> Option<i32>) -> Option<Self> {
        const DAY: i64 = 24 * 60 * 60;
        let wait = at.checked_sub(now).filter(|wait| *wait > 0)?;
        if wait > DAY {
            return Some(Self::MoreThanADay);
        }
        // To the next full minute: a minute later does no harm, and one too early
        // is refused again.
        let at = at.saturating_add(59);
        let (offset, zone) = match offset(at) {
            Some(offset) => (offset, ""),
            None => (0, " UTC"),
        };
        let minutes = at.saturating_add(offset.into()).rem_euclid(DAY) / 60;
        let (hour, minute) = (minutes / 60, minutes % 60);
        Some(Self::Time(format!("{hour:02}:{minute:02}{zone}")))
    }

    /// The whole advice, when there is nothing more to say than that.
    fn with_the_same_command(&self) -> String {
        match self {
            Self::Time(_) => format!("{self} with the same command."),
            Self::MoreThanADay => "The server asks for more than 24 hours. Try again after that \
                                   with the same command."
                .to_owned(),
        }
    }
}

/// What to do about a server that limits downloads and doesn't say how long.
const SOME_TIME: &str = "Give the server some time";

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
    let after = RetryAfter::of(job.details.facts.retry_at);
    let left = Left::of(job, folder);
    // The core gives a job its place when the folder is there, or was made.
    let was_there = job.dest.is_some();
    // One that is in its place can have a trouble of its own.
    let is_gone = match job.details.facts.disk {
        Some(DiskProblem::Full { .. } | DiskProblem::NoPermission) => !folder.is_dir(),
        _ => !folder.is_dir() || left == Left::Away,
    };
    if kind == Some(FailureKind::Disk) && was_there && is_gone {
        // Whatever is left: the record names the partial file.
        let next = was_in_it(job, unsaved);
        return failed(format!("the {}", gone(folder)), Some(next), true);
    }
    let why = match kind {
        Some(FailureKind::Disk) => disk(job, reason, folder),
        // The core's words are those of the app, whose formats have marks.
        Some(FailureKind::NeedsFfmpeg) => ffmpeg::NEEDED.to_owned(),
        _ => reason.to_owned(),
    };
    if kind == Some(FailureKind::FileChanged) {
        let next = "What was downloaded is of the old file and can't be used. \
                    Run the same command to download the new one.";
        return failed(why, Some(next.into()), false);
    }
    if job.details.facts.torrent == Some(TorrentProblem::DataDamaged) && left != Left::Away {
        let (why, next) = damaged(reason);
        let of_total = ui::of_total(saved(job), Size::of(job));
        let kept = match (unsaved, left) {
            (Some(why), _) => format!(" The progress couldn't be saved: {why}."),
            (None, Left::There) => format!(" Progress kept ({of_total})."),
            _ => String::new(),
        };
        // The record has to stay in any case: it knows that this was told.
        return failed(why, Some(next.to_owned() + &kept), true);
    }
    match left {
        Left::There => {}
        Left::Away => return failed(why, Some(away(job, folder, unsaved)), true),
        Left::Nothing => {
            let is_limited = kind == Some(FailureKind::RateLimited);
            let next = match (had_data, after) {
                (false, None) if is_limited => {
                    Some(format!("{SOME_TIME}, then run the same command again."))
                }
                (true, None) if is_limited => Some(format!(
                    "Nothing could be kept. {SOME_TIME}, then run the same command to start over."
                )),
                (false, None) => None,
                (true, None) => {
                    Some("Nothing could be kept, so the same command starts over.".to_owned())
                }
                (false, Some(after)) => Some(after.with_the_same_command()),
                (true, Some(after)) => Some(format!(
                    "{after}. Nothing could be kept, so the same command starts over."
                )),
            };
            return failed(why, next, false);
        }
    }
    let kept = ui::of_total(saved(job), Size::of(job));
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
        _ if let Some(after) = after => {
            format!("{after}. The same command goes on from what is saved ({kept}).")
        }
        (_, Some(FailureKind::RateLimited)) => {
            format!("Progress kept ({kept}). {SOME_TIME}, then run the same command to go on.")
        }
        _ => format!("Progress kept ({kept}). Run the same command to retry."),
    };
    if kind == Some(FailureKind::FormatGone) {
        next += " To take another format, choose it with -f; `amd info` lists them.";
    }
    failed(why, Some(next), true)
}

/// What is wrong with files of a torrent that are not any more as it has left
/// them, and what to do. The core's `reason` names them, and its advice is for
/// the app, where a file can be left out.
fn damaged(reason: &str) -> (String, &'static str) {
    let (what, advice) = reason.rsplit_once("; ").unwrap_or((reason, ""));
    let next = if advice.contains("put the old one back") {
        "Put the old one back or move it away, and run the same command again."
    } else if advice.contains("move it away") {
        "Move it away, and run the same command again."
    } else {
        "The same command downloads those pieces again. To keep a file as it is now, move it \
         away first."
    };
    let why = format!("some data on disk didn't pass its check: {what}");
    (why, next)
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
    // A torrent writes to its files themselves.
    if job.details.torrent.is_some() {
        return dest.exists();
    }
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

/// Why the file of `job` couldn't be written into `folder`, which this names.
/// `reason` can name a file that is inside of it for as long as the download
/// runs, and is often no more than "Permission denied".
fn disk(job: &JobView, reason: &str, folder: &Path) -> String {
    let shown = folder.display();
    if let Some(DiskProblem::Full { room }) = job.details.facts.disk {
        let Some(room) = room.or_else(|| room_for(job, folder)) else {
            return format!("the disk with {shown} is full; free up some space and try again");
        };
        let free = ui::at_most(room.free);
        return match room.missing() {
            0 => format!(
                "the disk with {shown} was full for a moment; {free} are free now, so try again"
            ),
            missing => {
                // Nobody knows the size of a stream before it is there.
                let about = match job.details.total_is_estimate {
                    true => "about ",
                    false => "",
                };
                format!(
                    "not enough space on the disk with {shown}: {about}{} needed, {free} free; \
                     free up {about}{} and try again",
                    ui::at_least(room.needed),
                    ui::at_least(missing)
                )
            }
        };
    }
    let reason = plain(reason);
    // Here all files of a torrent are downloaded.
    let reason = reason
        .strip_suffix(" or leave this file out")
        .unwrap_or(&reason)
        .to_owned();
    match trouble(folder) {
        Some(why) => why,
        None if reason.contains(&*folder.to_string_lossy()) => reason,
        None => format!("couldn't write in the folder {shown}: {reason}"),
    }
}

/// How much room the rest of `job` needs in `folder` and has there, for a
/// disk that got full in the middle of a download: then nobody has looked.
/// `None`: nobody can tell.
fn room_for(job: &JobView, folder: &Path) -> Option<DiskFull> {
    /// As much as the core leaves free.
    const SPARE: u64 = 8 << 20;

    Some(DiskFull {
        needed: job.details.to_write?.saturating_add(SPARE),
        free: free_space(folder).ok()?,
    })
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
    fn the_time_to_try_again_is_told_by_the_clock_on_the_wall() {
        // 1 January 2026, 13:04:10 in UTC.
        const NOW: i64 = 1_767_272_650;
        let told = |wait: i64, offset| {
            let after = RetryAfter::at(NOW.saturating_add(wait), NOW, |_| offset);
            after.map(|after| (after.to_string(), after.with_the_same_command()))
        };
        let after = |time: &str| {
            let after = format!("Try again after {time}");
            let whole = format!("{after} with the same command.");
            Some((after, whole))
        };
        assert_eq!(told(50, Some(0)), after("13:05"));
        assert_eq!(told(51, Some(0)), after("13:06"));
        assert_eq!(told(3600, Some(-18_000)), after("09:05"));
        assert_eq!(told(3600, None), after("14:05 UTC"));
        // After midnight.
        assert_eq!(told(11 * 3600, Some(0)), after("00:05"));
        assert_eq!(told(86_400, Some(0)), after("13:05"));
        let long = "Try again in more than 24 hours, as the server asks";
        let whole = "The server asks for more than 24 hours. Try again after that with the same \
                     command.";
        for wait in [86_401, 9 * 86_400, i64::MAX] {
            let told = told(wait, Some(0)).unwrap();
            assert_eq!(told, (long.to_owned(), whole.to_owned()));
        }
        for over in [0, -1, i64::MIN] {
            assert_eq!(told(over, Some(0)), None);
        }
    }

    /// Whether or not there is a folder by now.
    #[test]
    fn a_finished_file_that_went_away_is_not_promised() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(
            file_went_away(&here),
            format!(
                "The same command downloads it again. If the folder {} was on a disk that is \
                 not connected now, connect that first.",
                here.display()
            )
        );
        assert_eq!(
            file_went_away(Path::new("/no/such/folder")),
            "The folder /no/such/folder is gone too. If it was on a disk, connect that again. If \
             it was deleted, make it again, and the same command starts over."
        );

        let mut job = away_job(FailureKind::Disk);
        assert!(!has_lost_file(&[job.clone()]), "it was not complete");
        job.state = JobState::Completed;
        assert!(has_lost_file(&[job.clone()]));
        job.dest = Some(std::env::current_exe().unwrap());
        assert!(!has_lost_file(&[job]));
    }

    /// The words of the core for each of them.
    #[test]
    fn damaged_files_of_a_torrent_come_with_what_can_be_done_here() {
        let again = "The same command downloads those pieces again. To keep a file as it is now, \
                     move it away first.";
        let away = "Move it away, and run the same command again.";
        let back = "Put the old one back or move it away, and run the same command again.";
        for (what, advice, next) in [
            (
                "/d/a; b has changed since it was downloaded",
                "try again to download its damaged parts anew, or leave this file out",
                again,
            ),
            (
                "the files have changed since they were downloaded",
                "try again to download the damaged parts anew",
                again,
            ),
            (
                "/d/a isn't the file that was downloaded any more, so nothing is written to it",
                "move it away or leave this file out",
                away,
            ),
            (
                "/d/a was there before the torrent and has changed since, so nothing is written \
                 to it",
                "put the old one back, move it away or leave this file out",
                back,
            ),
        ] {
            let mut job = away_job(FailureKind::Other);
            job.details.out_of_reach = None;
            job.details.facts.torrent = Some(TorrentProblem::DataDamaged);
            let reason = format!("{what}; {advice}");
            let failed = explain(&job, &reason, true, Path::new("/no/such/folder"), None);
            assert!(failed.keep, "the record knows that this was told");
            let words = failed.stop.words().unwrap();
            let why = format!("some data on disk didn't pass its check: {what}");
            assert_eq!(words.why, why);
            assert_eq!(words.next.as_deref(), Some(next));
        }
    }

    /// What to do next after a limit that left nothing on the disk.
    fn after_a_limit(retry_at: Option<i64>, had_data: bool) -> Option<String> {
        let mut job = away_job(FailureKind::RateLimited);
        job.details.out_of_reach = None;
        job.details.facts.retry_at = retry_at;
        let failed = explain(&job, "x", had_data, Path::new("/no/such/folder"), None);
        assert!(!failed.keep);
        failed.stop.words().unwrap().next.clone()
    }

    #[test]
    fn a_wait_of_more_than_a_day_is_told_in_a_sentence() {
        let told = |had_data| after_a_limit(Some(i64::MAX), had_data).unwrap();
        assert_eq!(
            told(false),
            "The server asks for more than 24 hours. Try again after that with the same command."
        );
        assert_eq!(
            told(true),
            "Try again in more than 24 hours, as the server asks. Nothing could be kept, so the \
             same command starts over."
        );
    }

    #[test]
    fn a_limit_without_a_time_has_a_next_step_too() {
        // Also when the time it named is over.
        for retry_at in [None, Some(0)] {
            let told = |had_data| after_a_limit(retry_at, had_data).unwrap();
            assert_eq!(
                told(false),
                "Give the server some time, then run the same command again."
            );
            assert_eq!(
                told(true),
                "Nothing could be kept. Give the server some time, then run the same command to \
                 start over."
            );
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
                    ". Connect its disk again, or put the folder back, and the same command \
                     goes on from there.",
                ),
                (
                    Some("no room"),
                    ", and the progress couldn't be saved: no room. The next run may start over.",
                ),
            ] {
                let failed = explain(&away_job(kind), "x", true, folder, unsaved);
                assert!(failed.keep, "{kind:?}");
                let next = failed.stop.words().unwrap().next.clone().unwrap();
                let part = "The saved part (1.00 KB of 4.00 KB) was in it";
                assert_eq!(next, format!("{start}{part}{end}"));
            }
        }
    }

    /// Whatever the words say of the folder, they name the file to delete.
    #[test]
    fn a_folder_that_is_still_away_is_named_with_the_record() {
        let folder = Path::new("/no/such/folder");
        let record = Path::new("/data/a.sqlite3");
        let begun = away_job(FailureKind::Disk);
        let mut useless = begun.clone();
        useless.details.out_of_reach = Some(0);
        let mut finished = begun.clone();
        finished.state = JobState::Completed;
        finished.details.out_of_reach = None;
        // One that was saved in another folder since is not in the one that
        // is gone.
        let mut elsewhere = finished.clone();
        elsewhere.dest = Some(std::env::current_exe().unwrap());

        let no_use = "The last run left a file in it that can't be used. Connect its disk first, \
                      and the same command starts over there. To start over without it, delete \
                      /data/a.sqlite3.";
        let some = "What the last run saved was in it. Connect its disk again, or put the folder \
                    back, and the same command goes on from there. To start over instead, delete \
                    /data/a.sqlite3.";
        for (jobs, next) in [
            (
                vec![begun.clone()],
                "The saved part (1.00 KB of 4.00 KB) was in it. Connect its disk again, or put \
                 the folder back, and the same command goes on from there. To start over instead, \
                 delete /data/a.sqlite3.",
            ),
            (vec![useless.clone()], no_use),
            (vec![useless.clone(), begun], some),
            (
                vec![finished.clone()],
                "The finished file, /no/such/folder/a.bin, was in it. Connect its disk again, or \
                 put the folder back, and run the same command again. To start over instead, \
                 delete /data/a.sqlite3.",
            ),
            (vec![finished, useless.clone()], some),
            (vec![useless, elsewhere], no_use),
        ] {
            let stop = still_away(&jobs, folder, record);
            let words = stop.words().unwrap();
            assert_eq!(words.why, "the folder /no/such/folder is gone");
            assert_eq!(words.next.as_deref(), Some(next));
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
        // The core has not found it either, and the folder can be another's.
        assert_eq!(Left::of(&job, &folder), Left::Away);
        let failed = explain(&job, "x", true, &folder, None);
        assert!(failed.keep);
        let words = failed.stop.words().unwrap();
        let shown = folder.display();
        assert_eq!(
            words.why,
            format!("the folder {shown} is gone, and another one is in its place")
        );
        let next = words.next.as_deref().unwrap();
        assert!(
            next.contains(" was in it. Connect its disk again"),
            "{next}"
        );
        // That one may have a trouble of its own.
        job.details.facts.disk = Some(DiskProblem::Full { room: None });
        let failed = explain(&job, "x", true, &folder, None);
        assert!(failed.keep);
        let words = failed.stop.words().unwrap();
        assert!(words.why.contains(" full"), "{}", words.why);
        let next = words.next.as_deref().unwrap();
        let start = format!("The folder {shown} is gone, and another one is in its place. ");
        assert!(next.starts_with(&start), "{next}");
        // The core has found it, and it was deleted since.
        job.downloaded = KIB;
        job.details.out_of_reach = None;
        assert_eq!(Left::of(&job, &folder), Left::Nothing);
        fs::remove_dir(&folder).unwrap();
        assert_eq!(Left::of(&job, &folder), Left::Away);
    }

    #[test]
    fn a_partial_file_of_no_use_stays_known_while_its_folder_is_away() {
        let exe = std::env::current_exe().unwrap();
        let name = format!("amd-no-use-{}", std::process::id());
        let folder = exe.with_file_name(name);
        let mut job = away_job(FailureKind::Network);
        job.dest = Some(folder.join("a.bin"));
        job.details.out_of_reach = Some(0);
        let shown = folder.display();
        let next = |job: &JobView| {
            let failed = explain(job, "x", true, &folder, None);
            let words = failed.stop.words().unwrap();
            (failed.keep, words.next.clone().unwrap())
        };

        let gone = format!("The folder {shown} is gone, and nothing could be kept, ");
        let (keep, words) = next(&job);
        assert!(keep && words.starts_with(&gone), "{words}");
        // Another one is in its place.
        std::fs::create_dir_all(&folder).unwrap();
        let gone = format!(
            "The folder {shown} is gone, and another one is in its place. Nothing could be kept, "
        );
        let (keep, words) = next(&job);
        assert!(keep && words.starts_with(&gone), "{words}");
        job.details.failure = Some(FailureKind::Disk);
        let (keep, words) = next(&job);
        assert!(
            keep && words.starts_with("What was downloaded went with it, "),
            "{words}"
        );
        // It is back, and the core can take the file away.
        std::fs::write(folder.join("a.bin.amdpart"), "x").unwrap();
        assert_eq!(Left::of(&job, &folder), Left::Nothing);
        let (keep, words) = next(&job);
        assert_eq!(
            (keep, &*words),
            (
                false,
                "Nothing could be kept, so the same command starts over."
            )
        );
        std::fs::remove_dir_all(&folder).unwrap();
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
    fn a_full_disk_is_told_with_the_folder_and_how_much_to_free() {
        const MB: u64 = KIB * KIB;

        let folder = Path::new("/no/such/folder");
        // It names a piece that nobody has heard of.
        let reason = "couldn't write /no/such/folder/.amd-1/0/7.part: No space left on device";
        let mut job = away_job(FailureKind::Disk);
        for (needed, free, want) in [
            (
                4 << 50,
                300 * MB,
                "not enough space on the disk with /no/such/folder: 4096 TB needed, \
                 300 MB free; free up 4096 TB and try again",
            ),
            // Enough is freed by whoever goes by this.
            (
                2 * MB + 1,
                MB - 1,
                "not enough space on the disk with /no/such/folder: 2.01 MB needed, \
                 1023 KB free; free up 1.01 MB and try again",
            ),
            (
                MB,
                9 * MB,
                "the disk with /no/such/folder was full for a moment; 9.00 MB are free now, \
                 so try again",
            ),
        ] {
            let room = Some(DiskFull { needed, free });
            job.details.facts.disk = Some(DiskProblem::Full { room });
            assert_eq!(disk(&job, reason, folder), want);
        }

        // The write failed, and nobody had counted.
        job.details.facts.disk = Some(DiskProblem::Full { room: None });
        assert_eq!(
            disk(&job, reason, folder),
            "the disk with /no/such/folder is full; free up some space and try again"
        );
        // More than any disk has. The nearest folder there is counts.
        job.details.to_write = Some((4 << 50) - 8 * MB);
        let words = disk(&job, reason, folder);
        let start = "not enough space on the disk with /no/such/folder: 4096 TB needed, ";
        assert!(words.starts_with(start), "{words}");
        // Nobody knows the size of a stream before it is there.
        job.details.total_is_estimate = true;
        let words = disk(&job, reason, folder);
        assert!(words.contains(": about 4096 TB needed, "), "{words}");
        assert!(words.contains("; free up about "), "{words}");
    }
}
