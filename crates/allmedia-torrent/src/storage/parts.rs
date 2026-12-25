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

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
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
    /// Relative to the download folder.
    path: PathBuf,
    /// How the file starts, up to the byte per file.
    start: Vec<u8>,
    slot_length: u64,
    table: Mutex<Table>,
}

/// What is in the file.
#[derive(Debug)]
struct Table {
    /// Whether the file is there, and whose it is.
    state: State,
    /// By file: its bytes are here, not in a file of its own.
    parked: Vec<bool>,
    /// The slot of each piece that has one.
    slots: HashMap<u32, u32>,
    /// Slots without a piece, among the first `slot_count`.
    free: Vec<u32>,
    slot_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Absent,
    Ours,
    /// Something else has the name.
    Foreign,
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
        let mut path = std::ffi::OsString::from(".");
        path.push(name);
        path.push(".parts");
        if path.len() > LONGEST_NAME {
            path = format!(".{info_hash}.parts").into();
        }
        let file_count = layout.file_count();
        let mut start = Vec::with_capacity(FIXED);
        start.extend_from_slice(MAGIC);
        start.extend_from_slice(&VERSION.to_be_bytes());
        start.extend_from_slice(info_hash.as_bytes());
        // A torrent of more files than this is larger than any bencode
        // that was ever read; the info-hash tells torrents apart anyway.
        start.extend_from_slice(&u32::try_from(file_count).unwrap_or(u32::MAX).to_be_bytes());
        let parts = Self {
            path: path.into(),
            start,
            slot_length: SLOT_HEAD + layout.longest_piece(),
            table: Mutex::new(Table {
                state: State::Absent,
                parked: vec![false; file_count],
                slots: HashMap::new(),
                free: Vec::new(),
                slot_count: 0,
            }),
        };
        parts.load(folder, layout)?;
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

