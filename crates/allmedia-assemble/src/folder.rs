//! The work folder: who has it, what is in it, and how it goes away.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{AssembleError, assembly::absolute};

/// Marks a folder as an assembly's, and is locked while one runs in it.
const LOCK_FILE: &str = "assembly.lock";
/// What the parts are whose bytes are in the folder: see
/// [`WorkFolder::note_shapes`].
const PARTS_FILE: &str = "parts.json";
/// See [`Note`].
const NOTE_FILE: &str = "output.json";

/// How long a start waits for an earlier run to leave the folder: one that
/// was just dropped still writes out what it holds, and the last sync of a
/// file can take seconds on a busy disk. A pause ends the wait.
const LONGEST_WAIT: Duration = Duration::from_secs(15);
const LOOK_AGAIN: Duration = Duration::from_millis(20);
/// How long a start puts up with what it can meet in a folder that another
/// run is removing. That takes a moment. What is still so after this time has
/// another reason, such as a drive that is not there.
const LONGEST_REMOVAL: Duration = Duration::from_secs(1);
/// See [`remove_dir`].
const LONGEST_STRAGGLER: Duration = Duration::from_secs(2);

/// Runs file work where it may block.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)
}

/// The right to work in a folder. One run has it at a time, across all
/// processes; the system takes it back when the process ends.
#[derive(Debug)]
pub(crate) struct WorkFolder {
    path: PathBuf,
    /// Held, not read. `None` once the folder is given back.
    lock: Mutex<Option<File>>,
}

impl WorkFolder {
    /// Takes the folder, creating it when it is missing. Waits a few seconds
    /// for an earlier run to leave it, or to remove it.
    pub(crate) async fn claim(path: &Path) -> Result<Self, AssembleError> {
        let claimed = Self::claim_unless(path, std::future::pending()).await?;
        // Never: nothing stops it.
        claimed.ok_or_else(|| AssembleError::Busy {
            work: path.to_owned(),
        })
    }

