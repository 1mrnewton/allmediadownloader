//! Where the files of a torrent go, and their removal. All of this waits for
//! the disk: call it on a thread made for that.

use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use allmedia_torrent::{
    Info, InfoHash,
    peer::{Bitfield, Block},
    storage::{DiskStorage, Error, Layout, Owner, Owners, Selection, Storage},
};
use tracing::warn;

use super::{
    failures,
    record::{Marks, OnDisk, Origin, Origins},
};
use crate::Failure;

/// Where the files of a torrent go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    /// The folder in which the torrent has its file, or its folder.
    pub(crate) root: PathBuf,
    /// That file or folder.
    pub(crate) dest: PathBuf,
    /// All wanted files are there already, and they are right.
    pub(crate) is_adopted: bool,
    /// `root` is a folder for this torrent alone.
    pub(crate) is_apart: bool,
    /// What is known about the files, if they were checked.
    pub(crate) resume: Vec<u8>,
}

impl Place {
    /// Nothing is there, or all that is wanted.
    pub(crate) fn origins(&self, marks: &Marks) -> Origins {
        let found = marks.wanted().filter(|_| self.is_adopted);
        found.map(|file| (file, Origin::Found)).collect()
    }
}

/// The name the torrent has in its folder: that of its file, or of the folder
/// with its files.
pub(crate) fn name_on_disk(info: &Info) -> Option<PathBuf> {
    let path = (0..info.files().len()).find_map(|file| info.safe_path(file))?;
    path.components().next().map(|name| Path::new(&name).into())
}

