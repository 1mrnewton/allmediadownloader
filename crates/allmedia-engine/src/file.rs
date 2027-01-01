//! The partial file every connection writes into, at explicit offsets, and
//! how it becomes the finished file.
//!
//! ## One writer
//!
//! A download holds a lock on its partial file for as long as it writes to
//! it. Whoever finds the file locked leaves it alone
//! ([`EngineError::PartialInUse`]): two that write to one file make a file
//! that nobody has sent, or cut off what the other has written. So nothing is
//! read from the file for a resume, and nothing in it is changed, before it is
//! locked. The system lets go of the lock when the process ends, however it
//! does, and a file system without locks doesn't stop a download.
//!
//! Not on Windows. A lock is binding there: nobody can read the file through
//! another handle, not even the process that has locked it. What the user
//! has open on a half-finished film would fail, and so would a virus scanner.
//! There [`reserve`] alone keeps downloads apart. Linux makes the lock
//! binding for a file on an SMB share, too. There it stays, because without it
//! two computers could write to one file, and nothing here reads a partial
//! file while it is written, but for [`PartFile::finish`], which knows.

use std::{
    fs::{File, Metadata, OpenOptions, TryLockError},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use tracing::debug;

use crate::{
    EngineError, FileCheck, MAX_FILENAME_BYTES,
    error::{PartFileGone, ReserveError},
    probe::split_extension,
};

/// How often a partial file is opened when each time another one has its name
/// by the time it is locked.
const TRIES: u32 = 8;

/// How long a disk has to let go of a lock until nobody waits for it any more.
const LET_GO: Duration = Duration::from_secs(1);

/// A file opened once and shared by all connections. Writes go to explicit
/// offsets (`pwrite` on Unix, `seek_write` on Windows), so connections never
/// race on a shared cursor.
#[derive(Debug, Clone)]
pub(crate) struct PartFile {
    file: Arc<File>,
    path: PathBuf,
}

/// A partial file that is not kept open by this alone. For work that waits for
/// a disk: if the download has let go of the file by the time the work
/// begins, there is nothing left to do.
#[derive(Debug, Clone)]
pub(crate) struct WeakPartFile {
    file: Weak<File>,
    path: PathBuf,
}

impl WeakPartFile {
    pub(crate) fn upgrade(&self) -> Option<PartFile> {
        Some(PartFile {
            file: self.file.upgrade()?,
            path: self.path.clone(),
        })
    }
}

impl PartFile {
    pub(crate) fn downgrade(&self) -> WeakPartFile {
        WeakPartFile {
            file: Arc::downgrade(&self.file),
            path: self.path.clone(),
        }
    }

    /// Opens the partial file, or creates it, and locks it. What is in it
    /// stays. Blocks.
    pub(crate) fn open(path: &Path) -> Result<Self, EngineError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let mut tries = 0;
        loop {
            let file = Self::locked(options.open(path)?, path)?;
            tries += 1;
            // Whoever had the lock until now may have given the file its
            // name, or deleted it, since it was opened here.
            if tries == TRIES || !matches!(file.is_in_place(true), Ok(false)) {
                return Ok(file);
            }
        }
    }

    /// Opens and locks the partial file if it is there. `None` also if it
    /// can't be written to. Blocks.
    pub(crate) fn open_existing(path: &Path) -> Result<Option<Self>, EngineError> {
        // Opening something else than a file can do anything.
        if !std::fs::metadata(path).is_ok_and(|there| there.is_file()) {
            return Ok(None);
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
            return Ok(None);
        };
        let file = Self::locked(file, path)?;
        // As above.
        Ok(match file.is_in_place(true) {
            Ok(false) => None,
            _ => Some(file),
        })
    }

    fn locked(file: File, path: &Path) -> Result<Self, EngineError> {
        match try_lock(&file, path) {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(EngineError::PartialInUse(path.to_owned()));
            }
            Err(TryLockError::Error(e)) => {
                debug!(path = %path.display(), error = %e, "can't lock the partial file");
            }
        }
        Ok(Self {
            file: Arc::new(file),
            path: path.to_owned(),
        })
    }

    /// Lets others write to the file. For when this download doesn't any
    /// more, but may have the file open a little longer: a sync that a slow
    /// disk is busy with would hold the lock too.
    pub(crate) async fn unlock(&self) {
        // On a network this is a question to the server.
        let unlock = self.blocking(|file| file.file.unlock());
        let _ = tokio::time::timeout(LET_GO, unlock).await;
    }

    /// Drops what is in the file. Blocks.
    pub(crate) fn clear(&self) -> io::Result<()> {
        self.file.set_len(0)
    }

    pub(crate) fn contents(&self) -> &File {
        &self.file
    }

    /// Gives the file its full size up front, so every connection can write
    /// at its own offset. On most filesystems this makes a sparse file: it
    /// reserves no space, so a disk that fills up meanwhile shows later, as a
    /// write error.
    pub(crate) fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) async fn write_at(&self, offset: u64, buf: Vec<u8>) -> io::Result<()> {
        self.blocking(move |file| {
            write_all_at(&file.file, &buf, offset).map_err(|e| gone_or(e, &file.path))
        })
        .await
    }

    /// Has the system bring what was written to the disk. Blocks.
    pub(crate) fn sync(&self) -> io::Result<()> {
        #[cfg(feature = "slow-disk")]
        crate::slow_disk::wait(crate::slow_disk::Slow::Sync, &self.path);
        self.file.sync_all().map_err(|e| gone_or(e, &self.path))
    }

    /// Does `work` where it may block. If nobody waits for it any more and
    /// the file is closed by the time its turn comes, it isn't done.
    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let file = self.downgrade();
        let work = move || match file.upgrade() {
            Some(file) => work(&file),
            None => Err(io::ErrorKind::Interrupted.into()),
        };
        tokio::task::spawn_blocking(work)
            .await
            .map_err(io::Error::other)?
    }

    /// Deletes the file. If it was deleted already and another one has the
    /// path by now, that one is left alone. Blocks.
    pub(crate) fn delete(self) {
        if !matches!(self.is_in_place(false), Ok(false)) {
            // While it is locked, so that nobody has begun to write to it.
            let path = self.path;
            if std::fs::remove_file(&path).is_err_and(|e| !is_missing(&e)) {
                // Not every system deletes an open file.
                drop(self.file);
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Deletes the file if nothing is in it. Another one that has the path by
    /// now is left alone, empty or not: it may be a reservation. Blocks.
    pub(crate) fn delete_if_empty(&self) -> io::Result<()> {
        if self.file.metadata()?.len() == 0 && self.is_in_place(false)? {
            std::fs::remove_file(&self.path)?;
        }
        Ok(())
    }

    /// Whether the file is still where it was opened: it was not deleted, and
    /// no other one has its name. An error says nothing about that, only that
    /// the disk doesn't tell. Blocks: a disk on the network that has gone may
    /// never say so.
    ///
    /// `grows`: somebody writes to the end of it meanwhile.
    pub(crate) fn is_in_place(&self, grows: bool) -> io::Result<bool> {
        match std::fs::metadata(&self.path) {
            Ok(there) => is_same(&self.file, &there, grows),
            Err(e) if is_missing(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Fails with [`EngineError::Rejected`] if `check` has something against
    /// the complete file, and with [`PartFileGone`] if that is no longer where
    /// it was opened.
    pub(crate) async fn check(&self, check: FileCheck) -> Result<(), EngineError> {
        let checked = self.blocking(move |file| {
            if matches!(file.is_in_place(false), Ok(false)) {
                return Err(PartFileGone::error(&file.path));
            }
            if !can_be_read(&file.path) {
                // By others, while it is locked.
                let _ = file.file.unlock();
            }
            Ok(check.look(&file.path))
        });
        checked.await?.map_err(EngineError::Rejected)
    }

    /// Moves the file to its final name, which it returns: `dest`, or with
    /// `replace` off and something there already, the next free name after it
    /// ([`numbered`]). [`sync`](Self::sync) comes first: this does not do it.
    ///
    /// Fails with [`PartFileGone`] if the file is no longer where it was
    /// opened. When it can't be given a name, one with data in it stays where
    /// it is, and so does an empty one, unless it `is_beside` the path that the
    /// download was given: nobody else knows of that one.
    pub(crate) async fn finish(
        self,
        dest: PathBuf,
        replace: bool,
        is_beside: bool,
    ) -> Result<PathBuf, EngineError> {
        tokio::task::spawn_blocking(move || {
            if matches!(self.is_in_place(false), Ok(false)) {
                return Err(PartFileGone::error(&self.path).into());
            }
            let Self { file, path } = self;
            let ours = file.metadata();
            // Locked until it has its name, or another download could take
            // the complete file for its own to begin in.
            let placed = place(&path, dest.clone(), replace);
            let _ = file.unlock();
            drop(file);
            let placed = match placed {
                // Not every system moves an open file.
                Err(e) if !is_missing(&e) => place(&path, dest, replace),
                placed => placed,
            };
            let placed = placed.map_err(|e| gone_or(e, &path));
            if let (Err(_), true, Ok(ours)) = (&placed, is_beside, ours) {
                delete_again_if_empty(&path, &ours);
            }
            Ok(placed?)
        })
        .await
        .map_err(io::Error::other)?
    }
}

/// Deletes the partial file at `path`, which was closed a moment ago, if
/// nothing is in it. `ours` is what the system said of it while it was open.
/// If anything speaks for another file, it stays: one that somebody has
/// locked, has written to or has made since. Blocks.
fn delete_again_if_empty(path: &Path, ours: &Metadata) {
    // Locked from here on, so that nobody begins to write to it.
    let Ok(Some(file)) = PartFile::open_existing(path) else {
        return;
    };
    let is_ours = || {
        // Its number alone can be that of a file that was deleted.
        let there = file.file.metadata()?;
        let is_as_old =
            there.modified()? == ours.modified()? && there.created().ok() == ours.created().ok();
        Ok::<_, io::Error>(is_as_old && is_same(&file.file, ours, false)?)
    };
    if matches!(is_ours(), Ok(true)) {
        let _ = file.delete_if_empty();
    }
}

/// Locks the file for as long as it is open, unless somebody else has. See the
/// module's documentation.
#[cfg(not(windows))]
fn try_lock(file: &File, _path: &Path) -> Result<(), TryLockError> {
    // Stands in for a file system that has no locks.
    #[cfg(test)]
    if _path.to_string_lossy().contains("without-locks") {
        return Err(TryLockError::Error(io::ErrorKind::Unsupported.into()));
    }
    file.try_lock()
}

#[cfg(windows)]
fn try_lock(_file: &File, _path: &Path) -> Result<(), TryLockError> {
    Ok(())
}

/// Whether one who opens the file at `path` anew can read it.
fn can_be_read(path: &Path) -> bool {
    File::open(path)
        .and_then(|mut file| file.read(&mut [0]))
        .is_ok()
}

/// `e`, or the reason behind it: the partial file is not at `path` any more.
fn gone_or(e: io::Error, path: &Path) -> io::Error {
    match std::fs::metadata(path) {
        Err(m) if is_missing(&m) => PartFileGone::error(path),
        _ => e,
    }
}

/// Whether a look at a path failed because nothing is there.
fn is_missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Whether the open file is the one that was looked at.
#[cfg(unix)]
fn is_same(open: &File, there: &Metadata, _grows: bool) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let ours = open.metadata()?;
    Ok((ours.dev(), ours.ino()) == (there.dev(), there.ino()))
}

/// The standard library can't tell two files apart here yet. The length can,
/// most of the time, unless it changes between the two looks.
#[cfg(not(unix))]
fn is_same(open: &File, there: &Metadata, grows: bool) -> io::Result<bool> {
    Ok(grows || open.metadata()?.len() == there.len())
}

/// Claims the path of a partial file before a download starts, by creating
/// the file, empty. Exactly one caller gets a path, however many ask for it
/// at once, in this process or in others; the rest get
/// [`ReserveError::Taken`]. The folder is created if it isn't there.
///
/// A download opens whatever is at its partial path, because it may be its
/// own from an earlier run. So two that chose the same name would write
/// into one file. Reserving the path while choosing the name prevents that:
///
/// ```
/// use std::path::PathBuf;
/// use allmedia_engine::{ReserveError, reserve};
///
/// # fn choose(folder: PathBuf) -> std::io::Result<()> {
/// let mut n = 0;
/// let part = loop {
///     let part = folder.join(format!("video-{n}.mp4.part"));
///     match reserve(&part) {
///         Ok(reservation) => break reservation,
///         Err(ReserveError::Taken) => n += 1,
///         Err(e) => return Err(e.into()),
///     }
/// };
/// // Write down that this download owns the path, then keep the file and
/// // start the download with it as `DownloadOptions::part_path`.
/// let part_path = part.keep();
/// # std::fs::remove_file(part_path)
/// # }
/// # choose(std::env::temp_dir().join(format!("amd-reserve-{}", std::process::id()))).unwrap();
/// # std::fs::remove_dir(std::env::temp_dir().join(format!("amd-reserve-{}", std::process::id()))).unwrap();
/// ```
///
/// The file is the reservation. It holds from here until the download is
/// complete, also while it is paused, after it failed and when the process
/// restarts: starting the download again with the same path needs no new
/// one, with a resume state or without. If the download is given up, delete
/// the file to free the path.
pub fn reserve(part_path: impl Into<PathBuf>) -> Result<Reservation, ReserveError> {
    let path = part_path.into();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    match create_new(&path) {
        Ok(_) => Ok(Reservation { path, kept: false }),
        Err(e) if is_taken(&e, &path) => Err(ReserveError::Taken),
        Err(e) => Err(e.into()),
    }
}

/// Makes and locks a file with the first free numbered name after `path`,
/// where another file is that is to stay as it is. Blocks.
///
/// It is open from the start, so that it can always be told from one that
/// has its name later.
pub(crate) fn create_beside(path: &Path) -> Result<PartFile, EngineError> {
    // The new name is kept as text, so what isn't text in it is given up.
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut n = 1;
    loop {
        let beside = path.with_file_name(numbered(&name, n));
        match create_new(&beside) {
            Ok(file) => match PartFile::locked(file, &beside) {
                // Somebody found it in the instant before it was locked, and
                // writes to it.
                Err(EngineError::PartialInUse(_)) => {}
                locked => return locked,
            },
            Err(e) if is_taken(&e, &beside) => {}
            Err(e) => return Err(e.into()),
        }
        n += 1;
    }
}

/// The path of a partial file, claimed with [`reserve`]. Dropping it frees
/// the path again, by deleting the empty file; [`Reservation::keep`] leaves
/// the file for the download.
#[derive(Debug)]
#[must_use = "dropping a reservation frees the path"]
pub struct Reservation {
    path: PathBuf,
    kept: bool,
}

impl Reservation {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Hands the file over to the download, and returns its path. Call this
    /// before the download starts: until something is written, dropping the
    /// reservation would delete the file under it.
    pub fn keep(mut self) -> PathBuf {
        self.kept = true;
        std::mem::take(&mut self.path)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.kept {
            remove_if_empty(&self.path);
        }
    }
}

/// Moves the complete partial file to its final name and returns that name.
///
/// A plain rename replaces whatever has the name, and looking first leaves
/// a gap in which something can appear. So the name is taken first, with an
/// empty file that the system creates only where nothing is, and the rename
/// then replaces that file of ours. What this can't prevent is a program
/// that itself replaces files without looking, or writes into ones it finds,
/// and does so to our empty file in the instant before the rename.
///
/// If the process dies between the two steps, the empty file stays, next to
/// the complete partial file. No data is lost: the download, resumed, finds
/// nothing missing and is saved under the next free name. The empty file is
/// not cleaned up then, because nothing tells it from one the user made.
fn place(part: &Path, dest: PathBuf, replace: bool) -> io::Result<PathBuf> {
    if replace {
        std::fs::rename(part, &dest)?;
        return Ok(dest);
    }
    let name = take_name(&dest)?;
    #[cfg(test)]
    meanwhile::happen(part, &name);
    if let Err(e) = std::fs::rename(part, &name) {
        remove_if_empty(&name);
        return Err(e);
    }
    Ok(name)
}

/// Creates an empty file at `dest`, or at the first numbered name after it
/// where nothing is, and returns its path.
fn take_name(dest: &Path) -> io::Result<PathBuf> {
    let mut path = dest.to_owned();
    let mut n = 0u32;
    loop {
        match create_new(&path) {
            Ok(_) => return Ok(path),
            Err(e) if is_taken(&e, &path) => {
                let Some(name) = dest.file_name() else {
                    return Err(e); // a root folder, or a path ending in `..`
                };
                n += 1;
                path = dest.with_file_name(numbered(&name.to_string_lossy(), n));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Creates a file where nothing is, also no folder and no broken link. The
/// system does the check and the creation as one step, so of any number of
/// callers, in this process or others, exactly one succeeds.
fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Whether [`create_new`] failed because something is at `path`.
fn is_taken(e: &io::Error, path: &Path) -> bool {
    match e.kind() {
        io::ErrorKind::AlreadyExists => true,
        // Windows can also refuse access to a name in use, for example
        // while the file that had it is being deleted.
        io::ErrorKind::PermissionDenied => std::fs::symlink_metadata(path).is_ok(),
        _ => false,
    }
}

/// Takes back a file made with [`create_new`]. One that has content by now
/// is somebody's data, however it got there, and stays.
fn remove_if_empty(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0) {
        let _ = std::fs::remove_file(path);
    }
}

/// `name` with a counter before its extension: `stem (n).ext`, at most
/// [`MAX_FILENAME_BYTES`] long. Where that takes shortening, the stem loses
/// its end; the counter and the extension stay.
///
/// An archive that was packed twice keeps both of its endings together:
/// `name (1).tar.gz`.
///
/// ```
/// use allmedia_engine::{numbered, without_number};
///
/// assert_eq!(numbered("a.b.zip", 1), "a.b (1).zip");
/// assert_eq!(numbered("backup.tar.gz", 2), "backup (2).tar.gz");
/// assert_eq!(without_number("backup (2).tar.gz").as_deref(), Some("backup.tar.gz"));
/// ```
pub fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = split_extension(name);
    let tail = format!(" ({n}){ext}");
    let mut end = MAX_FILENAME_BYTES
        .saturating_sub(tail.len())
        .min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{tail}", stem[..end].trim_end())
}

/// The name that [`numbered`] made `name` of, as far as it was not shortened
/// for it. `None` for a name without a number. Whether the number was given
/// or is part of the name, as in `Part (3).zip`, the name doesn't tell.
pub fn without_number(name: &str) -> Option<String> {
    let (stem, ext) = split_extension(name);
    let (stem, number) = stem.strip_suffix(')')?.rsplit_once(" (")?;
    let is_number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    (is_number && !stem.is_empty()).then(|| format!("{stem}{ext}"))
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(unix)]
pub(crate) fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
pub(crate) fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// What a test has happen in the instant between the two steps of [`place`].
#[cfg(test)]
pub(crate) mod meanwhile {
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, Mutex, PoisonError},
    };

    type Happens = Arc<dyn Fn(&Path) + Send + Sync>;

    /// By the partial file. Each test has a folder of its own.
    static ALL: Mutex<Vec<(PathBuf, Happens)>> = Mutex::new(Vec::new());

    /// Each time the file at `part` is about to get its name, `happens` is
    /// done first. It is given the name, which is taken by then.
    pub(crate) fn to(part: PathBuf, happens: impl Fn(&Path) + Send + Sync + 'static) {
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        all.push((part, Arc::new(happens)));
    }

    pub(super) fn happen(part: &Path, name: &Path) {
        let happens = {
            let all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
            let of_part = all.iter().find(|(path, _)| path == part);
            of_part.map(|(_, happens)| happens.clone())
        };
        if let Some(happens) = happens {
            happens(name);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn a_partial_file_has_one_writer_and_keeps_its_bytes_from_the_others() {
        let name = format!("allmedia-engine-lock-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let path = dir.join("a.part");
        let is_in_use = |opened: Result<(), EngineError>| match opened {
            Ok(()) => false,
            Err(EngineError::PartialInUse(there)) => there == path,
            Err(e) => panic!("{e}"),
        };
        let open = || is_in_use(PartFile::open(&path).map(drop));
        let open_existing = || is_in_use(PartFile::open_existing(&path).map(drop));

        assert!(PartFile::open_existing(&path).unwrap().is_none());
        let first = PartFile::open(&path).unwrap();
        write_all_at(&first.file, b"data", 0).unwrap();
        assert!(open() && open_existing());
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        // A clone has the same lock.
        drop(first.clone());
        assert!(open());

        // Given back though something still has the file open.
        first.file.unlock().unwrap();
        assert!(!open() && !open_existing());
        // Deleted, it says nothing about the next one.
        let first = PartFile::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!open());
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_move_gives_the_name_back() {
        let dir =
            std::env::temp_dir().join(format!("allmedia-engine-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (part, dest) = (dir.join("a.part"), dir.join("a.bin"));
        let result = place(&part, dest.clone(), false);
        let left = std::fs::symlink_metadata(&dest).is_ok();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!left, "the empty file is gone again");
    }

    #[tokio::test]
    async fn without_a_name_only_an_empty_file_that_nobody_else_knows_of_goes() {
        let name = format!("allmedia-engine-nameless-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let part = dir.join("a.part");
        for (data, is_beside, stays) in [
            ("", true, false),
            ("", false, true),
            ("data", true, true),
            ("data", false, true),
        ] {
            let file = PartFile::open(&part).unwrap();
            write_all_at(&file.file, data.as_bytes(), 0).unwrap();
            let nowhere = dir.join("missing").join("a.bin");
            let named = file.finish(nowhere, false, is_beside).await;
            let error = named.unwrap_err();
            assert!(matches!(error, EngineError::Io(_)), "{error:?}");
            assert!(!error.is_partial_file_gone(), "{error:?}");
            let left = std::fs::read_to_string(&part).ok();
            assert_eq!(left.as_deref(), stays.then_some(data), "{is_beside}");
            let _ = std::fs::remove_file(&part);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_counter_goes_before_the_extension() {
        assert_eq!(numbered("a.zip", 1), "a (1).zip");
        assert_eq!(numbered("a.zip", 12), "a (12).zip");
        assert_eq!(numbered("a.b.zip", 1), "a.b (1).zip");
        for ext in ["gz", "bz2", "xz", "zst", "lz", "br", "GZ"] {
            let name = format!("a.b.tar.{ext}");
            assert_eq!(numbered(&name, 2), format!("a.b (2).tar.{ext}"));
            assert_eq!(
                numbered(&name.to_uppercase(), 2),
                format!("A.B (2).TAR.{}", ext.to_uppercase())
            );
        }
        // No packed archive.
        assert_eq!(numbered("a.tar.zip", 2), "a.tar (2).zip");
        assert_eq!(numbered("tar.gz", 2), "tar (2).gz");
        assert_eq!(numbered("README", 1), "README (1)");
        assert_eq!(numbered(".profile", 1), ".profile (1)");
        assert_eq!(
            numbered("Mr. Smith goes to town", 1),
            "Mr. Smith goes to town (1)"
        );
        // Not taken for a counter to go on from: it may be part of the name.
        assert_eq!(numbered("Film (1999).mp4", 1), "Film (1999) (1).mp4");
    }

    #[test]
    fn a_number_is_taken_off_where_it_was_put() {
        for name in [
            "a.zip", "a.b.zip", "a.tar.gz", "A.TAR.BR", "README", "a (x).lz",
        ] {
            let with = numbered(name, 12);
            assert_eq!(without_number(&with).as_deref(), Some(name), "{with}");
        }
        for name in [
            "a.zip",
            "a (x).zip",
            "a(1).zip",
            " (1).zip",
            "a ().zip",
            "a (1)b.zip",
        ] {
            assert_eq!(without_number(name), None, "{name}");
        }
    }

    #[test]
    fn a_numbered_archive_of_the_greatest_length_keeps_its_ending() {
        let name = format!("{}.tar.gz", "a".repeat(MAX_FILENAME_BYTES - 7));
        assert_eq!(name.len(), MAX_FILENAME_BYTES);
        let second = numbered(&name, 1);
        assert_eq!(
            second,
            format!("{} (1).tar.gz", "a".repeat(MAX_FILENAME_BYTES - 11))
        );
        assert_eq!(second.len(), MAX_FILENAME_BYTES);
        // One that is there already is followed by another name all the same.
        assert_eq!(numbered(&second, 2), second.replace("(1)", "(2)"));
    }

    #[test]
    fn a_numbered_name_stays_within_the_limit() {
        for stem in ["a", "ü", "€", "🎬"] {
            for n in [1, 99, 12345] {
                let long = format!("{}.mp4", stem.repeat(300));
                let name = numbered(&long, n);
                assert!(name.len() <= MAX_FILENAME_BYTES, "{} bytes", name.len());
                assert!(name.len() > MAX_FILENAME_BYTES - 4, "cut more than needed");
                assert!(name.ends_with(&format!("{stem} ({n}).mp4")), "{name}");
            }
        }
    }
}