    /// The same, but `None` if the wait is ended by `stopped`. What it does with
    /// the disk is waited for all the same: a folder that is made later would
    /// turn up when nobody has a use for it any more.
    pub(crate) async fn claim_unless(
        path: &Path,
        stopped: impl Future<Output = ()>,
    ) -> Result<Option<Self>, AssembleError> {
        tokio::pin!(stopped);
        let give_up = Instant::now() + LONGEST_WAIT;
        let mut vanishing_since = None;
        loop {
            let wanted = path.to_owned();
            let taken = blocking(move || try_claim(&wanted))
                .await
                .map_err(|error| AssembleError::io(path, error))?;
            match taken {
                Ok(Some(folder)) => return Ok(Some(folder)),
                Ok(None) => vanishing_since = None,
                Err(error)
                    if may_pass(&error)
                        && vanishing_since.get_or_insert_with(Instant::now).elapsed()
                            < LONGEST_REMOVAL => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= give_up {
                return Err(AssembleError::Busy {
                    work: path.to_owned(),
                });
            }
            tokio::select! {
                () = &mut stopped => return Ok(None),
                () = tokio::time::sleep(LOOK_AGAIN) => {}
            }
        }
    }

    /// Where a file part is once it is complete.
    pub(crate) fn file(&self, index: usize) -> PathBuf {
        file(&self.path, index)
    }

    /// Where a stream part's pieces land.
    pub(crate) fn stream(&self, index: usize) -> PathBuf {
        stream(&self.path, index)
    }

    /// Where a stream part is after its pieces were joined.
    pub(crate) fn joined(&self, index: usize) -> PathBuf {
        joined(&self.path, index)
    }

    /// Where a stream part of sound without a container is before that.
    pub(crate) fn raw(&self, index: usize) -> PathBuf {
        raw(&self.path, index)
    }

    /// Removes what was made of the first `parts` parts, and not what was
    /// downloaded. Blocks.
    pub(crate) fn remove_made(&self, parts: usize) {
        for index in 0..parts {
            let _ = fs::remove_file(self.joined(index));
            let _ = fs::remove_file(self.raw(index));
        }
    }

    /// Removes everything but the claim on the folder. Blocks.
    pub(crate) fn clear(&self) -> Result<(), AssembleError> {
        self.clear_but(&[LOCK_FILE])
    }

    /// Removes everything but the claim and the note, which goes on telling
    /// that the result has its place. Blocks.
    pub(crate) fn clear_but_the_note(&self) -> Result<(), AssembleError> {
        self.clear_but(&[LOCK_FILE, NOTE_FILE])
    }

    /// Notes what the parts are that will land here. It is there from the
    /// start: a run that was cut off before anybody stored its record is
    /// carried on by it. Holds no link. Blocks.
    pub(crate) fn note_shapes(&self, shapes: &[String]) -> Result<(), AssembleError> {
        let path = self.path.join(PARTS_FILE);
        write_json(&path, &shapes).map_err(|error| AssembleError::io(&path, error))
    }

    /// Has the next start without a record begin anew. Blocks.
    pub(crate) fn forget_shapes(&self) {
        let _ = fs::remove_file(self.path.join(PARTS_FILE));
    }

    fn clear_but(&self, kept: &[&str]) -> Result<(), AssembleError> {
        for entry in entries(&self.path)? {
            let stays = |name: &std::ffi::OsStr| kept.iter().any(|kept| name == *kept);
            if entry.file_name().is_some_and(stays) {
                continue;
            }
            let removed = match fs::symlink_metadata(&entry) {
                Ok(what) if what.is_dir() => remove_dir(&entry),
                Ok(_) => fs::remove_file(&entry),
                Err(error) => Err(error),
            };
            gone(removed).map_err(|error| AssembleError::io(&entry, error))?;
        }
        Ok(())
    }

    /// Removes the folder if no part has been in it. Blocks.
    pub(crate) fn remove_if_empty(&self) -> Result<(), AssembleError> {
        // The mark is the one entry.
        if entries(&self.path)?.len() > 1 {
            return Ok(());
        }
        self.remove()
    }

    /// Removes the folder. The mark goes last: a removal that is interrupted
    /// leaves a folder that can still be told to be an assembly's. Blocks.
    ///
    /// A fetch that is stopped while it takes its folder may still create
    /// that folder a moment later, when the rest is gone already. Then it
    /// starts over, unless a new run has been in the folder since.
    pub(crate) fn remove(&self) -> Result<(), AssembleError> {
        let mark = self.path.join(LOCK_FILE);
        let at_mark = |error| AssembleError::io(&mark, error);
        let mut held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let give_up = Instant::now() + LONGEST_STRAGGLER;
        loop {
            self.clear()?;
            // The mark goes while it is locked: a run that waits for it finds
            // out that it is gone. Once it is unlocked, a mark that is there
            // can be another run's.
            let removed = gone(fs::remove_file(&mark));
            *held = None;
            if removed.is_err() {
                // A system that does not remove a file that is open.
                gone(fs::remove_file(&mark)).map_err(at_mark)?;
            }
            let left = match gone(fs::remove_dir(&self.path)) {
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => error,
                ended => return ended.map_err(|error| AssembleError::io(&self.path, error)),
            };
            std::thread::sleep(LOOK_AGAIN);
            // A mark that is there again was not left by a fetch. Neither the
            // folder nor what is in it is this run's any more.
            match lock(&mark, File::options().create_new(true)) {
                Ok(Some(again)) => *held = Some(again),
                Ok(None) => return Ok(()),
                Err(error) if is_removal(&error) => return Ok(()),
                Err(error) => return Err(at_mark(error)),
            }
            if Instant::now() >= give_up {
                return Err(AssembleError::io(&self.path, left));
            }
        }
    }
}

pub(crate) fn file(work: &Path, index: usize) -> PathBuf {
    work.join(format!("part-{index}.media"))
}

pub(crate) fn stream(work: &Path, index: usize) -> PathBuf {
    work.join(format!("part-{index}"))
}

/// What the parts in `work` are, if an earlier run noted it. Blocks.
pub(crate) fn shapes(work: &Path) -> Option<Vec<String>> {
    read_json(&work.join(PARTS_FILE))
}

pub(crate) fn joined(work: &Path, index: usize) -> PathBuf {
    work.join(format!("part-{index}.joined"))
}

pub(crate) fn raw(work: &Path, index: usize) -> PathBuf {
    work.join(format!("part-{index}.raw"))
}

/// Takes the folder, or returns `None` when somebody has it.
fn try_claim(path: &Path) -> Result<Option<WorkFolder>, AssembleError> {
    let failed = |error| AssembleError::io(path, error);
    fs::create_dir_all(path).map_err(failed)?;
    let mark = path.join(LOCK_FILE);
    if !mark.exists() && !entries(path)?.is_empty() && !mark.exists() {
        return Err(AssembleError::NotAWorkFolder {
            path: path.to_owned(),
        });
    }
    let lock = lock(&mark, File::options().create(true).truncate(false));
    let lock = lock.map_err(|error| AssembleError::io(&mark, error))?;
    Ok(lock.map(|lock| WorkFolder {
        path: path.to_owned(),
        lock: Mutex::new(Some(lock)),
    }))
}

/// Whether a claim can fail like this because another run is removing the
/// folder at this moment.
fn may_pass(error: &AssembleError) -> bool {
    match error {
        AssembleError::Io { source, .. } => is_removal(source),
        // The mark goes last, but a stopped fetch can bring its folder back.
        AssembleError::NotAWorkFolder { .. } => true,
        _ => false,
    }
}

/// Whether the error is what one gets in a folder that another run is
/// removing at this moment.
fn is_removal(error: &io::Error) -> bool {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists => true,
        // macOS, for a new file in a folder that goes in the same instant.
        io::ErrorKind::InvalidInput => true,
        // Windows, for a file that is removed but still open somewhere.
        io::ErrorKind::PermissionDenied => cfg!(windows),
        _ => false,
    }
}

