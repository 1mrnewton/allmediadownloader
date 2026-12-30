//! Pieces in files.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError, RwLock, RwLockReadGuard};

use super::handles::{Handle, Handles, Key, read_all_at, write_all_at};
use super::owners::{Owner, Owners, Watch};
use super::parts::{Folder, Parts};
use super::pieces::{At, Files, Found, Pieces};
use super::root::Root;
use super::saved::{Saved, Stamp, reaches};
use super::{CheckProgress, Error, Layout, Selection, Storage, names};
use crate::peer::{BLOCK_SIZE, Bitfield, Block};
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
/// nobody is up to the caller, or [`open_among`](Self::open_among) is told
/// whose the files are.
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
    /// Whose the files are. `None`: all that is there is the torrent's.
    watch: Option<Watch>,
    /// How often bytes moved out of the side file. Changes only while
    /// `selection` is held for writing.
    moves: AtomicU64,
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
        Self::open_in(root.as_ref(), info, selection, None)
    }

    /// As [`open`](Self::open), in a folder where some files may be somebody
    /// else's: only those are written to that are the torrent's by `owners`,
    /// or that this storage makes.
    ///
    /// A file of the torrent that another has taken the place of is not
    /// written to either, as far as its length or the system shows that when
    /// it is opened. What this cannot prevent is another program that writes
    /// to the same file while it is open here.
    pub fn open_among(
        root: impl AsRef<Path>,
        info: &Info,
        selection: Selection,
        owners: Owners,
    ) -> Result<Self, Error> {
        Self::open_in(root.as_ref(), info, selection, Some(owners))
    }

    fn open_in(
        root: &Path,
        info: &Info,
        selection: Selection,
        owners: Option<Owners>,
    ) -> Result<Self, Error> {
        let pieces = Pieces::new(info)?;
        names::check(info)?;
        let folder = Folder {
            root: Root::new(root)?,
            handles: Handles::new(Self::MAX_OPEN_FILES),
        };
        let paths: Vec<_> = (0..info.files().len())
            .map(|file| info.safe_path(file))
            .collect();
        let mut folders = HashSet::new();
        let mut found = Vec::with_capacity(paths.len());
        for path in &paths {
            found.push(match path {
                Some(path) => folder.root.look_remembering(path, &mut folders)?,
                None => None,
            });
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
            watch: owners.map(|owners| Watch::new(owners, found)),
            moves: AtomicU64::new(0),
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

    /// The file beside the torrent's own with the bytes of files that are not
    /// selected, if there is one now. It is of no use to anybody but a storage
    /// of this torrent, so whoever deletes the torrent's files deletes it too,
    /// once no storage uses it.
    pub fn side_file(&self) -> Option<PathBuf> {
        let path = self.files.parts.as_ref()?.path()?;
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
        self.sync_telling(|| {})
    }

    /// `taken` is called whenever it is settled which files to flush next.
    fn sync_telling(&self, mut taken: impl FnMut()) -> Result<(), Error> {
        // One at a time: what another call has taken to flush is not on the
        // disk before that call is done.
        let _syncing = self.syncing.lock().unwrap_or_else(PoisonError::into_inner);
        let handles = &self.files.folder.handles;
        let mut result = Ok(());
        loop {
            let moves = self.files.moves();
            let keys = handles.take_written();
            taken();
            for key in keys {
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
            // Bytes that were in the side file when this was called can have
            // moved to a file that was not among those.
            if result.is_err() || self.files.moves() == moves {
                return result;
            }
        }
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
        let have = self.pieces.check(files, &known, progress, cancel)?;
        self.note_whole(0..layout.file_count());
        Ok(have)
    }

    /// The files that were left unfinished when a state was
    /// [saved](Self::save_state): each lacks a piece, and is just as it was
    /// then. One that somebody has changed since is not among them, and neither
    /// is one of which nothing is known for sure.
    ///
    /// This is for whoever tidies up after a torrent that is given up. As
    /// [`resume`](Self::resume), it is for before the first block is written.
    pub fn left_in_part(&self, saved: &[u8]) -> Result<Vec<usize>, Error> {
        let layout = self.pieces.layout();
        let state = Saved::from_bytes(saved, self.info_hash, layout);
        let Some((then, known, had)) = state else {
            return Ok(Vec::new());
        };
        self.files.folder.handles.close_idle();
        let now = self.files.stamps(&self.files.selection())?;
        let mut found = Vec::new();
        for file in (0..layout.file_count()).filter(|file| now.is_same_file(&then, *file)) {
            for piece in layout.pieces_of(file) {
                let is_missing = if known.get(piece) {
                    !had.get(piece)
                } else {
                    // It was being written, so it says something only if all
                    // of it is as it was.
                    let mut spans = layout.spans(piece, 0..u64::MAX);
                    spans.all(|span| now.is_as_it_was(&then, span.file)) && !self.verify(piece)?
                };
                if is_missing {
                    found.push(file);
                    break;
                }
            }
        }
        Ok(found)
    }

    /// The files that are there and not as they were when a state was
    /// [saved](Self::save_state), or that somebody else had changed by then.
    /// `None` if the bytes are no state of this torrent.
    ///
    /// As [`resume`](Self::resume), it is for before the first block is
    /// written.
    pub fn changed_since(&self, saved: &[u8]) -> Result<Option<Vec<usize>>, Error> {
        let layout = self.pieces.layout();
        let Some((then, ..)) = Saved::from_bytes(saved, self.info_hash, layout) else {
            return Ok(None);
        };
        self.files.folder.handles.close_idle();
        let now = self.files.stamps(&self.files.selection())?;
        let files = 0..layout.file_count();
        let is_changed = |file: &usize| {
            let is_there = !matches!(now.files[*file], Stamp::Absent | Stamp::Parked);
            is_there && !now.is_same_file(&then, *file)
        };
        Ok(Some(files.filter(is_changed).collect()))
    }

    /// Whether a file that has [changed](Self::changed_since) still has what
    /// it had by the state, and nothing else: it is as long as it was, every
    /// piece of it that was there is right, and there was one. Each of the
    /// others has come since, or still has a block without a byte, which no
    /// peer had sent.
    ///
    /// It reads the file. `cancel` ends that, as it does a
    /// [check](Storage::check).
    pub fn still_has(&self, saved: &[u8], file: usize, cancel: &AtomicBool) -> Result<bool, Error> {
        let layout = self.pieces.layout();
        let state = Saved::from_bytes(saved, self.info_hash, layout);
        let Some((then, known, had)) = state else {
            return Ok(false);
        };
        let now = self.files.stamps(&self.files.selection())?;
        let length = then.files[file].length();
        if length.is_some() && length != now.files[file].length() {
            return Ok(false);
        }
        let mut has_any = false;
        for piece in layout.pieces_of(file) {
            let was_there = known.get(piece) && had.get(piece);
            has_any |= was_there;
            let is_as_left = !was_there && self.has_gap(piece, file)?;
            if !is_as_left
                && !self
                    .pieces
                    .verify_unless(&self.files, piece, cancel, || {})?
            {
                return Ok(false);
            }
        }
        Ok(has_any)
    }

    /// Whether a file that was written to since a state was
    /// [saved](Self::save_state) can still be the one of that state: one of
    /// the pieces it had is right, or it had none. Stops at the first.
    pub fn has_some_of(
        &self,
        saved: &[u8],
        file: usize,
        cancel: &AtomicBool,
    ) -> Result<bool, Error> {
        let layout = self.pieces.layout();
        let state = Saved::from_bytes(saved, self.info_hash, layout);
        let Some((_, known, had)) = state else {
            return Ok(true);
        };
        let was_there = |piece: &u32| known.get(*piece) && had.get(*piece);
        let mut had_none = true;
        for piece in layout.pieces_of(file).filter(was_there) {
            had_none = false;
            if (self.pieces).verify_unless(&self.files, piece, cancel, || {})? {
                return Ok(true);
            }
        }
        Ok(had_none)
    }

    /// The pieces that were there when a state was [saved](Self::save_state),
    /// whatever has become of the files since. `None` if the bytes are no
    /// state of this torrent.
    pub fn had(&self, saved: &[u8]) -> Option<Bitfield> {
        let layout = self.pieces.layout();
        let (_, known, had) = Saved::from_bytes(saved, self.info_hash, layout)?;
        let mut pieces = Bitfield::none(layout.piece_count());
        for piece in known.iter().filter(|piece| had.get(*piece)) {
            pieces.set(piece);
        }
        Some(pieces)
    }

    /// Whether a block of this piece has not come: all of its bytes are
    /// zeros, which is what a file has where nobody has written, or a file
    /// ends before it. In a piece that is not right that tells one that is
    /// still being downloaded from one that is damaged, unless a block of it
    /// is nothing but zeros.
    pub fn lacks_a_block(&self, piece: u32) -> Result<bool, Error> {
        let block = u64::from(BLOCK_SIZE);
        let size = self.layout().piece_size(piece).unwrap_or(0);
        let mut buffer = [0; BLOCK_SIZE as usize];
        for start in (0..size).step_by(BLOCK_SIZE as usize) {
            let (mut has_place, mut has_any) = (false, false);
            let spans = self.layout().spans(piece, start..start + block);
            for span in spans.filter(|span| !span.is_empty()) {
                has_place = true;
                let bytes = &mut buffer[span.at.start as usize..span.at.end as usize];
                let at = At {
                    file: span.file,
                    offset: span.range.start,
                    piece,
                    in_piece: start + span.at.start,
                };
                if self.files.read(at, bytes)? {
                    has_any |= bytes.iter().any(|byte| *byte != 0);
                } else if self.files.has(at, 1)? {
                    // It ends in the middle of this.
                    has_any = true;
                } else {
                    return Ok(true);
                }
            }
            if has_place && !has_any {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether a block of this piece lacks all of its bytes in this file:
    /// they are zeros, or the file ends before.
    fn has_gap(&self, piece: u32, file: usize) -> Result<bool, Error> {
        let block = u64::from(BLOCK_SIZE);
        let mut buffer = [0; BLOCK_SIZE as usize];
        for span in self.layout().spans(piece, 0..u64::MAX) {
            if span.file != file {
                continue;
            }
            let mut start = span.at.start;
            while start < span.at.end {
                let end = span.at.end.min((start / block + 1) * block);
                let bytes = &mut buffer[..(end - start) as usize];
                let at = At {
                    file,
                    offset: span.range.start + (start - span.at.start),
                    piece,
                    in_piece: start,
                };
                if !self.files.read(at, bytes)? || bytes.iter().all(|byte| *byte == 0) {
                    return Ok(true);
                }
                start = end;
            }
        }
        Ok(false)
    }

    /// Tells the owner which of these files are the torrent's and have all of
    /// their pieces, if that is news.
    fn note_whole(&self, files: impl Iterator<Item = usize>) {
        let Some(watch) = &self.files.watch else {
            return;
        };
        for file in files {
            let has_all = || self.pieces.has_all(self.layout().pieces_of(file));
            if self.files.parked_in(file).is_none() && has_all() {
                watch.note_whole(file);
            }
        }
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
        self.files.select(self.pieces.layout(), selection)?;
        // The last bytes of a file can have come out of the side file.
        self.note_whole(0..self.layout().file_count());
        Ok(())
    }

    fn write_block(&self, block: Block, data: &[u8]) -> Result<(), Error> {
        self.pieces.write_block(&self.files, block, data)
    }

    fn read_block(&self, block: Block) -> Result<Vec<u8>, Error> {
        self.pieces.read_block(&self.files, block)
    }

    fn verify(&self, piece: u32) -> Result<bool, Error> {
        let is_good = self.pieces.verify(&self.files, piece)?;
        self.files.look_at_places(self.layout(), piece, is_good)?;
        if is_good {
            let spans = self.layout().spans(piece, 0..u64::MAX);
            self.note_whole(spans.map(|span| span.file));
        }
        Ok(is_good)
    }

    fn check(
        &self,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        // A file may have been replaced by another since it was opened.
        self.files.folder.handles.close_idle();
        let known = Bitfield::none(self.layout().piece_count());
        let have = self.pieces.check(&self.files, &known, progress, cancel)?;
        self.note_whole(0..self.layout().file_count());
        Ok(have)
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
            let opened = match &self.watch {
                Some(watch) => self.open_or_make(file, watch)?,
                None => self.folder.root.open_or_create(self.path(file))?,
            };
            self.cut_to_length(file, &opened)
                .map_err(|error| self.error(file, error))?;
            Ok(Some(opened))
        };
        self.folder.handles.get(Key::File(file), true, open)
    }

    /// Opens a file for writing if it is the torrent's, or else makes it.
    fn open_or_make(&self, file: usize, watch: &Watch) -> Result<File, Error> {
        let path = self.path(file);
        if watch.owner(file) == Owner::Torrent
            && let Some(opened) = self.folder.root.open_to_write(path)?
        {
            watch.look(file, &opened, &self.folder.root.full(path))?;
            return Ok(opened);
        }
        let made = self.folder.root.create(path)?;
        let made = made.ok_or_else(|| Error::InTheWay(self.folder.root.full(path)))?;
        let noted = watch.note_made(file, &made);
        noted.map_err(|error| self.error(file, error))?;
        Ok(made)
    }

    fn owner(&self, file: usize) -> Owner {
        let watch = self.watch.as_ref();
        watch.map_or(Owner::Torrent, |watch| watch.owner(file))
    }

    /// Takes away what a file has past the length it should have.
    fn cut_to_length(&self, file: usize, opened: &File) -> std::io::Result<()> {
        if opened.metadata()?.len() > self.lengths[file] {
            opened.set_len(self.lengths[file])?;
        }
        Ok(())
    }

    /// Fails if somebody has put another file at the place of one that this
    /// piece is in. As long as that is open here nothing else tells: the bytes
    /// go to the one that has lost its place.
    fn look_at_places(&self, layout: &Layout, piece: u32, is_good: bool) -> Result<(), Error> {
        let Some(watch) = &self.watch else {
            return Ok(());
        };
        for span in layout.spans(piece, 0..u64::MAX) {
            let file = span.file;
            if span.is_empty() || self.parked_in(file).is_some() {
                continue;
            }
            let path = self.path(file);
            let Some(found) = self.folder.root.look(path)? else {
                continue;
            };
            // Nobody writes to a file of the user's here. If it is not right
            // any more, the piece never is.
            let is_known = || is_good || watch.owner(file) != Owner::User;
            if watch.is_replaced(file, &found) || !is_known() && watch.is_other(file, found) {
                return Err(Error::InTheWay(self.folder.root.full(path)));
            }
        }
        Ok(())
    }

    fn write_real(&self, file: usize, offset: u64, data: &[u8]) -> Result<(), Error> {
        if self.owner(file) == Owner::User {
            return Ok(());
        }
        match self.writing(file)? {
            Some(handle) => {
                let written = write_all_at(&handle, data, offset);
                if let Some(watch) = &self.watch {
                    watch.note_written(file, &handle);
                }
                written.map_err(|error| self.error(file, error))
            }
            None => Err(Error::Missing(self.folder.root.full(self.path(file)))),
        }
    }

    fn create_empty_files(&self, selection: &Selection) -> Result<(), Error> {
        for (file, path) in self.paths.iter().enumerate() {
            if path.is_some() && self.lengths[file] == 0 && selection.is_selected(file) {
                self.make_empty(file)?;
            }
        }
        Ok(())
    }

    /// Makes a file that has no bytes. If somebody has put some into it, they
    /// stay.
    fn make_empty(&self, file: usize) -> Result<(), Error> {
        let is_known = self.watch.is_some() && self.owner(file) != Owner::Unknown;
        if !is_known || self.folder.root.look(self.path(file))?.is_none() {
            self.writing(file)?;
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
                self.moves.fetch_add(1, Ordering::Relaxed);
                parts.unpark(&self.folder, layout, &moving, |span, offset, data| {
                    self.write_real(span.file, offset, data)
                })?;
            }
        }
        Ok(())
    }

    /// How often bytes have moved out of the side file. Waits for a move that
    /// is under way.
    fn moves(&self) -> u64 {
        let _staying = self.selection();
        self.moves.load(Ordering::Relaxed)
    }

    fn sync(&self, key: Key) -> Result<(), Error> {
        let mut _staying = None;
        let path = match (key, &self.parts) {
            (Key::File(file), _) => self.path(file),
            (Key::Parts, Some(parts)) => {
                // The side file goes when the selection changes. Until it is
                // flushed it has to stay. If it is gone already, its bytes
                // are in other files, and the caller flushes those next.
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
                Some(path) => {
                    let found = self.folder.root.look_remembering(path, &mut folders)?;
                    match (self.parked_in(file), &self.watch) {
                        (None, None) => Stamp::of(found.as_ref()),
                        (None, Some(watch)) => watch.stamp(file, Stamp::of(found.as_ref())),
                        (Some(_), _) if found.is_none() => Stamp::Parked,
                        // Some of its bytes are in the one, and some in the
                        // other.
                        (Some(_), _) => Stamp::Timeless,
                    }
                }
            });
        }
        let parts = match &self.parts {
            Some(parts) => Stamp::of(parts.look(&self.folder)?.as_ref()),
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
                self.make_empty(at.file)
            } else {
                Ok(())
            };
        }
        if let Some(parts) = &self.parts {
            // A file that is there keeps getting its bytes, selected or not,
            // unless it is somebody else's.
            let has_place = || match self.owner(at.file) {
                Owner::Torrent => Ok(self.folder.root.look(self.path(at.file))?.is_some()),
                Owner::User => Ok(true),
                Owner::Unknown => Ok(false),
            };
            if parts.is_parked(at.file) || !is_selected && !has_place()? {
                parts.park(&self.folder, at.file)?;
                return parts.write(&self.folder, at.piece, at.in_piece, data);
            }
        }
        self.write_real(at.file, at.offset, data)
    }

    fn read(&self, at: At, buffer: &mut [u8]) -> Result<bool, Error> {
        let _staying = self.selection();
        // Beside what is parked somebody else can have the file.
        if let Some(parts) = self.parked_in(at.file).filter(|parts| parts.has(at.piece)) {
            return parts.read(&self.folder, at.piece, at.in_piece, buffer);
        }
        let Some(handle) = self.reading(at.file)? else {
            return Ok(false);
        };
        read_all_at(&handle, buffer, at.offset).map_err(|error| self.error(at.file, error))
    }

    fn has(&self, at: At, length: u64) -> Result<bool, Error> {
        let _staying = self.selection();
        if self
            .parked_in(at.file)
            .is_some_and(|parts| parts.has(at.piece))
        {
            return Ok(true);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::Item;

    /// Three files of 24 zeros in pieces of 32: the middle one shares a piece
    /// with each of the others.
    fn three() -> Info {
        let file = |name: &str| {
            Item::dict([
                ("length", Item::from(24)),
                ("path", Item::list([Item::from(name)])),
            ])
        };
        let hashes = [32, 32, 8].map(|length| *InfoHash::of(&vec![0; length]).as_bytes());
        let info = Item::dict([
            ("name", Item::from("t")),
            ("piece length", Item::from(32)),
            ("pieces", Item::from(hashes.concat())),
            ("files", Item::list(["a", "b", "c"].map(file))),
        ]);
        Info::from_bytes(&info.encode()).unwrap()
    }

    #[test]
    fn bytes_that_move_while_files_are_flushed_are_flushed_too() {
        // Beside this program, in the folder of the build.
        let root = std::env::current_exe().unwrap().with_file_name(format!(
            "storage-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        // The side file goes, or it stays for the bytes of the last file.
        for selected in [Selection::all(), Selection::only([0, 1])] {
            let storage = DiskStorage::open(&root, &three(), Selection::only([1])).unwrap();
            for index in 0..2 {
                let (begin, length) = (0, 32);
                let block = Block {
                    index,
                    begin,
                    length,
                };
                storage.write_block(block, &[0; 32]).unwrap();
            }
            let mut rounds = 0;
            let result = storage.sync_telling(|| {
                if rounds == 0 {
                    storage.set_selection(selected.clone()).unwrap();
                }
                rounds += 1;
            });
            let left = storage.files.folder.handles.take_written();
            drop(storage);
            std::fs::remove_dir_all(&root).unwrap();
            result.unwrap();
            assert_eq!(rounds, 2);
            assert!(left.is_empty(), "{left:?}");
        }
    }
}
