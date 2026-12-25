//! The side file: bytes of files nobody wants that share a piece with a file
//! somebody does.
//!
//! A piece is checked as a whole, so all of it has to be somewhere. What
//! belongs to a file that is not selected is *parked* in one file beside the
//! torrent, until that file is selected and gets its bytes.
//!
//! ```text
//! "AMDPARTS"            8 bytes
//! version, here 1       4 bytes, big-endian as every number here
//! info-hash            20 bytes
//! number of files       4 bytes
//! one byte per file     1 if its bytes are parked here, else 0
//! slots, each:
//!   piece plus 1        4 bytes, 0 for a slot that is free
//!   not used            4 bytes
//!   the piece           as many bytes as the longest piece has
//! ```
//!
//! In a slot the bytes stand where they stand in the piece. Those that
//! belong to a file with a place of its own are not there: they are holes,
//! or left over from another piece. The byte per file tells which.
//!
//! # Whose it is
//!
//! The file is named after the torrent, `.<name>.parts`, and several torrents
//! in one folder can have one name. So each has a second name to go to,
//! `.<info-hash>.parts`, which no other torrent uses.
//!
//! A torrent has the first name if it made the file there itself, which only
//! one of them can, or if the file starts with its info-hash. Anything else
//! at that name is left alone, also a file that was only begun: it may be
//! that another torrent is about to write its start.

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::handles::{Handle, Handles, Key, read_all_at, write_all_at};
use super::root::Root;
use super::{Error, Layout, Span};
use crate::InfoHash;

const MAGIC: &[u8; 8] = b"AMDPARTS";
const VERSION: u32 = 1;
/// Bytes before the byte per file.
const FIXED: usize = 8 + 4 + InfoHash::LEN + 4;
/// Bytes of a slot before those of the piece.
const SLOT_HEAD: u64 = 8;
/// The longest name every common file system takes, in bytes.
const LONGEST_NAME: usize = 255;

/// The folder and the files in it that are open.
#[derive(Debug)]
pub(super) struct Folder {
    pub(super) root: Root,
    pub(super) handles: Handles,
}

#[derive(Debug)]
pub(super) struct Parts {
    /// The names it can have, relative to the download folder. The last one
    /// is nobody else's.
    paths: Vec<PathBuf>,
    /// How the file starts, up to the byte per file.
    start: Vec<u8>,
    slot_length: u64,
    table: Mutex<Table>,
}

/// What is in the file.
#[derive(Debug)]
struct Table {
    /// Which of the paths our file is at. `None` if there is none.
    at: Option<usize>,
    /// By file: its bytes are here, not in a file of its own.
    parked: Vec<bool>,
    /// The slot of each piece that has one.
    slots: HashMap<u32, u32>,
    /// Slots without a piece, among the first `slot_count`.
    free: Vec<u32>,
    slot_count: u32,
}

/// Whose a file at one of the names is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Us,
    /// It is ours, but the app was stopped while it made it. Nothing was
    /// parked before the start was whole, so there is nothing in it.
    UsBegun,
    Other,
}

impl Parts {
    /// The side file of a torrent, and what is in it if it is there already.
    /// `name` is the torrent's own name in the download folder.
    pub(super) fn open(
        folder: &Folder,
        layout: &Layout,
        info_hash: InfoHash,
        name: &Path,
    ) -> Result<Self, Error> {
        let mut by_name = std::ffi::OsString::from(".");
        by_name.push(name);
        by_name.push(".parts");
        // A torrent can also be named like the info-hash of another one, and
        // must not get that one's second name.
        let name = name.as_os_str().as_encoded_bytes();
        let is_hash = name.len() == 2 * InfoHash::LEN && name.iter().all(u8::is_ascii_hexdigit);
        let is_usable = by_name.len() <= LONGEST_NAME && !is_hash;
        let by_name = is_usable.then(|| by_name.into());
        let paths = by_name
            .into_iter()
            .chain([format!(".{info_hash}.parts").into()])
            .collect();
        let file_count = layout.file_count();
        let mut start = Vec::with_capacity(FIXED);
        start.extend_from_slice(MAGIC);
        start.extend_from_slice(&VERSION.to_be_bytes());
        start.extend_from_slice(info_hash.as_bytes());
        // A torrent of more files than this is larger than any bencode
        // that was ever read; the info-hash tells torrents apart anyway.
        start.extend_from_slice(&u32::try_from(file_count).unwrap_or(u32::MAX).to_be_bytes());
        let parts = Self {
            paths,
            start,
            slot_length: SLOT_HEAD + layout.longest_piece(),
            table: Mutex::new(Table {
                at: None,
                parked: vec![false; file_count],
                slots: HashMap::new(),
                free: Vec::new(),
                slot_count: 0,
            }),
        };
        parts.find(folder, layout)?;
        Ok(parts)
    }

