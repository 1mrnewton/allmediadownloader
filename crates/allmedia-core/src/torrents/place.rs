//! Where the files of a torrent go, and their removal. All of this waits for
//! the disk: call it on a thread made for that.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use allmedia_torrent::{
    Info,
    peer::Bitfield,
    storage::{DiskStorage, Error, Storage},
};
use tracing::warn;

use super::{failures, record::Marks};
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
    let Ok(storage) = DiskStorage::open(root, info, marks.selection()) else {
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
pub(crate) fn pieces(root: &Path, info: &Info, marks: &Marks, saved: &[u8]) -> Option<Bitfield> {
    if saved.is_empty() {
        return None;
    }
    let storage = DiskStorage::open(root, info, marks.selection()).ok()?;
    // Called off before its first piece: what is believed holds.
    match storage.resume(saved, &mut |_| (), &AtomicBool::new(true)) {
        Ok(_) | Err(Error::Cancelled) => Some(storage.have()),
        Err(_) => None,
    }
}

/// The files of a torrent that is removed.
#[derive(Debug)]
pub(crate) struct Removal {
    pub(crate) root: PathBuf,
    pub(crate) info: Info,
    pub(crate) marks: Marks,
    pub(crate) is_apart: bool,
    /// Complete files go too.
    pub(crate) all: bool,
    /// The state of the storage at the end of the last run. `None`: nobody
    /// knows which files are complete.
    pub(crate) saved: Option<Vec<u8>>,
}

impl Removal {
    /// Deletes the files that the torrent has made, and what is of no use to
    /// anybody without it: files that are not complete, and the bytes of
    /// their neighbours. Then the folders that are empty. What somebody else
    /// has put there stays, and so do the folders it is in.
    pub(crate) fn run(self) {
        let Self { root, info, .. } = &self;
        let storage = DiskStorage::open(root, info, self.marks.selection());
        let side_file = storage.ok().and_then(|storage| storage.side_file());
        let mut useless: Vec<PathBuf> = side_file.into_iter().collect();
        let have = match (&self.saved, self.all) {
            (Some(saved), false) => pieces(root, info, &self.marks, saved),
            _ => None,
        };
        let layout = allmedia_torrent::storage::Layout::new(info);
        for (file, mark) in self.marks.0.iter().enumerate() {
            let is_useless = || {
                let have = have.as_ref();
                have.is_some_and(|have| !layout.pieces_of(file).all(|piece| have.get(piece)))
            };
            if mark.is_ours()
                && (self.all || is_useless())
                && let Some(path) = info.safe_path(file)
            {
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
