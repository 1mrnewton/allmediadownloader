//! Pieces in files.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard};

use super::handles::{Handle, Handles, Key, read_all_at, write_all_at};
use super::parts::{Folder, Parts};
use super::pieces::{At, Files, Found, Pieces};
use super::root::Root;
use super::saved::{Saved, Stamp, reaches};
use super::{CheckProgress, Error, Layout, Selection, Storage, names};
use crate::peer::{Bitfield, Block};
use crate::{Info, InfoHash};

/// Keeps the files of a torrent in a folder.
///
/// # Files
///
/// Each file stands at [`Info::safe_path`] in the download folder from its
/// first byte on. It has its final name while it is still incomplete, with
/// no ending such as `.part`; whether it is complete is for
/// [`have`](Storage::have) to say. A file is made when the first of its
/// bytes is written, and its folders with it. A file without bytes is made
/// together with the byte that comes after it in the torrent, or by
/// [`create_empty_files`](Self::create_empty_files).
///
/// A file that is there already is taken for an earlier download of the same
/// file: what is wrong in it is written over, and what is too much at its end
/// is cut off, with the first write to it. Choosing a folder where that harms
/// nobody is up to the caller.
///
/// # Files that are not selected
///
/// They do not appear. A piece that also has bytes of a selected file must be
/// complete to be checked, though, and there the bytes of the others go to a
/// file named `.<name of the torrent>.parts` in the download folder, or
/// `.<info-hash>.parts` if something else has that name, such as another
/// torrent of the same name. They move to the real file when it is selected,
/// and when the last of them has, the side file is deleted. It stays as long
/// as there are any, also after the download: without them those pieces could
/// not be checked again or given to others.
///
/// A file that is on the disk already is written to and read from even if it
/// is not selected (any more).
///
/// # Staying in the folder
///
/// [`open`](Self::open) refuses a torrent if two of its files would end in
/// the same place, also on a disk where `a` and `A` are the same name, or if
/// a symbolic link, or anything else that is not a folder or a file, stands
/// where one must be. Every part of a path is looked at again when the file
/// is opened to be read or written. What this cannot prevent is another
/// program that swaps a folder for a link at the very moment between the look
/// and the opening; such a program can write to those places itself.
///
/// # Limits
///
/// At most [`MAX_OPEN_FILES`](Self::MAX_OPEN_FILES) files are open at once.
#[derive(Debug)]
pub struct DiskStorage {
    info_hash: InfoHash,
    pieces: Pieces,
    files: Disk,
    /// Held while files are flushed.
    syncing: Mutex<()>,
}

/// The files, seen as the place where bytes are.
#[derive(Debug)]
struct Disk {
    folder: Folder,
    /// By file, relative to the download folder. `None` for padding.
    paths: Vec<Option<PathBuf>>,
    lengths: Vec<u64>,
    /// `None` for a torrent of nothing but padding.
    parts: Option<Parts>,
    /// Held for reading while a file is read or written, and for writing
    /// while bytes move from the side file to the real one.
    selection: RwLock<Selection>,
}

impl DiskStorage {
    /// How many files are open at once, at most.
    pub const MAX_OPEN_FILES: usize = 64;

    /// A torrent saved in the folder `root`, which need not be there yet.
    ///
    /// Nothing is known about the pieces at first: [`check`](Storage::check)
    /// or [`resume`](Self::resume) finds out which are there. This creates no
    /// files, with one exception: if a file is selected now that was not when
    /// the folder was last used, its bytes move out of the side file.
    ///
    /// One torrent must not be written to by two storages in the same folder
    /// at once.
    pub fn open(root: impl AsRef<Path>, info: &Info, selection: Selection) -> Result<Self, Error> {
        let pieces = Pieces::new(info)?;
        names::check(info)?;
        let folder = Folder {
            root: Root::new(root.as_ref())?,
            handles: Handles::new(Self::MAX_OPEN_FILES),
        };
        let paths: Vec<_> = (0..info.files().len())
            .map(|file| info.safe_path(file))
            .collect();
        let mut folders = HashSet::new();
        for path in paths.iter().flatten() {
            folder.root.look_remembering(path, &mut folders)?;
        }
        // The first part of every path is the name of the torrent.
        let name = paths.iter().flatten().next().and_then(|path| first(path));
        let parts = name
            .map(|name| Parts::open(&folder, pieces.layout(), info.info_hash(), name))
            .transpose()?;
        let files = Disk {
            folder,
            paths,
            lengths: info.files().iter().map(|file| file.length()).collect(),
            parts,
            selection: RwLock::new(selection),
        };
        files.unpark(pieces.layout(), &files.selection())?;
        Ok(Self {
            info_hash: info.info_hash(),
            pieces,
            files,
            syncing: Mutex::new(()),
        })
    }