/// Opens the mark as `how` says, and locks it. `None` when somebody else has
/// it, and when it was removed before it was locked.
fn lock(mark: &Path, how: &mut OpenOptions) -> io::Result<Option<File>> {
    let file = how.write(true).open(mark)?;
    // Any other error says that this file system cannot lock. A download is
    // worth more there than the protection.
    if let Err(TryLockError::WouldBlock) = file.try_lock() {
        return Ok(None);
    }
    Ok(is_at(&file, mark)?.then_some(file))
}

/// Whether the open file is the one that has this name now.
fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    let there = match fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        there => there?,
    };
    let ours = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((ours.dev(), ours.ino()) == (there.dev(), there.ino()))
    }
    // Nothing is ever written to a mark, so this is when it was created.
    #[cfg(not(unix))]
    {
        Ok(ours.modified()? == there.modified()?)
    }
}

fn entries(folder: &Path) -> Result<Vec<PathBuf>, AssembleError> {
    fs::read_dir(folder)
        .and_then(|all| all.map(|entry| Ok(entry?.path())).collect())
        .map_err(|error| AssembleError::io(folder, error))
}

/// Removes a stream's folder with all that is in it. Blocks.
///
/// A fetch that is stopped while it takes its folder may still create its
/// lock file a moment later, in the middle of the removal. That is over at
/// once, so the removal is tried again.
fn remove_dir(path: &Path) -> io::Result<()> {
    let give_up = Instant::now() + LONGEST_STRAGGLER;
    loop {
        match fs::remove_dir_all(path) {
            Err(error)
                if error.kind() == io::ErrorKind::DirectoryNotEmpty && Instant::now() < give_up =>
            {
                std::thread::sleep(LOOK_AGAIN);
            }
            other => return other,
        }
    }
}

/// What is gone already needs no removing.
fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Writes `value` to `path` in one step: the file is there whole or not at
/// all. Blocks.
pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec(value).map_err(io::Error::other)?;
    let mut new = path.as_os_str().to_owned();
    new.push(".new");
    let new = PathBuf::from(new);
    let mut file = File::create(&new)?;
    io::Write::write_all(&mut file, &text)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&new, path)
}

/// `None` when there is no such file, or it can't be read as this. Blocks.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// What the finish is writing beside the destination, noted in the work
/// folder before it starts. After a crash it tells what to clean up, and
/// whether the result had its name already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    /// The result's temporary name.
    temporary: PathBuf,
    /// Its final one.
    dest: PathBuf,
    /// The size of the result, once it is written.
    bytes: Option<u64>,
    /// What the parts are that it is made of. Holds no link.
    #[serde(default)]
    parts: Vec<String>,
    /// The final name that was asked for, if the result got another because
    /// its container is another.
    #[serde(default)]
    asked: Option<PathBuf>,
}

