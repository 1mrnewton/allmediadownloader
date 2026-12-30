//! What every storage does the same way, wherever it keeps the bytes: the
//! rules for blocks, the hashes, and which pieces are there.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};

use super::{CheckProgress, Error, Layout, Span};
use crate::peer::{Bitfield, Block};
use crate::{Info, InfoHash};

/// The most that is read into memory at a time to check a piece.
const CHUNK: usize = 256 * 1024;

/// How many locks the pieces share.
const LOCKS: usize = 64;

/// A place in a file that lies in a piece, and so a place in that piece too.
#[derive(Debug, Clone, Copy)]
pub(super) struct At {
    pub(super) file: usize,
    /// Where in the file.
    pub(super) offset: u64,
    pub(super) piece: u32,
    /// Where in the piece.
    pub(super) in_piece: u64,
}

impl At {
    /// The start of a span, where `begin` is the place in the piece at which
    /// the range starts that the span is a part of.
    fn start_of(span: &Span, piece: u32, begin: u64) -> Self {
        Self {
            file: span.file,
            offset: span.range.start,
            piece,
            in_piece: begin + span.at.start,
        }
    }
}

/// Where a storage keeps the bytes of the files. What is written or read
/// from a place on never goes past the end of its piece or its file.
pub(super) trait Files {
    /// True if the file is wanted.
    fn is_selected(&self, file: usize) -> bool;

    /// Writes `data` from a place on. Without data it is about a file
    /// without bytes, which then only has to come into being.
    fn write(&self, at: At, data: &[u8]) -> Result<(), Error>;

    /// Fills `buffer` from a place on. False if not all of it is there.
    fn read(&self, at: At, buffer: &mut [u8]) -> Result<bool, Error>;

    /// True if there is something to read for `length` bytes from a place
    /// on. It need not be what belongs there.
    fn has(&self, at: At, length: u64) -> Result<bool, Error>;

    /// The error for bytes that were at a place and are not any more.
    fn missing(&self, at: At) -> Error;
}

/// The pieces of one torrent.
#[derive(Debug)]
pub(super) struct Pieces {
    layout: Layout,
    hashes: Vec<[u8; InfoHash::LEN]>,
    found: Mutex<Found>,
    /// Several blocks of a piece may be written at once, but none while the
    /// piece is checked: what was hashed must be what is there afterwards.
    locks: [RwLock<()>; LOCKS],
}

/// What is known about the pieces.
#[derive(Debug, Clone)]
pub(super) struct Found {
    /// By piece: it is there and was checked.
    have: Vec<bool>,
    /// By piece: somebody looked for it to the end, and nothing was written
    /// to it since. If it is not in `have` it is not there then, or wrong.
    looked: Vec<bool>,
}

impl Found {
    /// Nothing is known about any piece.
    pub(super) fn nothing(pieces: u32) -> Self {
        Self {
            have: vec![false; pieces as usize],
            looked: vec![false; pieces as usize],
        }
    }

    /// The pieces that are there and were checked.
    pub(super) fn have(&self) -> Bitfield {
        bitfield(&self.have)
    }

    /// The pieces somebody looked for.
    pub(super) fn known(&self) -> Bitfield {
        bitfield(&self.looked)
    }

    /// True if a piece is there and was checked.
    fn has(&self, piece: u32) -> bool {
        self.have.get(piece as usize).is_some_and(|have| *have)
    }

    /// Notes what a look at a piece has found.
    pub(super) fn mark(&mut self, piece: u32, is_there: bool) {
        self.looked[piece as usize] = true;
        self.have[piece as usize] = is_there;
    }

    /// Notes that a piece has to be looked for again to be sure of it.
    fn doubt(&mut self, piece: u32) {
        self.looked[piece as usize] = false;
    }
}

/// The pieces for which `pieces` is true. There are never more than a `u32`
/// counts.
fn bitfield(pieces: &[bool]) -> Bitfield {
    let mut set = Bitfield::none(pieces.len() as u32);
    for (piece, _) in (0..).zip(pieces).filter(|(_, is_in)| **is_in) {
        set.set(piece);
    }
    set
}