    /// Where a file is, or will be once it is written. `None` for padding.
    pub fn path(&self, file: usize) -> Option<PathBuf> {
        let path = self.files.paths.get(file)?.as_ref()?;
        Some(self.files.folder.root.full(path))
    }

    /// Makes the selected files that have no bytes, where they are not there
    /// yet.
    ///
    /// Writing the pieces around them does that as well. This is for a
    /// torrent in which nothing is left to write: one with empty files only,
    /// or one whose other files were found complete.
    pub fn create_empty_files(&self) -> Result<(), Error> {
        self.files.create_empty_files(&self.files.selection())
    }

    /// Flushes the content of every file written to since the last call from
    /// the memory of the system to the disk itself.
    ///
    /// If that fails for some files, the others are flushed all the same, and
    /// the first error is given. The next call tries those files again, but
    /// not one that is gone: of that one there is nothing left to flush, and
    /// [`check`](Storage::check) finds out what is missing.
    pub fn sync(&self) -> Result<(), Error> {
        // One at a time: what another call has taken to flush is not on the
        // disk before that call is done.
        let _syncing = self.syncing.lock().unwrap_or_else(PoisonError::into_inner);
        let handles = &self.files.folder.handles;
        let mut result = Ok(());
        for key in handles.take_written() {
            if let Err(error) = self.files.sync(key) {
                let is_gone = matches!(
                    error,
                    Error::Missing(_)
                        | Error::Symlink(_)
                        | Error::NotAFile(_)
                        | Error::NotAFolder(_)
                );
                if !is_gone {
                    handles.put_back_written(key);
                }
                result = result.and(Err(error));
            }
        }
        result
    }

    /// What is known about the pieces now, for [`resume`](Self::resume) after
    /// a restart. The caller keeps the bytes; they mean nothing to others.
    ///
    /// It can be taken at any time, also during a check or after one that was
    /// called off, and the last one is good after a crash too: only the files
    /// that were written to since are checked again, and the pieces nobody
    /// had [checked](Storage::check) or [verified](Storage::verify) to the
    /// end since the last block was written to them. After a
    /// power failure a file can lack what the system had not put on the disk
    /// yet, so call [`sync`](Self::sync) first if the state has to hold then.
    pub fn save_state(&self) -> Result<Vec<u8>, Error> {
        // Windows brings the time of a file up to date when it is closed.
        self.files.folder.handles.close_idle();
        let saved = self.files.stamps(&self.files.selection())?;
        // The pieces after the files: what is written in between makes a
        // file newer than its stamp, and then it is checked.
        Ok(saved.to_bytes(self.info_hash, &self.pieces.found()))
    }

    /// Finds out which pieces are there, as [`check`](Storage::check) does,
    /// but believes a saved state about every piece that was known then and
    /// whose files have the size and the time of their last change that they
    /// had then.
    ///
    /// Bytes that are no saved state, one of another torrent or of another
    /// version are not an error: then everything is checked.
    ///
    /// This is for before the first block is written.
    pub fn resume(
        &self,
        saved: &[u8],
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        let layout = self.pieces.layout();
        let files = &self.files;
        let Some((then, known_then, had)) = Saved::from_bytes(saved, self.info_hash, layout) else {
            return self.check(progress, cancel);
        };
        files.folder.handles.close_idle();
        let now = files.stamps(&files.selection())?;
        let mut found = Found::nothing(layout.piece_count());
        for piece in known_then.iter() {
            let is_known = layout
                .spans(piece, 0..u64::MAX)
                .filter(|span| !span.is_empty())
                .all(|span| {
                    now.is_as_in(&then, span.file)
                        && now.reaches(&span, layout.file_length(span.file))
                });
            if is_known {
                found.mark(piece, had.get(piece));
            }
        }
        let known = found.known();
        self.pieces.replace_found(found);
        self.pieces.check(files, &known, progress, cancel)
    }
}