impl Note {
    /// The note for a finish of the assembly in `work`.
    ///
    /// The temporary name is made from the folder's path. So it is the same
    /// at the next start, no other assembly uses it, and it is short however
    /// long the destination's name is. Media backends add to it.
    pub(crate) fn new(work: &Path, dest: &Path, parts: Vec<String>) -> Self {
        let dest = absolute(dest);
        let name = format!(
            ".amd-{:016x}.part",
            fnv1a(absolute(work).as_os_str().as_encoded_bytes())
        );
        Self {
            temporary: dest.with_file_name(name),
            dest,
            bytes: None,
            parts,
            asked: None,
        }
    }

    /// Whether the finish was one of parts like these.
    pub(crate) fn is_of(&self, parts: &[String]) -> bool {
        self.parts == parts
    }

    pub(crate) fn temporary(&self) -> &Path {
        &self.temporary
    }

    /// Reads the note an earlier run left. Blocks.
    pub(crate) fn read(work: &Path) -> Option<Self> {
        read_json(&work.join(NOTE_FILE))
    }

    /// Leaves the note in the work folder. A path that can't be written as
    /// text (not Unicode) leaves none; then a crash leaves its remains.
    /// Blocks.
    pub(crate) fn write(&self, work: &Path) -> Result<(), AssembleError> {
        if self.temporary.to_str().is_none() {
            return Ok(());
        }
        let path = work.join(NOTE_FILE);
        write_json(&path, self).map_err(|error| AssembleError::io(&path, error))
    }

    /// Says how large the finished result is, and that `dest` is its final
    /// name. From now on, a result under that name counts as this assembly's.
    pub(crate) fn finished(&mut self, bytes: u64, dest: &Path) {
        self.bytes = Some(bytes);
        let dest = absolute(dest);
        if dest != self.dest {
            self.asked = Some(std::mem::replace(&mut self.dest, dest));
        }
    }

    /// The result's path and its size, if an earlier run gave it its final
    /// name and was cut off before it had removed the work folder. `dest` is
    /// the name the assembly was to give it, or the one it has. Blocks.
    pub(crate) fn placed(&self, dest: &Path) -> Option<(PathBuf, u64)> {
        let bytes = self.bytes?;
        let dest = absolute(dest);
        // The note is a file somebody can have changed. The other name differs
        // in its extension and in nothing else.
        let is_it = self.dest == dest
            || self.asked.as_ref() == Some(&dest)
                && self.dest.with_extension("") == dest.with_extension("");
        let there = is_it && !self.temporary.exists() && size_of(&self.dest) == Some(bytes);
        there.then(|| (self.dest.clone(), bytes))
    }

    /// The result did not get its final name. Takes back what
    /// [`finished`](Self::finished) said, then cleans up; in this order,
    /// because without the temporary file any file of that size at the
    /// destination would pass for the result. When it can't be taken back,
    /// the temporary file stays and says the same. Blocks.
    pub(crate) fn withdraw(&mut self, work: &Path) -> Result<(), AssembleError> {
        if self.bytes.take().is_some() && self.write(work).is_err() {
            // A full disk takes no new note, but lets the old one go.
            let path = work.join(NOTE_FILE);
            gone(fs::remove_file(&path)).map_err(|error| AssembleError::io(&path, error))?;
        }
        self.clean_up();
        Ok(())
    }

    /// Removes what was written beside the destination: the temporary file,
    /// and those of a media backend that was cut off, which carry its name
    /// in theirs. Blocks.
    pub(crate) fn clean_up(&self) {
        let (Some(folder), Some(name)) = (
            self.temporary.parent(),
            self.temporary.file_name().and_then(|name| name.to_str()),
        ) else {
            return;
        };
        // The note is a file somebody can have changed. Only a name this
        // crate makes is looked for.
        if !name.starts_with(".amd-") || !name.ends_with(".part") || name.len() != 26 {
            return;
        }
        for entry in entries(folder).unwrap_or_default() {
            let ours = entry
                .file_name()
                .is_some_and(|entry| entry.to_string_lossy().contains(name));
            if ours {
                let _ = fs::remove_file(entry);
            }
        }
    }
}

