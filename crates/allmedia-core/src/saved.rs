//! What a download leaves in the database: how far it is, to go on from, and
//! which files on the disk are its own.

use std::{
    fs::Metadata,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use allmedia_assemble::ResumeRecord;
use allmedia_engine::{RangeProgress, ResumeState, Segment};
use allmedia_store::JobId;
use serde::{Deserialize, Serialize};

use crate::{
    naming::{is_empty_file, part_path, work_path},
    ranges::{JobRange, job_ranges},
};

/// How far a download is. The store keeps it as text in its `resume`
/// column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Saved {
    /// One file, in the engine's own form. That is what every version of
    /// the app has written, so it has no name around it.
    File(ResumeState),
    /// Parts in a work folder: `{"assembly": …}`.
    Parts(ResumeRecord),
}

/// Tells a file, or a folder, from any other that has its name later. It stays
/// the same while the file is written to, cut short or renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileId {
    /// When it was made, in nanoseconds since 1970. Not every file system
    /// knows, and the coarsest count in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<u64>,
    /// Its number in the file system, which std tells on Unix alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ino: Option<u64>,
}

impl FileId {
    /// Of a file that the system says nothing of.
    const NOTHING: Self = Self {
        created: None,
        ino: None,
    };

    /// `None` if there is no file at `path`, or it can't be looked at. A
    /// link is not followed: the app makes none.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        let found = std::fs::symlink_metadata(path).ok()?;
        found.is_file().then(|| Self::of(&found))
    }

    pub(crate) fn of(found: &Metadata) -> Self {
        #[cfg(unix)]
        let ino = Some(std::os::unix::fs::MetadataExt::ino(found));
        #[cfg(not(unix))]
        let ino = None;
        Self {
            created: found.created().ok().and_then(nanos),
            ino,
        }
    }

    /// Whether this is the file at `path`.
    pub(crate) fn is_at(self, path: &Path) -> bool {
        Self::at(path).is_some_and(|found| self.is(found))
    }

    /// The time counts where it is known, and not the number: one that is
    /// free again goes to the next new file on some file systems (ext4), and
    /// on others the number of a file changes when it gets its first bytes or
    /// its disk is connected again (exFAT). The number of the disk is not
    /// even kept, for it is given out anew each time.
    ///
    /// A copy that has kept the time passes for the file itself, as after a
    /// move to another disk.
    pub(crate) fn is(self, other: Self) -> bool {
        match (self.created, other.created) {
            (Some(own), Some(other)) => own == other,
            _ => self.ino.is_some() && self.ino == other.ino,
        }
    }
}

/// A finished file as the download left it. One that somebody has written to
/// since is not the same any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileMark {
    #[serde(flatten)]
    id: FileId,
    len: u64,
    /// When it was written to last, in nanoseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<u64>,
}

impl FileMark {
    /// See [`FileId::at`].
    pub(crate) fn at(path: &Path) -> Option<Self> {
        let found = std::fs::symlink_metadata(path).ok()?;
        found.is_file().then(|| Self::of(&found))
    }

    pub(crate) fn of(found: &Metadata) -> Self {
        Self {
            id: FileId::of(found),
            len: found.len(),
            modified: found.modified().ok().and_then(nanos),
        }
    }

    pub(crate) fn id(self) -> FileId {
        self.id
    }

    pub(crate) fn is(self, other: Self) -> bool {
        self.id.is(other.id) && self.len == other.len && self.modified == other.modified
    }

    /// Whether this other file is a copy of it that has kept the time, as those
    /// have that come from a backup or go to another disk. A file that somebody
    /// has written on their own has a time of its own.
    pub(crate) fn is_copied_to(self, path: &Path) -> bool {
        let copy = Self::at(path);
        let is_alike = |copy: Self| self.len == copy.len && self.modified == copy.modified;
        self.modified.is_some() && copy.is_some_and(is_alike)
    }
}

fn nanos(time: SystemTime) -> Option<u64> {
    let since = time.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

/// What is at the place of a finished file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finished {
    /// The file that was downloaded, as it was.
    Own,
    /// Another one, or the same and changed since. Or nobody can tell.
    Anothers,
    Nothing,
}