/// The first name in a path.
fn first(path: &Path) -> Option<&Path> {
    path.components().find_map(|part| match part {
        Component::Normal(name) => Some(Path::new::<OsStr>(name)),
        _ => None,
    })
}

impl Storage for DiskStorage {
    fn layout(&self) -> &Layout {
        self.pieces.layout()
    }

    fn have(&self) -> Bitfield {
        self.pieces.have()
    }

    fn wanted(&self) -> Bitfield {
        self.pieces.wanted(&self.files)
    }

    fn set_selection(&self, selection: Selection) -> Result<(), Error> {
        self.files.select(self.pieces.layout(), selection)
    }

    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), Error> {
        self.pieces.write_block(&self.files, block, data)
    }

    fn read_block(&self, block: Block) -> Result<Vec<u8>, Error> {
        self.pieces.read_block(&self.files, block)
    }

    fn verify(&self, piece: u32) -> Result<bool, Error> {
        self.pieces.verify(&self.files, piece)
    }

    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        // A file may have been replaced by another since it was opened.
        self.files.folder.handles.close_idle();
        let known = Bitfield::none(self.layout().piece_count());
        self.pieces.check(&self.files, &known, progress, cancel)
    }
}

impl Disk {
    fn selection(&self) -> RwLockReadGuard<'_, Selection> {
        self.selection
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Where a file is, relative to the download folder. Padding has no
    /// place and is never asked for: no span has it.
    fn path(&self, file: usize) -> &Path {
        self.paths
            .get(file)
            .and_then(Option::as_deref)
            .unwrap_or(Path::new(""))
    }

    fn error(&self, file: usize, error: std::io::Error) -> Error {
        Error::io(self.folder.root.full(self.path(file)), error)
    }

    /// The side file, if the bytes of this file are in it.
    fn parked_in(&self, file: usize) -> Option<&Parts> {
        self.parts.as_ref().filter(|parts| parts.is_parked(file))
    }