/// Finds a place in `folder`, in which nothing is made yet.
///
/// Something that has the name already is left alone, unless it is just what
/// is to be downloaded: then the torrent has its files, and is there to be
/// sent. If not, the torrent gets a folder of its own, for its files must keep
/// their names. `others` are the places of the other jobs.
pub(crate) fn find(
    folder: &Path,
    info: &Info,
    marks: &Marks,
    others: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<Place, Failure> {
    let nameless = || failures::of_storage(&Error::NotAFile(folder.to_owned()));
    let name = name_on_disk(info).ok_or_else(nameless)?;
    let place = |root: &Path, is_adopted, resume| Place {
        root: root.to_owned(),
        dest: root.join(&name),
        is_adopted,
        is_apart: root != folder,
        resume,
    };
    let dest = folder.join(&name);
    let is_others = others.iter().any(|other| is_same(other, &dest));
    if !is_others && !exists(&dest) {
        return Ok(place(folder, false, Vec::new()));
    }
    if !is_others && let Some(state) = complete(folder, info, marks, cancel)? {
        return Ok(place(folder, true, state));
    }
    let stem = match info.is_single_file() {
        true => name.file_stem(),
        false => name.file_name(),
    };
    let stem = stem.unwrap_or_default().to_string_lossy();
    let apart = (1_u32..).map(|n| folder.join(format!("{stem} ({n})")));
    let mut free = apart.filter(|root| {
        let is_in = |other: &PathBuf| other.ancestors().any(|other| is_same(other, root));
        !exists(root) && !others.iter().any(is_in)
    });
    let root = free.next().ok_or_else(nameless)?;
    Ok(place(&root, false, Vec::new()))
}

/// Also where only upper and lower case differ: that is one name for most
/// disks.
fn is_same(one: &Path, other: &Path) -> bool {
    one == other || one.to_string_lossy().to_lowercase() == other.to_string_lossy().to_lowercase()
}

/// Whether anything has this name.
fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// If all wanted files are in `root` and right: what is known about them.
/// Nothing is written.
fn complete(
    root: &Path,
    info: &Info,
    marks: &Marks,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, Failure> {
    let has_length = |file: usize| {
        let length = info.files().get(file).map(|file| file.length());
        let found = info.safe_path(file).and_then(|path| {
            let found = fs::symlink_metadata(root.join(path)).ok()?;
            found.is_file().then_some(found.len())
        });
        found.is_some() && found == length
    };
    if !marks.wanted().all(has_length) {
        return Ok(None);
    }
    // Nothing of an earlier download gets into them.
    let owners = Owners::new(info.files().iter().map(|_| Owner::User), |_, _| ());
    let Ok(storage) = DiskStorage::open_among(root, info, marks.selection(), owners) else {
        return Ok(None);
    };
    match storage.check(&mut |_| (), cancel) {
        Ok(_) if is_complete(&storage) => Ok(storage.save_state().ok()),
        Err(e @ Error::Cancelled) => Err(failures::of_storage(&e)),
        Ok(_) | Err(_) => Ok(None),
    }
}

/// Whether every piece of the wanted files is there.
pub(crate) fn is_complete(storage: &DiskStorage) -> bool {
    let have = storage.have();
    storage.wanted().iter().all(|piece| have.get(piece))
}

/// What is known of the pieces of a torrent that does not run, without
/// reading its files: what was saved, as far as they have not changed since.
/// `None` where nothing can be said.
pub(crate) fn pieces(root: &Path, info: &Info, saved: &[u8]) -> Option<Bitfield> {
    if saved.is_empty() {
        return None;
    }
    // With no file selected nothing is written: of those that are, it would
    // take the bytes out of the side file.
    let storage = DiskStorage::open(root, info, Selection::only([])).ok()?;
    // Called off before its first piece: what is believed holds.
    match storage.resume(saved, &mut |_| (), &AtomicBool::new(true)) {
        Ok(_) | Err(Error::Cancelled) => Some(storage.have()),
        Err(_) => None,
    }
}

/// The bytes of the pieces that the wanted files need and that are not there.
pub(crate) fn missing(info: &Info, marks: &Marks, have: &Bitfield) -> u64 {
    let layout = Layout::new(info);
    let (mut bytes, mut next) = (0, 0);
    for file in marks.wanted() {
        // The files are in order, and the first piece can be that of the one
        // before.
        let pieces = layout.pieces_of(file);
        for piece in pieces.start.max(next)..pieces.end {
            let size = layout.piece_size(piece).unwrap_or(0);
            bytes += if have.get(piece) { 0 } else { size };
        }
        next = next.max(pieces.end);
    }
    bytes
}

/// The longest piece that is read to see whether a file is right. Hardly any
/// torrent has pieces of more than 32 MiB.
const LONGEST_PIECE: u64 = 64 << 20;

/// What is known about the files of a torrent before anybody looks at them.
#[derive(Debug, Clone)]
pub(crate) struct Past {
    pub(crate) origins: Origins,
    /// The state of the storage when it was last saved.
    pub(crate) saved: Vec<u8>,
    /// Nothing was written since then. Not so if the app was cut off.
    pub(crate) is_last: bool,
}

/// What becomes of a file that the torrent has downloaded, and that somebody
/// has changed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mending {
    /// The user knows of it and has tried again: its damaged parts are
    /// downloaded anew.
    Agreed,
    /// The user is to hear of it first.
    Asks,
    /// The user has chosen other files, and that does not go together.
    Refused,
}

/// Looks at the places of some files before the torrent writes there, and
/// says for each what is there now. Fails if something is at the place of one
/// that is wanted that is not the torrent's, nor certainly the file. So it
/// does if a wanted one that was complete has changed, but for one of the
/// torrent's if that is [agreed](Mending::Agreed).
///
/// Nothing is written.
pub(crate) fn settle(
    root: &Path,
    info: &Info,
    marks: &Marks,
    files: &[usize],
    past: &Past,
    mending: Mending,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, Origin)>, Failure> {
    let of_storage = |e: Error| failures::of_storage(&e);
    let storage = DiskStorage::open(root, info, Selection::only([])).map_err(of_storage)?;
    let changed = storage.changed_since(&past.saved).map_err(of_storage)?;
    let is_known = changed.is_some();
    let changed: HashSet<usize> = changed.unwrap_or_default().into_iter().collect();
    let still_has = |file| {
        storage
            .still_has(&past.saved, file, cancel)
            .map_err(of_storage)
    };
    let mut settled = Vec::with_capacity(files.len());
    let mut damaged = Vec::new();
    for &file in files {
        let Some(path) = info.safe_path(file) else {
            settled.push((file, Origin::Unknown));
            continue;
        };
        let path = root.join(path);
        let is_wanted = marks.is_wanted(file);
        let was = past.origins.of(file);
        let found = match fs::symlink_metadata(&path) {
            Ok(found) => Some(found),
            Err(e) if e.kind() == io::ErrorKind::NotFound || !is_wanted => None,
            Err(e) => {
                let words = format!("couldn't look at {}: {e}", path.display());
                return Err(Failure::disk((&e).into(), words));
            }
        };
        let is_right = || is_right(&path, file, info, &storage, cancel);
        let now = match (was, found) {
            // Whatever comes there now is not what was there.
            (_, None) => Origin::Unknown,
            (Origin::Unknown, _) if !is_wanted => Origin::Unknown,
            (Origin::Whole | Origin::Found, _) if is_known && !changed.contains(&file) => was,
            // It can be the same all the same, with another time.
            (Origin::Whole | Origin::Found, Some(found))
                if found.is_file() && (is_right()? || still_has(file)?) =>
            {
                was
            }
            (Origin::Whole | Origin::Found, _) if !is_wanted => Origin::Unknown,
            (Origin::Found, _) => return Err(failures::theirs_changed(&path)),
            (Origin::Whole, _) => {
                if mending != Mending::Agreed {
                    damaged.push(path);
                }
                was
            }
            (Origin::Made, _) if !past.is_last || !is_known || !changed.contains(&file) => was,
            // Somebody has it from elsewhere.
            (_, Some(found)) if found.is_file() && is_right()? => Origin::Found,
            (Origin::Made, _) if still_has(file)? => was,
            _ if !is_wanted => Origin::Unknown,
            _ => return Err(failures::in_the_way(&path)),
        };
        settled.push((file, now));
    }
    match (damaged.first(), mending) {
        (None, _) => Ok(settled),
        (Some(path), Mending::Refused) => Err(failures::would_be_written_over(path)),
        (Some(path), _) => Err(failures::changed(path, damaged.len() - 1)),
    }
}

/// Whether what is at `path` is this file of the torrent, byte for byte.
/// `false` also if that can't be told, because a piece that it shares with
/// other files is not there.
fn is_right(
    path: &Path,
    file: usize,
    info: &Info,
    storage: &DiskStorage,
    cancel: &AtomicBool,
) -> Result<bool, Failure> {
    let layout = storage.layout();
    let unreadable = |e: io::Error| {
        let words = format!("couldn't read {}: {e}", path.display());
        Failure::disk((&e).into(), words)
    };
    let mut content = fs::File::open(path).map_err(unreadable)?;
    if content.metadata().map_err(unreadable)?.len() != layout.file_length(file) {
        return Ok(false);
    }
    for piece in layout.pieces_of(file) {
        if cancel.load(Ordering::Relaxed) {
            return Err(failures::of_storage(&Error::Cancelled));
        }
        let size = layout.piece_size(piece).unwrap_or(0);
        let mut spans = layout.spans(piece, 0..u64::MAX);
        let span = spans.find(|span| span.file == file && !span.is_empty());
        let (Some(span), true) = (span, size <= LONGEST_PIECE) else {
            return Ok(false);
        };
        // Both are at most the size of the piece.
        let length = (span.at.end - span.at.start) as usize;
        let mut bytes = vec![0; length];
        content.read_exact(&mut bytes).map_err(unreadable)?;
        let is_good = if length as u64 == size {
            info.pieces().get(piece as usize) == Some(InfoHash::of(&bytes).as_bytes())
        } else {
            // The bytes of its neighbours are where the storage has them, and
            // those of this file may be in the side file.
            let block = Block {
                index: piece,
                begin: span.at.start as u32,
                length: length as u32,
            };
            storage.verify(piece).unwrap_or(false)
                && storage.read_block(block).is_ok_and(|right| right == bytes)
        };
        if !is_good {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Which files are there, and which of them have all of their `have` pieces.
pub(crate) fn on_disk(root: &Path, info: &Info, have: Option<&Bitfield>) -> OnDisk {
    if !root.is_dir() {
        return OnDisk::default();
    }
    let layout = Layout::new(info);
    let mut found = OnDisk {
        have: have.cloned(),
        ..OnDisk::default()
    };
    for file in 0..layout.file_count() {
        let Some(path) = info.safe_path(file) else {
            continue;
        };
        if !exists(&root.join(path)) {
            found.missing.push(file);
        } else if let Some(have) = have
            && layout.pieces_of(file).all(|piece| have.get(piece))
        {
            found.whole.push(file);
        }
    }
    found
}

/// The files of a torrent that is removed.
#[derive(Debug)]
pub(crate) struct Removal {
    pub(crate) root: PathBuf,
    pub(crate) info: Info,
    pub(crate) origins: Origins,
    pub(crate) is_apart: bool,
    /// The user wants the files deleted.
    pub(crate) all: bool,
    /// The state of the storage at the end of the last run. `None`: nobody
    /// knows what has become of the files since.
    pub(crate) saved: Option<Vec<u8>>,
}

impl Removal {
    /// Deletes the files that the torrent has made, or else only what is of
    /// no use to anybody without it: files that were never complete, and the
    /// bytes of their neighbours. Then the folders that are empty.
    ///
    /// What somebody else has put there stays, and so do the folders it is
    /// in, also if it has taken the place of an unfinished file. And unless
    /// all is to go, so does every file that was complete once, and every
    /// other that is not just as the torrent has left it.
    ///
    /// `cancel` ends the reading of files. Those that nothing can be told
    /// about then stay.
    pub(crate) fn run(self, cancel: &AtomicBool) {
        let Self { root, info, .. } = &self;
        // With no file selected it takes nothing out of the side file.
        let storage = DiskStorage::open(root, info, Selection::only([])).ok();
        let side_file = storage.as_ref().and_then(DiskStorage::side_file);
        let mut useless: Vec<PathBuf> = side_file.into_iter().collect();
        let in_part = match (&storage, &self.saved) {
            (Some(storage), Some(saved)) if !self.all => storage.left_in_part(saved),
            _ => Ok(Vec::new()),
        };
        let in_part = in_part.unwrap_or_else(|e| {
            warn!("couldn't find out which files of a torrent are unfinished: {e}");
            Vec::new()
        });
        let changed = match (&storage, &self.saved) {
            (Some(storage), Some(saved)) if self.all => storage.changed_since(saved),
            _ => Ok(None),
        };
        // Then the files stay that nobody can tell anything about.
        let changed = changed.map(Option::unwrap_or_default).unwrap_or_else(|e| {
            warn!("couldn't find out which files of a torrent have changed: {e}");
            (0..info.files().len()).collect()
        });
        let is_left = |file: usize| {
            let (Some(storage), Some(saved)) = (&storage, &self.saved) else {
                return true;
            };
            !changed.contains(&file) || storage.still_has(saved, file, cancel).unwrap_or(false)
        };
        for file in 0..info.files().len() {
            let is_useless = match self.origins.of(file) {
                Origin::Made if self.all => is_left(file),
                Origin::Made => in_part.contains(&file),
                Origin::Whole => self.all,
                Origin::Found | Origin::Unknown => false,
            };
            if is_useless && let Some(path) = info.safe_path(file) {
                useless.push(root.join(path));
            }
        }
        let mut folders = Vec::new();
        for path in useless {
            remove_file(&path);
            let within = path.ancestors().skip(1);
            let within = within.take_while(|folder| folder.starts_with(root) && folder != root);
            folders.extend(within.map(Path::to_owned));
        }
        if self.is_apart {
            folders.push(root.clone());
        }
        // The deepest first.
        folders.sort_by_key(|folder| std::cmp::Reverse(depth(folder)));
        folders.dedup();
        for folder in folders {
            // One that is not empty stays.
            let _ = fs::remove_dir(folder);
        }
    }
}

fn depth(path: &Path) -> usize {
    let is_name = |part: &Component<'_>| matches!(part, Component::Normal(_));
    path.components().filter(is_name).count()
}

fn remove_file(path: &Path) {
    // Never through a link that somebody has put there.
    if !fs::symlink_metadata(path).is_ok_and(|found| found.is_file()) {
        return;
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            warn!("couldn't delete {}: {e}", path.display());
        }
        _ => {}
    }
}

/// Whether all wanted files have gone: not one is there.
pub(crate) fn are_gone(root: &Path, info: &Info, marks: &Marks) -> bool {
    let mut paths = marks.wanted().filter_map(|file| info.safe_path(file));
    !paths.any(|path| exists(&root.join(path)))
}