impl Finished {
    /// `mark` is what was saved about the file. Jobs from before that was
    /// done have none, and then `total`, the size of the download, has to
    /// do.
    pub(crate) fn at(path: &Path, mark: Option<FileMark>, total: Option<u64>) -> Self {
        let found = match std::fs::symlink_metadata(path) {
            Ok(found) => found,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Self::Nothing;
            }
            Err(_) => return Self::Anothers,
        };
        let is_own = found.is_file()
            && match mark {
                Some(mark) => mark.is(FileMark::of(&found)),
                None => total == Some(found.len()),
            };
        if is_own { Self::Own } else { Self::Anothers }
    }
}

/// How the partial file of a download is told from another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    /// By its size. That says little, for a partial file has its full size from
    /// the start, but it takes no time: for the actor, and for what is looked
    /// at again before anything is made of it ([`Kept`]).
    Size,
    /// Also by some of what is in it. This reads a few megabytes, on a disk
    /// that may be slow, so it must not be done where others wait for it.
    Content,
}

/// What a run has found in the partial file that its job left. It looks before
/// it asks for the place of the file, so that the actor need not.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kept {
    /// The file that was looked at.
    file: FileId,
    /// It has the bytes that were saved, as far as [`Look::Content`] can tell.
    is_in: bool,
}

impl Kept {
    /// Looks at the file at `part`. Blocks. `None` if there is none, or
    /// nothing of one file was saved.
    pub(crate) fn look(saved: &Saved, part: &Path) -> Option<Self> {
        if !matches!(saved, Saved::File(state) if state.downloaded() > 0) {
            return None;
        }
        let file = FileId::at(part)?;
        Some(Self {
            file,
            is_in: !saved.is_not_at(part, Look::Content),
        })
    }

    /// Whether the file at `part` is still the one that was looked at, and has
    /// the bytes.
    pub(crate) fn is_at(self, part: &Path) -> bool {
        self.is_in && self.file.is_at(part)
    }
}

/// Whether the file at `part`, where the partial file of a job goes, is the
/// job's own, as far as `look` can tell. `id` is what was saved about that
/// file when it was made, and `saved` how far the download is.
///
/// If it is not known to be the same file, what is in it tells. It is for
/// jobs from before the id was saved, and for a folder that was copied: then
/// it is another file with the same data. That is not enough to write to one
/// that is known to be another, or to delete it ([`is_other_part`]): another
/// download of the same link has made a file just like it, and only some of
/// what is in it is looked at. What that one has not loaded yet can be between.
pub(crate) fn is_own_part(
    id: Option<FileId>,
    saved: Option<&Saved>,
    part: &Path,
    look: Look,
) -> bool {
    let is_known = match (id, FileId::at(part)) {
        (Some(id), Some(found)) if id.is(found) => return true,
        (id, found) => id.is_some() && found.is_some(),
    };
    match saved {
        Some(saved) if !saved.is_empty_file() => !saved.is_not_at(part, look),
        // There is nothing it could be known by, and nothing to lose if it
        // is taken for another's.
        _ => !is_known || is_empty_file(part),
    }
}

/// Whether the file at `part` is known not to be the one that was made for
/// the job. Such a file is never deleted, whatever is in it.
pub(crate) fn is_other_part(id: Option<FileId>, part: &Path) -> bool {
    let other = |id: FileId| FileId::at(part).is_some_and(|found| !id.is(found));
    id.is_some_and(other)
}

/// Whether the data that a [`Saved`] describes is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnDisk {
    /// As far as can be told: see [`Saved::on_disk`].
    There,
    /// The partial file was deleted or is another one, or the work folder of
    /// the job is gone.
    Gone,
    /// The folder of the download is not there, or is another one by now
    /// ([`Home`], [`HomeId`]). It was deleted, or it is on a disk
    /// that is, with everything in it, only not connected.
    Away,
}

/// The folder of a download as it is while that runs. Where a disk is
/// connected there is often a folder also without it, and that one has nothing
/// of what is on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Home {
    folder: PathBuf,
    /// The number of the disk it is on, which std tells on Unix alone. It is
    /// good for as long as the disk is connected ([`FileId::is`]).
    disk: Option<u64>,
}