impl Pieces {
    pub(super) fn new(info: &Info) -> Result<Self, Error> {
        let layout = Layout::new(info);
        if layout.longest_piece() > u64::from(u32::MAX) {
            return Err(Error::PieceTooLong(layout.longest_piece()));
        }
        Ok(Self {
            found: Mutex::new(Found::nothing(layout.piece_count())),
            layout,
            hashes: info.pieces().to_vec(),
            locks: [const { RwLock::new(()) }; LOCKS],
        })
    }

    pub(super) fn layout(&self) -> &Layout {
        &self.layout
    }

    fn lock_found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn have(&self) -> Bitfield {
        self.lock_found().have()
    }

    /// True if all of these are there.
    pub(super) fn has_all(&self, mut pieces: Range<u32>) -> bool {
        let found = self.lock_found();
        pieces.all(|piece| found.has(piece))
    }

    pub(super) fn found(&self) -> Found {
        self.lock_found().clone()
    }

    pub(super) fn replace_found(&self, found: Found) {
        *self.lock_found() = found;
    }

    fn lock_of(&self, piece: u32) -> &RwLock<()> {
        &self.locks[piece as usize % LOCKS]
    }

    /// True if a piece has bytes of a file that is wanted. A piece of
    /// nothing but padding counts as well, or a torrent that has one would
    /// never be complete.
    fn is_wanted(&self, files: &dyn Files, piece: u32) -> bool {
        let mut only_padding = true;
        for span in self.layout.spans(piece, 0..u64::MAX) {
            if !span.is_empty() {
                if files.is_selected(span.file) {
                    return true;
                }
                only_padding = false;
            }
        }
        only_padding
    }

    pub(super) fn wanted(&self, files: &dyn Files) -> Bitfield {
        let none = Bitfield::none(self.layout.piece_count());
        let (mut wanted, mut has_content) = (none.clone(), none);
        for file in (0..self.layout.file_count()).filter(|file| self.layout.is_real(*file)) {
            for piece in self.layout.pieces_of(file) {
                has_content.set(piece);
                if files.is_selected(file) {
                    wanted.set(piece);
                }
            }
        }
        for piece in has_content.iter_missing() {
            wanted.set(piece);
        }
        wanted
    }

    pub(super) fn write_block(
        &self,
        files: &dyn Files,
        block: Block,
        data: &[u8],
    ) -> Result<(), Error> {
        self.layout.check_block(block)?;
        if data.len() as u64 != u64::from(block.length) {
            return Err(Error::WrongLength {
                block,
                actual: data.len(),
            });
        }
        let piece = block.index;
        let _writing = self
            .lock_of(piece)
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if self.lock_found().has(piece) {
            return Err(Error::AlreadyVerified(piece));
        }
        if !self.is_wanted(files, piece) {
            return Err(Error::NotWanted(piece));
        }
        self.lock_found().doubt(piece);
        let begin = u64::from(block.begin);
        for span in self.layout.spans(piece, begin..begin + data.len() as u64) {
            // Both ends are at most the length of `data`.
            let part = &data[span.at.start as usize..span.at.end as usize];
            files.write(At::start_of(&span, piece, begin), part)?;
        }
        Ok(())
    }

    pub(super) fn read_block(&self, files: &dyn Files, block: Block) -> Result<Vec<u8>, Error> {
        self.layout.check_block(block)?;
        let piece = block.index;
        if !self.lock_found().has(piece) {
            return Err(Error::NotVerified(piece));
        }
        // Padding is what no span covers, and stays zero.
        let mut data = vec![0; block.length as usize];
        let begin = u64::from(block.begin);
        let end = begin + u64::from(block.length);
        for span in self.layout.spans(piece, begin..end) {
            let part = &mut data[span.at.start as usize..span.at.end as usize];
            let at = At::start_of(&span, piece, begin);
            if !part.is_empty() && !files.read(at, part)? {
                return Err(files.missing(at));
            }
        }
        Ok(data)
    }

    pub(super) fn verify(&self, files: &dyn Files, piece: u32) -> Result<bool, Error> {
        if piece >= self.layout.piece_count() {
            return Err(Error::NoSuchPiece(piece));
        }
        self.verify_unless(files, piece, &AtomicBool::new(false), || {})
    }