    fn lock(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn slot_start(&self, table: &Table, slot: u32) -> u64 {
        // A piece has at most 4 GiB (see `Pieces::new`), so this is far from
        // the end of 64 bits.
        (FIXED + table.parked.len()) as u64 + u64::from(slot) * self.slot_length
    }

    /// Where our file is, relative to the download folder. `None` if there is
    /// none.
    pub(super) fn path(&self) -> Option<&Path> {
        self.path_in(&self.lock())
    }

    fn path_in(&self, table: &Table) -> Option<&Path> {
        self.paths.get(table.at?).map(PathBuf::as_path)
    }

    /// As [`path`](Self::path), for when the file must be there.
    fn path_of(&self, folder: &Folder, table: &Table) -> Result<&Path, Error> {
        self.path_in(table)
            .ok_or_else(|| self.missing(folder, table))
    }

    /// The error for bytes that should be here and are not.
    pub(super) fn error_missing(&self, folder: &Folder) -> Error {
        self.missing(folder, &self.lock())
    }

    fn missing(&self, folder: &Folder, table: &Table) -> Error {
        // Without a file it is the place where one would be.
        let path = &self.paths[table.at.unwrap_or(0)];
        Error::Missing(folder.root.full(path))
    }

    /// What the disk says about the side file.
    pub(super) fn look(&self, folder: &Folder) -> Result<Option<Metadata>, Error> {
        match self.path() {
            Some(path) => folder.root.look(path),
            None => Ok(None),
        }
    }

    /// Finds out whose the file at one of the paths is.
    fn owner_of(&self, file: &File, which: usize, files: usize) -> std::io::Result<Owner> {
        let length = file.metadata()?.len();
        let mut start = vec![0; length.min(FIXED as u64) as usize];
        if !read_all_at(file, &mut start, 0)? || !self.start.starts_with(&start) {
            return Ok(Owner::Other);
        }
        let is_whole = length >= (FIXED + files) as u64;
        // The info-hash stands at the end of the start.
        let has_hash = start.len() == FIXED || which + 1 == self.paths.len();
        Ok(match (is_whole, has_hash) {
            (true, _) => Owner::Us,
            (false, true) => Owner::UsBegun,
            (false, false) => Owner::Other,
        })
    }

    /// Looks for our file at each of its names, and reads what is in it.
    fn find(&self, folder: &Folder, layout: &Layout) -> Result<(), Error> {
        let mut table = self.lock();
        for (which, path) in self.paths.iter().enumerate() {
            let Some(file) = folder.root.open(path)? else {
                continue;
            };
            let owner = self
                .owner_of(&file, which, table.parked.len())
                .map_err(|error| io(folder, path, error))?;
            if owner == Owner::Us {
                table.at = Some(which);
                return self
                    .load(&file, layout, &mut table)
                    .map_err(|error| io(folder, path, error));
            }
        }
        Ok(())
    }

    fn load(&self, file: &File, layout: &Layout, table: &mut Table) -> std::io::Result<()> {
        let mut parked = vec![0; table.parked.len()];
        read_all_at(file, &mut parked, FIXED as u64)?;
        for (file, parked) in parked.into_iter().enumerate() {
            table.parked[file] = parked == 1 && layout.is_real(file);
        }
        // A torrent has a slot for each piece at most.
        for slot in 0..layout.piece_count() {
            let mut head = [0; 4];
            if !read_all_at(file, &mut head, self.slot_start(table, slot))? {
                break;
            }
            table.slot_count = slot + 1;
            let piece = u32::from_be_bytes(head).checked_sub(1);
            match piece.filter(|piece| table.holds(layout, *piece)) {
                Some(piece) if !table.slots.contains_key(&piece) => {
                    table.slots.insert(piece, slot);
                }
                _ => table.free.push(slot),
            }
        }
        Ok(())
    }

    /// Makes our file, with the first file that is parked in it, and gives
    /// which of the paths it is at.
    ///
    /// Something can have come to any of the names since [`find`](Self::find),
    /// so only a file that was not there before is taken, or one that was
    /// certainly begun by us.
    fn make(&self, folder: &Folder, start: &[u8], files: usize) -> Result<(usize, File), Error> {
        for (which, path) in self.paths.iter().enumerate() {
            if let Some(file) = folder.root.create(path)? {
                if let Err(error) = write_all_at(&file, start, 0) {
                    // A file without our info-hash would be nobody's.
                    drop(file);
                    let _ = folder.root.remove(path);
                    return Err(io(folder, path, error));
                }
                return Ok((which, file));
            }
            let Some(file) = folder.root.open(path)? else {
                continue;
            };
            let owner = self
                .owner_of(&file, which, files)
                .map_err(|error| io(folder, path, error))?;
            match owner {
                Owner::Other => {}
                // Another storage of the same torrent has made it just now.
                Owner::Us => return Err(Error::NotOurs(folder.root.full(path))),
                Owner::UsBegun => {
                    if let Some(file) = folder.root.open_to_write(path)? {
                        write_all_at(&file, start, 0).map_err(|error| io(folder, path, error))?;
                        return Ok((which, file));
                    }
                }
            }
        }
        let last = &self.paths[self.paths.len() - 1];
        Err(Error::NotOurs(folder.root.full(last)))
    }

    /// The file that was opened at `path`, if it is still ours. Somebody can
    /// have deleted ours, and another torrent have taken the name.
    fn if_ours(
        &self,
        folder: &Folder,
        path: &Path,
        opened: Option<File>,
    ) -> Result<Option<File>, Error> {
        let Some(file) = opened else {
            return Ok(None);
        };
        let mut start = [0; FIXED];
        let is_there =
            read_all_at(&file, &mut start, 0).map_err(|error| io(folder, path, error))?;
        Ok((is_there && start[..] == self.start).then_some(file))
    }

    /// The file for writing, which must be there.
    fn writing<'a>(&self, folder: &'a Folder, path: &Path) -> Result<Handle<'a>, Error> {
        let open = || self.if_ours(folder, path, folder.root.open_to_write(path)?);
        folder
            .handles
            .get(Key::Parts, true, open)?
            .ok_or_else(|| Error::Missing(folder.root.full(path)))
    }

    /// True if the bytes of a file are here.
    pub(super) fn is_parked(&self, file: usize) -> bool {
        self.lock().parked.get(file).is_some_and(|parked| *parked)
    }

    /// True if there is room here for a piece, and so something to read.
    pub(super) fn has(&self, piece: u32) -> bool {
        self.lock().slots.contains_key(&piece)
    }

    /// The files whose bytes are here.
    pub(super) fn parked(&self) -> Vec<bool> {
        self.lock().parked.clone()
    }

    /// From now on the bytes of this file are here.
    pub(super) fn park(&self, folder: &Folder, file: usize) -> Result<(), Error> {
        let mut table = self.lock();
        if table.parked[file] {
            return Ok(());
        }
        if let Some(path) = self.path_in(&table) {
            let handle = self.writing(folder, path)?;
            write_all_at(&handle, &[1], (FIXED + file) as u64)
                .map_err(|error| io(folder, path, error))?;
        } else {
            let files = table.parked.len();
            let mut start = self.start.clone();
            start.resize(FIXED + files, 0);
            start[FIXED + file] = 1;
            folder.handles.get(Key::Parts, true, || {
                let (which, made) = self.make(folder, &start, files)?;
                table.at = Some(which);
                Ok(Some(made))
            })?;
        }
        table.parked[file] = true;
        Ok(())
    }

    /// Writes bytes of a parked file.
    pub(super) fn write(
        &self,
        folder: &Folder,
        piece: u32,
        at: u64,
        data: &[u8],
    ) -> Result<(), Error> {
        let (path, start) = {
            let mut table = self.lock();
            let path = self.path_of(folder, &table)?;
            let slot = match table.slots.get(&piece) {
                Some(slot) => *slot,
                None => {
                    let reused = table.free.last().copied();
                    let slot = reused.unwrap_or(table.slot_count);
                    if reused.is_none() {
                        // All of it at once, so that a read never meets the
                        // end of the file.
                        let end = self.slot_start(&table, slot) + self.slot_length;
                        self.writing(folder, path)?
                            .set_len(end)
                            .map_err(|error| io(folder, path, error))?;
                    }
                    self.write_head(folder, &table, slot, piece + 1)?;
                    match reused {
                        Some(_) => _ = table.free.pop(),
                        None => table.slot_count += 1,
                    }
                    table.slots.insert(piece, slot);
                    slot
                }
            };
            (path, self.slot_start(&table, slot) + SLOT_HEAD)
        };
        let handle = self.writing(folder, path)?;
        write_all_at(&handle, data, start + at).map_err(|error| io(folder, path, error))
    }

    /// Writes which piece a slot has: the piece plus 1, or 0.
    fn write_head(
        &self,
        folder: &Folder,
        table: &Table,
        slot: u32,
        head: u32,
    ) -> Result<(), Error> {
        let path = self.path_of(folder, table)?;
        let handle = self.writing(folder, path)?;
        write_all_at(&handle, &head.to_be_bytes(), self.slot_start(table, slot))
            .map_err(|error| io(folder, path, error))
    }

    /// Reads bytes of a parked file. False if they are not here.
    pub(super) fn read(
        &self,
        folder: &Folder,
        piece: u32,
        at: u64,
        buffer: &mut [u8],
    ) -> Result<bool, Error> {
        let (path, start) = {
            let table = self.lock();
            let (Some(path), Some(slot)) = (self.path_in(&table), table.slots.get(&piece)) else {
                return Ok(false);
            };
            (path, self.slot_start(&table, *slot) + SLOT_HEAD)
        };
        let open = || self.if_ours(folder, path, folder.root.open(path)?);
        let Some(handle) = folder.handles.get(Key::Parts, false, open)? else {
            return Ok(false);
        };
        read_all_at(&handle, buffer, start + at).map_err(|error| io(folder, path, error))
    }

    /// Hands the bytes of some files to `take`, which puts them where they
    /// belong, and forgets them here. The side file goes when nothing in it
    /// is needed any more.
    ///
    /// If this stops halfway, everything is still here and is moved again
    /// the next time: the files are taken off the list only after the last
    /// of their bytes was moved.
    pub(super) fn unpark(
        &self,
        folder: &Folder,
        layout: &Layout,
        files: &HashSet<usize>,
        mut take: impl FnMut(&Span, u64, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut slots: Vec<(u32, u32)> = {
            let table = self.lock();
            table
                .slots
                .iter()
                .map(|(piece, slot)| (*slot, *piece))
                .collect()
        };
        slots.sort_unstable();
        let mut buffer = vec![0; layout.longest_piece().min(256 * 1024) as usize];
        for (_, piece) in &slots {
            for span in layout.spans(*piece, 0..u64::MAX) {
                if span.is_empty() || !files.contains(&span.file) {
                    continue;
                }
                let mut done = 0;
                let length = span.range.end - span.range.start;
                while done < length {
                    let count = buffer.len().min((length - done) as usize);
                    let part = &mut buffer[..count];
                    if !self.read(folder, *piece, span.at.start + done, part)? {
                        // A slot is made in its full length, so somebody
                        // cut the file short.
                        return Err(self.error_missing(folder));
                    }
                    take(&span, span.range.start + done, part)?;
                    done += count as u64;
                }
            }
        }

        let mut table = self.lock();
        let path = self.path_of(folder, &table)?;
        let mut parked = table.parked.clone();
        for file in files {
            parked[*file] = false;
        }
        if !parked.contains(&true) {
            folder.handles.forget(Key::Parts);
            let found = self.if_ours(folder, path, folder.root.open(path)?)?;
            if found.is_some() {
                drop(found);
                folder.root.remove(path)?;
            }
            table.at = None;
            table.parked = parked;
            table.slots.clear();
            table.free.clear();
            table.slot_count = 0;
            return Ok(());
        }
        let bytes: Vec<u8> = parked.iter().map(|parked| u8::from(*parked)).collect();
        {
            let handle = self.writing(folder, path)?;
            write_all_at(&handle, &bytes, FIXED as u64).map_err(|error| io(folder, path, error))?;
        }
        table.parked = parked;
        for (slot, piece) in slots {
            if !table.holds(layout, piece) {
                self.write_head(folder, &table, slot, 0)?;
                table.slots.remove(&piece);
                table.free.push(slot);
            }
        }
        Ok(())
    }
}

/// What the system said about a file in the folder.
fn io(folder: &Folder, path: &Path, error: std::io::Error) -> Error {
    Error::io(folder.root.full(path), error)
}

impl Table {
    /// True if a piece has bytes of a file that is parked.
    fn holds(&self, layout: &Layout, piece: u32) -> bool {
        layout
            .spans(piece, 0..u64::MAX)
            .any(|span| !span.is_empty() && self.parked[span.file])
    }
}