impl Home {
    /// Of a download whose file is to be `dest`. `None` if there is no such
    /// folder.
    pub(crate) fn of(dest: &Path) -> Option<Self> {
        let folder = dest.parent()?;
        let found = std::fs::metadata(folder).ok().filter(Metadata::is_dir)?;
        Some(Self {
            folder: folder.to_owned(),
            disk: disk_of(&found),
        })
    }

    /// Whether the folder for `dest` is still this one: there, and on the
    /// same disk. A disk that has been away for a moment doesn't pass for the
    /// same.
    pub(crate) fn is_still(&self, dest: &Path) -> bool {
        Self::of(dest).is_some_and(|now| now == *self)
    }

    /// The same folder with its disk gone, for tests.
    #[cfg(all(test, unix))]
    pub(crate) fn elsewhere(mut self) -> Self {
        self.disk = self.disk.map(|disk| !disk);
        self
    }
}

/// What is saved about the folder of a download, to know it again when its disk
/// has been away, or the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HomeId {
    folder: FileId,
    /// Of the top folder of its disk.
    disk: FileId,
}

impl HomeId {
    /// Of a download whose file is to be `dest`.
    pub(crate) fn of(dest: &Path) -> Option<Self> {
        let folder = dest.parent()?;
        let found = std::fs::metadata(folder).ok().filter(Metadata::is_dir)?;
        let (disk, _) = top_of_disk(&std::fs::canonicalize(folder).ok()?)?;
        Some(Self {
            folder: FileId::of(&found),
            disk,
        })
    }

    /// Whether the folder of `dest` is gone, or not the one that `home` was
    /// saved about. `None`: there is one, and nobody can tell.
    pub(crate) fn is_gone(home: Option<Self>, dest: &Path) -> Option<bool> {
        match std::fs::metadata(dest.parent()?) {
            Ok(found) if found.is_dir() => {
                let (own, found) = (home?.folder, FileId::of(&found));
                // FAT and exFAT know no time for the top folder of a disk, and
                // say 1970 of each.
                let is_nameless = own.created == Some(0) && found.created == Some(0);
                (!is_nameless).then(|| !own.is(found))
            }
            Ok(_) => Some(true),
            // One that can't be looked at just now is not gone.
            Err(e) => Some(matches!(
                e.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory
            )),
        }
    }

    /// Whether its disk is one of those that `dest` is on, whatever became of
    /// the folder: the disk of that, or one that has the place where another
    /// is connected. What a download has made there is out of sight then, and
    /// will not come back with any disk.
    pub(crate) fn has_its_disk(self, dest: &Path) -> bool {
        let there = dest.ancestors().skip(1).find(|path| path.is_dir());
        // Links can lead to another disk.
        let mut there = there.and_then(|path| std::fs::canonicalize(path).ok());
        while let Some((disk, top)) = there.and_then(|path| top_of_disk(&path)) {
            if self.disk.is(disk) {
                return true;
            }
            there = top.parent().map(Path::to_owned);
        }
        // Not every system says anything of the top folder.
        self.disk == FileId::NOTHING
    }
}

/// A folder that was made for a download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MadeFolder {
    path: PathBuf,
    /// Somebody can have put another one in its place.
    id: FileId,
}

impl MadeFolder {
    /// The folders that have to be made for `folder`, the innermost first. The
    /// download folder and those that it is in are not among them: whoever
    /// made those, they stay.
    pub(crate) fn missing(folder: &Path, downloads: &Path) -> Vec<PathBuf> {
        let is_missing = |path: &&Path| matches!(path.try_exists(), Ok(false));
        let missing = folder.ancestors().take_while(is_missing);
        let own = missing.filter(|path| !downloads.starts_with(path));
        own.map(Path::to_owned).collect()
    }

    /// These, now that they were made.
    pub(crate) fn of(made: Vec<PathBuf>) -> Vec<Self> {
        let id = |path: &Path| std::fs::symlink_metadata(path).ok().map(|m| FileId::of(&m));
        (made.into_iter())
            .filter_map(|path| {
                Some(Self {
                    id: id(&path)?,
                    path,
                })
            })
            .collect()
    }