    /// Checks one piece and marks it. `hashing` is called if there is
    /// anything to hash.
    pub(super) fn verify_unless(
        &self,
        files: &dyn Files,
        piece: u32,
        cancel: &AtomicBool,
        hashing: impl FnOnce(),
    ) -> Result<bool, Error> {
        let _checking = self
            .lock_of(piece)
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // Until this is through: it can fail or be called off.
        self.lock_found().doubt(piece);
        let is_good = self.is_there(files, piece)? && {
            hashing();
            self.is_intact(files, piece, cancel)?
        };
        self.lock_found().mark(piece, is_good);
        Ok(is_good)
    }

    /// True if there are bytes for all of the piece, right or wrong.
    fn is_there(&self, files: &dyn Files, piece: u32) -> Result<bool, Error> {
        for span in self.layout.spans(piece, 0..u64::MAX) {
            let length = span.range.end - span.range.start;
            if length > 0 && !files.has(At::start_of(&span, piece, 0), length)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// True if the bytes of the piece have the hash the torrent gives.
    fn is_intact(&self, files: &dyn Files, piece: u32, cancel: &AtomicBool) -> Result<bool, Error> {
        let size = self.layout.piece_size(piece).unwrap_or(0);
        let mut buffer = vec![0; size.min(CHUNK as u64) as usize];
        let mut hash = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
        let mut hashed = 0;
        // Every span, and at the end of the piece one of no file.
        let spans = self.layout.spans(piece, 0..size).map(Some);
        for span in spans.chain([None]) {
            // What lies between two spans is padding.
            let start = span.as_ref().map_or(size, |span| span.at.start);
            if hashed < start {
                buffer.fill(0);
            }
            while hashed < start {
                let length = buffer.len().min((start - hashed) as usize);
                hash.update(&buffer[..length]);
                hashed += length as u64;
                stop_if(cancel)?;
            }
            let Some(span) = span else {
                break;
            };
            let mut at = At::start_of(&span, piece, 0);
            while at.offset < span.range.end {
                let length = buffer.len().min((span.range.end - at.offset) as usize);
                let part = &mut buffer[..length];
                if !files.read(at, part)? {
                    return Ok(false);
                }
                hash.update(part);
                at.offset += length as u64;
                at.in_piece += length as u64;
                hashed = at.in_piece;
                stop_if(cancel)?;
            }
        }
        let expected = self.hashes.get(piece as usize);
        Ok(expected.is_some_and(|expected| hash.finish().as_ref() == expected))
    }

    /// Checks every piece but those in `known`, which are marked right
    /// already. If it does not come to the end, the pieces it has not
    /// reached stay as they were, but count as not looked for.
    pub(super) fn check(
        &self,
        files: &dyn Files,
        known: &Bitfield,
        progress: &mut dyn FnMut(CheckProgress),
        cancel: &AtomicBool,
    ) -> Result<Bitfield, Error> {
        let mut state = CheckProgress {
            done: known.count(),
            total: self.layout.piece_count(),
            hashed: 0,
        };
        {
            let mut found = self.lock_found();
            for piece in known.iter_missing() {
                found.doubt(piece);
            }
        }
        progress(state);
        for piece in known.iter_missing() {
            stop_if(cancel)?;
            self.verify_unless(files, piece, cancel, || state.hashed += 1)?;
            state.done += 1;
            progress(state);
        }
        Ok(self.have())
    }
}

fn stop_if(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_found_can_change_piece_by_piece() {
        let mut found = Found::nothing(11);
        for piece in 0..11 {
            found.mark(piece, piece != 3);
        }
        assert_eq!(found.have().iter_missing().collect::<Vec<_>>(), [3]);
        assert!(found.known().is_all());
        found.mark(9, false);
        found.doubt(10);
        assert_eq!(found.have().iter_missing().collect::<Vec<_>>(), [3, 9]);
        assert_eq!(found.known().iter_missing().collect::<Vec<_>>(), [10]);
        assert!(found.has(10) && !found.has(9) && !found.has(11));
    }
}