    /// Relative to the download folder.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    fn full_path(&self, folder: &Folder) -> PathBuf {
        folder.root.full(&self.path)
    }

    fn error(&self, folder: &Folder, error: std::io::Error) -> Error {
        Error::io(self.full_path(folder), error)
    }

    /// What the disk says about the side file.
    pub(super) fn look(&self, folder: &Folder) -> Result<Option<Metadata>, Error> {
        folder.root.look(&self.path)
    }

    fn load(&self, folder: &Folder, layout: &Layout) -> Result<(), Error> {
        let mut table = self.lock();
        let Some(length) = self.look(folder)?.map(|found| found.len()) else {
            return Ok(());
        };
        let Some(file) = self.reading(folder)? else {
            return Ok(());
        };
        let read = |buffer: &mut [u8], offset| {
            read_all_at(&file, buffer, offset).map_err(|error| self.error(folder, error))
        };
        let mut start = vec![0; FIXED.min(length as usize)];
        if !read(&mut start, 0)? || !self.start.starts_with(&start) {
            table.state = State::Foreign;
            return Ok(());
        }
        let mut parked = vec![0; table.parked.len()];
        if length < FIXED as u64 || !read(&mut parked, FIXED as u64)? {
            // The app was stopped while it made the file. Nothing was
            // parked before the start was whole, so it is made again.
            return Ok(());
        }
        table.state = State::Ours;
        for (file, parked) in parked.into_iter().enumerate() {
            table.parked[file] = parked == 1 && layout.is_real(file);
        }
        // A torrent has a slot for each piece at most.
        for slot in 0..layout.piece_count() {
            let mut head = [0; 4];
            if !read(&mut head, self.slot_start(&table, slot))? {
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

    /// The file for reading. `None` if it is not there.
    fn reading<'a>(&self, folder: &'a Folder) -> Result<Option<Handle<'a>>, Error> {
        let open = || folder.root.open(&self.path);
        folder.handles.get(Key::Parts, false, open)
    }

    /// The file for writing, which must be there.
    fn writing<'a>(&self, folder: &'a Folder) -> Result<Handle<'a>, Error> {
        let open = || folder.root.open_to_write(&self.path);
        folder
            .handles
            .get(Key::Parts, true, open)?
            .ok_or_else(|| Error::Missing(self.full_path(folder)))
    }

    /// True if the side file is there, as far as is known, and is ours.
    pub(super) fn is_in_use(&self) -> bool {
        self.lock().state == State::Ours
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
        match table.state {
            State::Foreign => return Err(Error::NotOurs(self.full_path(folder))),
            State::Ours => {
                let handle = self.writing(folder)?;
                write_all_at(&handle, &[1], (FIXED + file) as u64)
                    .map_err(|error| self.error(folder, error))?;
            }
            State::Absent => {
                let mut start = self.start.clone();
                start.resize(FIXED + table.parked.len(), 0);
                start[FIXED + file] = 1;
                let create = || folder.root.open_or_create(&self.path).map(Some);
                let handle = folder.handles.get(Key::Parts, true, create)?;
                if let Some(handle) = handle {
                    write_all_at(&handle, &start, 0).map_err(|error| self.error(folder, error))?;
                }
                table.state = State::Ours;
            }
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
        let start = {
            let mut table = self.lock();
            let slot = match table.slots.get(&piece) {
                Some(slot) => *slot,
                None => {
                    let reused = table.free.last().copied();
                    let slot = reused.unwrap_or(table.slot_count);
                    if reused.is_none() {
                        // All of it at once, so that a read never meets the
                        // end of the file.
                        let end = self.slot_start(&table, slot) + self.slot_length;
                        self.writing(folder)?
                            .set_len(end)
                            .map_err(|error| self.error(folder, error))?;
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
            self.slot_start(&table, slot) + SLOT_HEAD
        };
        let handle = self.writing(folder)?;
        write_all_at(&handle, data, start + at).map_err(|error| self.error(folder, error))
    }

    /// Writes which piece a slot has: the piece plus 1, or 0.
    fn write_head(
        &self,
        folder: &Folder,
        table: &Table,
        slot: u32,
        head: u32,
    ) -> Result<(), Error> {
        let handle = self.writing(folder)?;
        write_all_at(&handle, &head.to_be_bytes(), self.slot_start(table, slot))
            .map_err(|error| self.error(folder, error))
    }

    /// Reads bytes of a parked file. False if they are not here.
    pub(super) fn read(
        &self,
        folder: &Folder,
        piece: u32,
        at: u64,
        buffer: &mut [u8],
    ) -> Result<bool, Error> {
        let start = {
            let table = self.lock();
            let Some(slot) = table.slots.get(&piece) else {
                return Ok(false);
            };
            self.slot_start(&table, *slot) + SLOT_HEAD
        };
        let Some(handle) = self.reading(folder)? else {
            return Ok(false);
        };
        read_all_at(&handle, buffer, start + at).map_err(|error| self.error(folder, error))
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
                        return Err(Error::Missing(self.full_path(folder)));
                    }
                    take(&span, span.range.start + done, part)?;
                    done += count as u64;
                }
            }
        }

        let mut table = self.lock();
        let mut parked = table.parked.clone();
        for file in files {
            parked[*file] = false;
        }
        if table.state != State::Ours {
            table.parked = parked;
            return Ok(());
        }
        if !parked.contains(&true) {
            folder.handles.forget(Key::Parts);
            folder.root.remove(&self.path)?;
            table.state = State::Absent;
            table.parked = parked;
            table.slots.clear();
            table.free.clear();
            table.slot_count = 0;
            return Ok(());
        }
        let bytes: Vec<u8> = parked.iter().map(|parked| u8::from(*parked)).collect();
        {
            let handle = self.writing(folder)?;
            write_all_at(&handle, &bytes, FIXED as u64)
                .map_err(|error| self.error(folder, error))?;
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

impl Table {
    /// True if a piece has bytes of a file that is parked.
    fn holds(&self, layout: &Layout, piece: u32) -> bool {
        layout
            .spans(piece, 0..u64::MAX)
            .any(|span| !span.is_empty() && self.parked[span.file])
    }
}