    /// Whether this one is still at its place.
    fn is_there(&self) -> bool {
        std::fs::symlink_metadata(&self.path)
            .is_ok_and(|found| found.is_dir() && self.id.is(FileId::of(&found)))
    }

    /// Takes the folders away that have nothing in them, and returns those that
    /// have.
    pub(crate) fn remove(made: Vec<Self>) -> Vec<Self> {
        let mut left = made;
        left.retain(|folder| folder.is_there() && std::fs::remove_dir(&folder.path).is_err());
        left
    }

    /// Whether this is `folder` or one that it is in.
    pub(crate) fn has(&self, folder: &Path) -> bool {
        folder.starts_with(&self.path)
    }
}

/// The top folder of the disk that `folder` is on, which has no links in it.
fn top_of_disk(folder: &Path) -> Option<(FileId, PathBuf)> {
    let disk = disk_of(&std::fs::metadata(folder).ok()?);
    let on_disk = folder.ancestors().map_while(|path| {
        let found = std::fs::metadata(path).ok()?;
        (disk_of(&found) == disk).then(|| (FileId::of(&found), path))
    });
    let (id, path) = on_disk.last()?;
    Some((id, path.to_owned()))
}

#[cfg(unix)]
fn disk_of(found: &Metadata) -> Option<u64> {
    Some(std::os::unix::fs::MetadataExt::dev(found))
}

#[cfg(not(unix))]
fn disk_of(_: &Metadata) -> Option<u64> {
    None
}

/// The stored form of [`Saved::Parts`].
#[derive(Serialize, Deserialize)]
struct Assembly<T> {
    assembly: T,
}

impl Saved {
    pub(crate) fn read(text: &str) -> serde_json::Result<Self> {
        if let Ok(parts) = serde_json::from_str::<Assembly<ResumeRecord>>(text) {
            return Ok(Self::Parts(parts.assembly));
        }
        serde_json::from_str(text).map(Self::File)
    }

    /// `None` if it can't be written, which is as good as nothing saved.
    pub(crate) fn to_json(&self) -> Option<String> {
        match self {
            Self::File(state) => serde_json::to_string(state),
            Self::Parts(record) => serde_json::to_string(&Assembly { assembly: record }),
        }
        .ok()
    }

    /// Bytes on disk.
    pub(crate) fn downloaded(&self) -> u64 {
        match self {
            Self::File(state) => state.downloaded(),
            Self::Parts(record) => record.downloaded(),
        }
    }

    /// Which bytes those are. `None` where a part is a stream, or not begun.
    pub(crate) fn ranges(&self) -> Option<Vec<JobRange>> {
        match self {
            Self::File(state) => {
                let at_rest = |segment: &Segment| RangeProgress {
                    segment: *segment,
                    is_receiving: false,
                };
                Some(job_ranges(state.segments.iter().map(at_rest)))
            }
            Self::Parts(record) => record.ranges().map(job_ranges),
        }
    }

    /// One file with none of its bytes on disk.
    fn is_empty_file(&self) -> bool {
        matches!(self, Self::File(state) if state.downloaded() == 0)
    }

    /// Looks for the data of job `id`, whose file is to be `dest`.
    pub(crate) fn on_disk(&self, dest: &Path, id: JobId, look: Look) -> OnDisk {
        if !dest.parent().is_some_and(Path::is_dir) {
            return OnDisk::Away;
        }
        let is_gone = match self {
            Self::File(_) => self.is_not_at(&part_path(dest), look),
            Self::Parts(_) => match std::fs::metadata(work_path(dest, id)) {
                Ok(work) => !work.is_dir(),
                Err(e) => e.kind() == ErrorKind::NotFound,
            },
        };
        if is_gone { OnDisk::Gone } else { OnDisk::There }
    }

    /// Whether the partial file of this download is not the one at `part`, or
    /// there is none.
    ///
    /// Parts have a folder of their own, and their partial file only keeps
    /// the name: one with something in it is another download's.
    ///
    /// Of a single file the engine tells, by its length and by some of what
    /// is in it ([`ResumeState::is_in`]). A record from before it could do that
    /// knows only the length.
    pub(crate) fn is_not_at(&self, part: &Path, look: Look) -> bool {
        let Self::File(state) = self else {
            return !is_empty_file(part);
        };
        // A disk that doesn't answer has the file, as far as can be told.
        if state.downloaded() > 0 && look == Look::Content {
            return !state.is_in(part).unwrap_or(true);
        }
        match std::fs::metadata(part) {
            // If no bytes are claimed there is nothing it could lack.
            Ok(found) => state.downloaded() > 0 && !(found.is_file() && found.len() == state.total),
            Err(e) => matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
        }
    }