/// The FNV-1a hash: short, and the same in every version and on every
/// machine.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The size of the file at `path`, if there is a file. Blocks.
pub(crate) fn size_of(path: &Path) -> Option<u64> {
    let what = fs::metadata(path).ok()?;
    what.is_file().then_some(what.len())
}

/// Gives the finished file its final name. Without `overwrite`, a file that
/// has the name already stays, and this fails with
/// [`AssembleError::DestinationExists`]. Blocks.
pub(crate) fn place(from: &Path, dest: &Path, overwrite: bool) -> Result<(), AssembleError> {
    let failed = |error| AssembleError::io(dest, error);
    if overwrite {
        return fs::rename(from, dest).map_err(failed);
    }
    let taken = || AssembleError::DestinationExists {
        path: dest.to_owned(),
    };
    // A rename replaces what is there, and looking first leaves a moment in
    // between. A second name for the file is refused when it is taken.
    match fs::hard_link(from, dest) {
        Ok(()) => {
            let _ = fs::remove_file(from);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(taken()),
        // This file system has no second names (exFAT, some network drives).
        Err(_) if exists(dest) => Err(taken()),
        Err(_) => fs::rename(from, dest).map_err(failed),
    }
}

/// Whether anything has this name, a link that leads nowhere included.
/// Blocks.
pub(crate) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The finished file of an assembly that was cut off after its last step,
/// before anybody had stored that it is complete, and its size. `dest` is the
/// destination the assembly had. `None` when it did not get that far, or when
/// the file is not there any more.
///
/// Starting the assembly again ends with the same file. This tells without
/// one, when there is nothing to make it from any more.
pub async fn placed(work: &Path, dest: &Path) -> Option<(PathBuf, u64)> {
    let (work, dest) = (work.to_owned(), dest.to_owned());
    let found = blocking(move || Note::read(&work)?.placed(&dest));
    found.await.ok().flatten()
}

/// Removes the work folder of an assembly that is given up, with every part
/// in it and what an interrupted finish left beside the destination. The
/// finished file is not touched. A folder that is not there is fine.
///
/// # Errors
///
/// - [`AssembleError::Busy`] when the assembly still runs after a few
///   seconds. Pause it first.
/// - [`AssembleError::NotAWorkFolder`] when the folder holds files and no
///   assembly made it. Nothing is removed.
/// - [`AssembleError::Io`] when something can't be removed.
pub async fn discard(work: &Path) -> Result<(), AssembleError> {
    let there = {
        let work = work.to_owned();
        blocking(move || exists(&work)).await
    };
    if !there.map_err(|error| AssembleError::io(work, error))? {
        return Ok(());
    }
    let folder = WorkFolder::claim(work).await?;
    let removed = blocking(move || {
        if let Some(note) = Note::read(&folder.path) {
            note.clean_up();
        }
        folder.remove()
    });
    removed
        .await
        .map_err(|error| AssembleError::io(work, error))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder of the test's own under `target/`.
    fn folder(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-assemble-tests")
            .join(format!("unit-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("a folder");
        folder
    }

    #[test]
    fn a_folder_that_still_gets_a_file_is_removed_all_the_same() {
        let home = folder("straggler");
        let stream = home.join("part-0");
        fs::create_dir_all(&stream).expect("a folder");
        let writes = std::thread::spawn({
            let stream = stream.clone();
            move || {
                // Until the folder is gone, or for a tenth of a second.
                let end = Instant::now() + Duration::from_millis(100);
                let mut count = 0;
                while Instant::now() < end {
                    count += 1;
                    if fs::write(stream.join(format!("late-{count}")), "").is_err() {
                        break;
                    }
                }
            }
        });
        remove_dir(&stream).expect("removed");
        writes.join().expect("no panic");
        assert!(!stream.exists());
        fs::remove_dir_all(home).expect("removed");
    }

    #[tokio::test]
    async fn a_part_that_comes_back_during_the_removal_goes_too() {
        let home = folder("comes-back");
        let work = home.join("work");
        let claimed = WorkFolder::claim(&work).await.expect("claimed");
        let part = claimed.stream(0);
        fs::create_dir_all(&part).expect("a folder");
        let writes = std::thread::spawn(move || {
            // Every time it goes, for a tenth of a second.
            let end = Instant::now() + Duration::from_millis(100);
            while Instant::now() < end {
                // Without its parent: that is not brought back here.
                let _ = fs::create_dir(&part);
            }
        });
        claimed.remove().expect("removed");
        writes.join().expect("no panic");
        assert!(!work.exists());
        fs::remove_dir_all(home).expect("removed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_folder_that_is_being_removed_can_be_waited_for() {
        let home = folder("removals");
        let work = home.join("work");
        for round in 0..20 {
            let leaving = WorkFolder::claim(&work).await.expect("claimed");
            fs::write(leaving.file(0), "a part").expect("write");
            fs::create_dir_all(leaving.stream(1)).expect("a folder");
            // What a run that is dropped, a discard and new starts do.
            let removal = tokio::task::spawn_blocking(move || leaving.remove());
            let discards = [work.clone(), work.clone()]
                .map(|work| tokio::spawn(async move { discard(&work).await }));
            let starts = [work.clone(), work.clone()].map(|work| {
                tokio::spawn(async move {
                    let run = WorkFolder::claim(&work).await?;
                    // The folder is this one's alone, and stays.
                    let mine = run.file(7);
                    let mut file = File::options()
                        .write(true)
                        .create_new(true)
                        .open(&mine)
                        .map_err(|error| AssembleError::io(&mine, error))?;
                    io::Write::write_all(&mut file, b"mine")
                        .map_err(|error| AssembleError::io(&mine, error))?;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    fs::remove_file(&mine).map_err(|error| AssembleError::io(&mine, error))
                })
            });
            let ended = removal.await.expect("no panic");
            assert!(ended.is_ok(), "removal, round {round}: {ended:?}");
            for other in discards.into_iter().chain(starts) {
                let ended = other.await.expect("no panic");
                assert!(ended.is_ok(), "round {round}: {ended:?}");
            }
            discard(&work).await.expect("removed");
            assert!(!work.exists());
        }
        fs::remove_dir_all(home).expect("removed");
    }

    #[test]
    fn a_name_that_is_taken_is_left_alone() {
        let home = folder("place");
        let (new, dest) = (home.join("new"), home.join("clip.mp4"));
        fs::write(&new, "new").expect("write");
        fs::write(&dest, "old").expect("write");
        assert!(matches!(
            place(&new, &dest, false),
            Err(AssembleError::DestinationExists { .. })
        ));
        assert_eq!(fs::read(&dest).expect("read"), b"old");
        assert!(new.exists());

        place(&new, &dest, true).expect("replaced");
        assert_eq!(fs::read(&dest).expect("read"), b"new");
        assert!(!new.exists());

        fs::rename(&dest, &new).expect("rename");
        place(&new, &dest, false).expect("placed");
        assert!(dest.exists() && !new.exists());
        fs::remove_dir_all(home).expect("clean up");
    }

    #[tokio::test]
    async fn a_folder_of_somebody_elses_is_not_touched() {
        let home = folder("foreign");
        fs::write(home.join("holiday.jpg"), "a picture").expect("write");
        let claimed = WorkFolder::claim(&home).await;
        assert!(matches!(claimed, Err(AssembleError::NotAWorkFolder { .. })));
        assert!(matches!(
            discard(&home).await,
            Err(AssembleError::NotAWorkFolder { .. })
        ));
        assert_eq!(entries(&home).expect("entries").len(), 1);
        fs::remove_dir_all(home).expect("clean up");
    }

    #[tokio::test]
    async fn one_run_at_a_time_has_the_folder() {
        let home = folder("claim").join("work");
        let first = WorkFolder::claim(&home).await.expect("claimed");
        assert!(try_claim(&home).expect("no error").is_none());
        // One that leaves after a moment is waited for.
        let leaving = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(first);
        });
        let second = WorkFolder::claim(&home).await.expect("claimed");
        leaving.await.expect("no panic");
        fs::write(second.file(0), "a part").expect("write");
        drop(second);

        discard(&home).await.expect("removed");
        assert!(!home.exists());
        discard(&home).await.expect("nothing to remove");
        fs::remove_dir_all(home.parent().expect("a parent")).expect("clean up");
    }

    #[test]
    fn the_note_tells_a_placed_result_from_remains() {
        let home = folder("note");
        let (work, dest) = (home.join("work"), home.join("clip.mp4"));
        fs::create_dir_all(&work).expect("a folder");
        let mut note = Note::new(&work, &dest, Vec::new());
        note.write(&work).expect("written");
        assert_eq!(Note::read(&work), Some(note.clone()));
        assert_eq!(note.temporary().parent(), absolute(&dest).parent());

        // A result of the right size counts only once it was finished, and
        // not while the temporary file is still there.
        fs::write(&dest, "12345").expect("write");
        assert_eq!(note.placed(&dest), None);
        note.finished(5, &dest);
        assert_eq!(note.placed(&dest), Some((absolute(&dest), 5)));
        assert_eq!(note.placed(&home.join("other.mp4")), None);
        assert_eq!(note.placed(&home.join("clip.mkv")), None);
        fs::write(note.temporary(), "12").expect("write");
        assert_eq!(note.placed(&dest), None);

        // A backend's own temporary file goes too, and nothing else.
        let name = note.temporary().file_name().and_then(|name| name.to_str());
        let backends = home.join(format!(".{}.77-1.part", name.expect("a name")));
        fs::write(&backends, "1").expect("write");
        note.clean_up();
        assert!(!note.temporary().exists() && !backends.exists());
        assert!(dest.exists() && work.exists());
        fs::remove_dir_all(home).expect("clean up");
    }

    #[test]
    fn a_result_that_was_not_placed_leaves_no_claim_on_the_name() {
        let home = folder("withdrawn");
        let (work, dest) = (home.join("work"), home.join("clip.mp4"));
        fs::create_dir_all(&work).expect("a folder");
        let mut note = Note::new(&work, &dest, Vec::new());
        note.finished(5, &dest);
        note.write(&work).expect("written");
        fs::write(note.temporary(), "12345").expect("write");
        // Somebody else's, of the same size.
        fs::write(&dest, "abcde").expect("write");

        let mut read = Note::read(&work).expect("a note");
        read.withdraw(&work).expect("withdrawn");
        assert!(!note.temporary().exists() && dest.exists());
        // The note still says what to clean up, and claims nothing.
        let left = Note::read(&work).expect("a note");
        assert_eq!(left.temporary(), note.temporary());
        assert_eq!(left.placed(&dest), None);

        // A note that can't be written anew is removed.
        note.write(&work).expect("written");
        fs::create_dir_all(work.join("output.json.new")).expect("a folder in the way");
        note.withdraw(&work).expect("withdrawn");
        assert_eq!(Note::read(&work), None);
        fs::remove_dir_all(home).expect("clean up");
    }

    #[tokio::test]
    async fn a_result_with_another_extension_is_found_by_either_name() {
        let home = folder("renamed");
        let (asked, dest) = (home.join("clip.m4a"), home.join("clip.mp3"));
        fs::write(&dest, "sound").expect("write");
        let mut note = Note::new(&home, &asked, Vec::new());
        note.finished(5, &dest);
        note.write(&home).expect("written");
        let found = Some((absolute(&dest), 5));
        assert_eq!(placed(&home, &asked).await, found);
        assert_eq!(placed(&home, &dest).await, found);
        assert_eq!(placed(&home, &home.join("clip.mkv")).await, None);

        // Somebody has written another file into the note.
        let other = home.join("other.mp3");
        fs::write(&other, "music").expect("write");
        note.finished(5, &other);
        note.asked = Some(absolute(&asked));
        note.write(&home).expect("written");
        assert_eq!(placed(&home, &asked).await, None);
        assert_eq!(placed(&home.join("none"), &asked).await, None);
        fs::remove_dir_all(home).expect("clean up");
    }

    #[test]
    fn a_note_that_was_tampered_with_removes_nothing() {
        let home = folder("tampered");
        let file = home.join("holiday.jpg");
        fs::write(&file, "a picture").expect("write");
        for name in ["holiday.jpg", "", ".amd-.part"] {
            Note {
                temporary: home.join(name),
                dest: home.join("clip.mp4"),
                bytes: None,
                parts: Vec::new(),
                asked: None,
            }
            .clean_up();
        }
        assert!(file.exists());
        fs::remove_dir_all(home).expect("clean up");
    }
}