    /// Opens a file for reading. `None` if it is not there.
    fn reading(&self, file: usize) -> Result<Option<Handle<'_>>, Error> {
        let open = || self.folder.root.open(self.path(file));
        self.folder.handles.get(Key::File(file), false, open)
    }

    /// Opens a file for writing, and makes it if it is not there.
    fn writing(&self, file: usize) -> Result<Option<Handle<'_>>, Error> {
        let open = || {
            let opened = self.folder.root.open_or_create(self.path(file))?;
            self.cut_to_length(file, &opened)
                .map_err(|error| self.error(file, error))?;
            Ok(Some(opened))
        };
        self.folder.handles.get(Key::File(file), true, open)
    }

    /// Takes away what a file has past the length it should have.
    fn cut_to_length(&self, file: usize, opened: &File) -> std::io::Result<()> {
        if opened.metadata()?.len() > self.lengths[file] {
            opened.set_len(self.lengths[file])?;
        }
        Ok(())
    }

    fn write_real(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Error> {
        match self.writing(file)? {
            Some(handle) => {
                write_all_at(&handle, data, offset).map_err(|error| self.error(file, error))
            }
            None => Err(Error::Missing(self.folder.root.full(self.path(file)))),
        }
    }

    fn create_empty_files(&self, selection: &Selection) -> Result<(), Error> {
        for (file, path) in self.paths.iter().enumerate() {
            if path.is_some() && self.lengths[file] == 0 && selection.is_selected(file) {
                self.writing(file)?;
            }
        }
        Ok(())
    }

    /// Changes which files are wanted. Those that are now and have no bytes
    /// are made, and those that were parked get theirs. If that fails, the
    /// old selection stays.
    fn select(&self, layout: &Layout, new: Selection) -> Result<(), Error> {
        let mut selection = self
            .selection
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        self.create_empty_files(&new)?;
        self.unpark(layout, &new)?;
        *selection = new;
        Ok(())
    }

    /// Moves the bytes of the files that are `selected` out of the side file.
    /// Nobody else may use the files meanwhile.
    fn unpark(&self, layout: &Layout, selected: &Selection) -> Result<(), Error> {
        if let Some(parts) = &self.parts {
            let parked = parts.parked().into_iter().enumerate();
            let moving: HashSet<usize> = parked
                .filter(|(file, parked)| *parked && selected.is_selected(*file))
                .map(|(file, _)| file)
                .collect();
            if !moving.is_empty() {
                parts.unpark(&self.folder, layout, &moving, |span, offset, data| {
                    self.write_real(span.file, offset, data)
                })?;
            }
        }
        Ok(())
    }

    fn sync(&self, key: Key) -> Result<(), Error> {
        let mut _staying = None;
        let path = match (key, &self.parts) {
            (Key::File(file), _) => self.path(file),
            (Key::Parts, Some(parts)) => {
                // The side file goes when the selection changes. Until it is
                // flushed it has to stay, and if it is gone already, so is
                // the need to flush it.
                _staying = Some(self.selection());
                match parts.path() {
                    Some(path) => path,
                    None => return Ok(()),
                }
            }
            (Key::Parts, None) => return Ok(()),
        };
        let open = || self.folder.root.open_to_write(path);
        let Some(handle) = self.folder.handles.get_to_sync(key, open)? else {
            return Err(Error::Missing(self.folder.root.full(path)));
        };
        handle
            .sync_all()
            .map_err(|error| Error::io(self.folder.root.full(path), error))
    }

    /// What the disk says about every file. The guard keeps the files from
    /// moving meanwhile.
    fn stamps(&self, _selection: &RwLockReadGuard<'_, Selection>) -> Result<Saved, Error> {
        let mut folders = HashSet::new();
        let mut files = Vec::with_capacity(self.paths.len());
        for (file, path) in self.paths.iter().enumerate() {
            files.push(match path {
                None => Stamp::Absent,
                Some(_) if self.parked_in(file).is_some() => Stamp::Parked,
                Some(path) => Stamp::of(self.folder.root.look_remembering(path, &mut folders)?),
            });
        }
        let parts = match &self.parts {
            Some(parts) => Stamp::of(parts.look(&self.folder)?),
            None => Stamp::Absent,
        };
        Ok(Saved { parts, files })
    }
}

impl Files for Disk {
    fn is_selected(&self, file: usize) -> bool {
        self.selection().is_selected(file)
    }

    fn write(&self, at: At, data: &[u8]) -> Result<(), Error> {
        let selection = self.selection();
        let is_selected = selection.is_selected(at.file);
        if data.is_empty() {
            // Without bytes it is only made, and only if it is wanted.
            return if is_selected {
                self.writing(at.file).map(|_| ())
            } else {
                Ok(())
            };
        }
        if let Some(parts) = &self.parts {
            // A file that is there keeps getting its bytes, selected or not.
            if parts.is_parked(at.file)
                || !is_selected && self.folder.root.look(self.path(at.file))?.is_none()
            {
                parts.park(&self.folder, at.file)?;
                return parts.write(&self.folder, at.piece, at.in_piece, data);
            }
        }
        self.write_real(at.file, at.offset, data)
    }

    fn read(&self, at: At, buffer: &mut [u8]) -> Result<bool, Error> {
        let _staying = self.selection();
        if let Some(parts) = self.parked_in(at.file) {
            return parts.read(&self.folder, at.piece, at.in_piece, buffer);
        }
        let Some(handle) = self.reading(at.file)? else {
            return Ok(false);
        };
        read_all_at(&handle, buffer, at.offset).map_err(|error| self.error(at.file, error))
    }

    fn has(&self, at: At, length: u64) -> Result<bool, Error> {
        let _staying = self.selection();
        if let Some(parts) = self.parked_in(at.file) {
            return Ok(parts.has(at.piece));
        }
        let Some(handle) = self.reading(at.file)? else {
            return Ok(false);
        };
        let found = handle
            .metadata()
            .map_err(|error| self.error(at.file, error))?;
        Ok(reaches(
            found.len(),
            at.offset + length,
            self.lengths[at.file],
        ))
    }

    fn missing(&self, at: At) -> Error {
        match self.parked_in(at.file) {
            Some(parts) => parts.error_missing(&self.folder),
            None => Error::Missing(self.folder.root.full(self.path(at.file))),
        }
    }
}