    /// Whether the size of the download is worked out, and not known.
    pub(crate) fn is_estimated(&self) -> bool {
        match self {
            Self::File(_) => false,
            Self::Parts(record) => record.is_estimated(),
        }
    }

    /// The bytes that are still to be written, with all that is made of the
    /// parts. `None`: not known.
    pub(crate) fn to_write(&self) -> Option<u64> {
        match self {
            Self::File(state) => Some(state.total.saturating_sub(state.downloaded())),
            Self::Parts(record) => record.to_write(),
        }
    }

    /// The size of the whole download, if this says so for certain.
    pub(crate) fn total(&self) -> Option<u64> {
        match self {
            Self::File(state) => Some(state.total),
            Self::Parts(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_file_and_parts_are_told_apart_and_read_back() {
        // As the app wrote it before it could join parts.
        let file = r#"{"total":100,"etag":"\"a\"","last_modified":null,
            "segments":[{"start":0,"end":99,"downloaded":40}]}"#;
        let saved = Saved::read(file).unwrap();
        assert!(matches!(saved, Saved::File(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (40, Some(100)));
        assert_eq!((saved.to_write(), saved.is_estimated()), (Some(60), false));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        let parts = r#"{"assembly":{"version":1,"parts":[
            {"shape":"file","saved":{"complete":{"bytes":7}}},
            {"shape":"file","saved":"nothing"}]}}"#;
        let saved = Saved::read(parts).unwrap();
        assert!(matches!(saved, Saved::Parts(_)), "{saved:?}");
        assert_eq!((saved.downloaded(), saved.total()), (7, None));
        assert_eq!(Saved::read(&saved.to_json().unwrap()).unwrap(), saved);

        assert!(Saved::read("{}").is_err());
    }

    /// Every job's record is read when the app starts.
    #[test]
    fn a_record_with_numbers_that_cannot_be_is_no_reason_to_crash() {
        let max = u64::MAX;
        let file = format!(
            r#"{{"total":{max},"etag":null,"last_modified":null,"segments":[
                {{"start":{max},"end":0,"downloaded":{max}}},
                {{"start":3,"end":{max},"downloaded":{max}}}]}}"#
        );
        assert!(Saved::read(&file).unwrap().ranges().is_some());
        let parts = format!(
            r#"{{"assembly":{{"version":1,"parts":[
                {{"saved":{{"file":{file}}},"shape":"file H.264 (MP4)"}},
                {{"saved":{{"file":{file}}},"shape":"file AAC (M4A)"}}]}}}}"#
        );
        assert!(Saved::read(&parts).unwrap().ranges().is_some());
    }

    /// An empty folder of the test's own.
    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("amd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_folder_is_known_from_the_one_that_takes_its_place() {
        let folder = folder("home-id");
        let (home, away) = (folder.join("home"), folder.join("away"));
        let dest = home.join("a");
        assert_eq!(HomeId::of(&dest), None);
        std::fs::create_dir(&home).unwrap();
        let id = HomeId::of(&dest);
        let has_its_disk = || id.unwrap().has_its_disk(&dest);
        std::fs::write(&dest, "some").unwrap();
        assert_eq!(HomeId::is_gone(id, &dest), Some(false));
        // Nothing to tell it by.
        assert_eq!(HomeId::is_gone(None, &dest), None);
        assert!(has_its_disk());

        std::fs::rename(&home, &away).unwrap();
        for id in [id, None] {
            assert_eq!(HomeId::is_gone(id, &dest), Some(true));
        }
        // It is the folder that has gone, and not the disk.
        assert!(has_its_disk());
        std::fs::create_dir(&home).unwrap();
        assert_eq!(HomeId::is_gone(id, &dest), Some(true));
        assert!(has_its_disk());
        std::fs::remove_dir(&home).unwrap();
        std::fs::write(&home, "in the way").unwrap();
        assert_eq!(HomeId::is_gone(None, &dest), Some(true));

        std::fs::remove_file(&home).unwrap();
        std::fs::rename(&away, &home).unwrap();
        assert_eq!(HomeId::is_gone(id, &dest), Some(false));
        // On a disk that is not connected.
        let another = HomeId {
            disk: id.unwrap().folder,
            ..id.unwrap()
        };
        assert!(!another.has_its_disk(&dest));
        // FAT says the same of the top of every disk.
        let nameless = |created| {
            let id = FileId {
                created: Some(created),
                ino: Some(2),
            };
            let home = HomeId {
                folder: id,
                disk: id,
            };
            HomeId::is_gone(Some(home), &dest)
        };
        assert_eq!([0, 1].map(nameless), [Some(true); 2]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_is_known_whatever_is_written_to_it_and_no_other_is() {
        let folder = folder("file-id");
        let (part, dest) = (folder.join("a.amdpart"), folder.join("a"));
        std::fs::write(&part, "").unwrap();
        let id = FileId::at(&part).unwrap();
        for text in ["some data", "less", ""] {
            std::fs::write(&part, text).unwrap();
            assert!(id.is(FileId::at(&part).unwrap()), "{text:?}");
        }
        std::fs::rename(&part, &dest).unwrap();
        assert!(id.is(FileId::at(&dest).unwrap()));
        std::fs::write(&part, "").unwrap();
        assert!(!id.is(FileId::at(&part).unwrap()));
        assert_eq!(FileId::at(&folder), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_number_of_a_file_counts_where_its_age_is_not_known() {
        let id = |created, ino| FileId { created, ino };
        assert!(id(Some(5), Some(1)).is(id(Some(5), Some(2))));
        assert!(!id(Some(5), Some(1)).is(id(Some(6), Some(1))));
        assert!(id(None, Some(1)).is(id(Some(6), Some(1))));
        assert!(!id(None, Some(1)).is(id(None, Some(2))));
        assert!(!id(None, None).is(id(None, None)), "nobody knows");
    }

    #[test]
    fn a_partial_file_is_the_jobs_by_its_id_or_by_what_is_in_it() {
        let folder = folder("own-part");
        let part = folder.join("a.amdpart");
        let state = |downloaded| {
            let text = format!(
                r#"{{"total":4,"etag":null,"last_modified":null,
                    "segments":[{{"start":0,"end":3,"downloaded":{downloaded}}}]}}"#
            );
            Saved::read(&text).unwrap()
        };
        let parts = Saved::read(r#"{"assembly":{"version":1,"parts":[]}}"#).unwrap();
        let (some, none) = (state(2), state(0));

        std::fs::write(&part, "cut").unwrap();
        let own = FileId::at(&part);
        for saved in [None, Some(&some), Some(&none), Some(&parts)] {
            for look in [Look::Size, Look::Content] {
                assert!(is_own_part(own, saved, &part, look), "{saved:?}");
            }
        }
        assert!(!is_other_part(own, &part));
        // Another file: with the length of the job's own, with some other,
        // and with nothing in it.
        for (text, by_length, by_emptiness) in [
            ("data", true, false),
            ("theirs", false, false),
            ("", false, true),
        ] {
            std::fs::remove_file(&part).unwrap();
            std::fs::write(&part, text).unwrap();
            assert!(is_other_part(own, &part), "{text}");
            assert!(!is_other_part(None, &part), "{text}");
            assert_eq!(
                is_own_part(own, Some(&some), &part, Look::Content),
                by_length,
                "{text}"
            );
            for saved in [None, Some(&none), Some(&parts)] {
                let is_own = is_own_part(own, saved, &part, Look::Content);
                assert_eq!(is_own, by_emptiness, "{text}: {saved:?}");
            }
            // As before there was an id.
            assert_eq!(
                is_own_part(None, Some(&some), &part, Look::Content),
                by_length
            );
            assert_eq!(
                is_own_part(None, Some(&parts), &part, Look::Content),
                by_emptiness
            );
            assert!(is_own_part(None, None, &part, Look::Content));
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
