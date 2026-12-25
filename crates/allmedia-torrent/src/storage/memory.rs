//! Pieces in memory.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{PoisonError, RwLock};

use super::pieces::{At, Files, Pieces};
use super::{CheckProgress, Error, Layout, Selection, Storage};
use crate::Info;
use crate::peer::{Bitfield, Block};

/// The files are kept in parts of this size.
const PART: usize = 16 * 1024;

/// Keeps the files of a torrent in memory: for tests, and for a torrent so
/// small that a folder is not worth it.
///
/// It takes memory for what was written, in parts of 16 KiB, and not for
/// what the torrent says it will be.
///
/// ```
/// use allmedia_torrent::peer::Block;
/// use allmedia_torrent::storage::{MemoryStorage, Selection, Storage};
/// # use allmedia_torrent::{InfoHash, bencode::Item};
/// # let mut hash = InfoHash::of(b"hello").as_bytes().to_vec();
/// # let info = Item::dict([
/// #     ("name", Item::from("a.txt")), ("length", Item::from(5)),
/// #     ("piece length", Item::from(16_384)), ("pieces", Item::from(hash)),
/// # ]).encode();
/// # let info = allmedia_torrent::Info::from_bytes(&info)?;
///
/// // A torrent of one file that says "hello".
/// let storage = MemoryStorage::new(&info, Selection::all())?;
/// let block = |begin, length| Block { index: 0, begin, length };
/// storage.write_block(block(2, 3), b"llo")?;
/// assert!(!storage.verify(0)?);
/// storage.write_block(block(0, 2), b"he")?;
/// assert!(storage.verify(0)?);
/// assert_eq!(storage.read_block(block(1, 4))?, b"ello");
/// assert_eq!(storage.file(0)?, b"hello");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct MemoryStorage {
    pieces: Pieces,
    files: Memory,
}

#[derive(Debug)]
struct Memory {
    selection: RwLock<Selection>,
    /// By file and by how many parts come before it in the file.
    parts: RwLock<HashMap<(usize, u64), Box<Part>>>,
}

#[derive(Debug)]
struct Part {
    data: [u8; PART],
    /// How many bytes from the start on may have been written.
    length: usize,
}

impl MemoryStorage {
    /// An empty storage for a torrent.
    pub fn new(info: &Info, selection: Selection) -> Result<Self, Error> {
        Ok(Self {
            pieces: Pieces::new(info)?,
            files: Memory {
                selection: RwLock::new(selection),
                parts: RwLock::default(),
            },
        })
    }

    /// The content of a file, once all its pieces are there. Of a number
    /// that is no file, and of padding, it is empty.
    pub fn file(&self, file: usize) -> Result<Vec<u8>, Error> {
        let layout = self.pieces.layout();
        let have = self.pieces.have();
        let mut content = Vec::new();
        if !layout.is_real(file) {
            return Ok(content);
        }
        for piece in layout.pieces_of(file) {
            if !have.get(piece) {
                return Err(Error::NotVerified(piece));
            }
            let spans = layout.spans(piece, 0..u64::MAX);
            for span in spans.filter(|span| span.file == file) {
                let start = content.len();
                content.resize(start + (span.range.end - span.range.start) as usize, 0);
                self.files
                    .copy(file, span.range.start, &mut content[start..]);
            }
        }
        Ok(content)
    }
}

impl Storage for MemoryStorage {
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
        *self
            .files
            .selection
            .write()
            .unwrap_or_else(PoisonError::into_inner) = selection;
        Ok(())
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
        let known = Bitfield::none(self.layout().piece_count());
        self.pieces.check(&self.files, &known, progress, cancel)
    }
}

/// Cuts `length` bytes from `offset` on at the borders of the parts: the
/// number of the part, where in it, and how many bytes.
fn cut(offset: u64, length: usize) -> impl Iterator<Item = (u64, usize, usize)> {
    let mut done = 0;
    std::iter::from_fn(move || {
        let at = offset + done as u64;
        let within = (at % PART as u64) as usize;
        let count = (PART - within).min(length - done);
        done += count;
        (count > 0).then_some((at / PART as u64, within, count))
    })
}

impl Files for Memory {
    fn is_selected(&self, file: usize) -> bool {
        self.selection
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_selected(file)
    }

    fn write(&self, at: At, mut data: &[u8]) -> Result<(), Error> {
        let mut parts = self.parts.write().unwrap_or_else(PoisonError::into_inner);
        for (number, within, count) in cut(at.offset, data.len()) {
            let part = parts.entry((at.file, number)).or_insert_with(|| {
                Box::new(Part {
                    data: [0; PART],
                    length: 0,
                })
            });
            let (now, rest) = data.split_at(count);
            part.data[within..within + count].copy_from_slice(now);
            part.length = part.length.max(within + count);
            data = rest;
        }
        Ok(())
    }

    fn read(&self, at: At, buffer: &mut [u8]) -> Result<bool, Error> {
        Ok(self.copy(at.file, at.offset, buffer))
    }

    fn has(&self, at: At, length: u64) -> Result<bool, Error> {
        let parts = self.parts.read().unwrap_or_else(PoisonError::into_inner);
        // A piece has at most 4 GiB, and `length` is a part of one.
        Ok(
            cut(at.offset, length as usize).all(|(number, within, count)| {
                parts
                    .get(&(at.file, number))
                    .is_some_and(|part| within + count <= part.length)
            }),
        )
    }

    fn missing(&self, at: At) -> Error {
        // Does not happen: nothing takes bytes out of the memory again.
        Error::NotVerified(at.piece)
    }
}

impl Memory {
    /// Fills `buffer` from byte `offset` of a file on. False if not all of
    /// it was written.
    fn copy(&self, file: usize, offset: u64, mut buffer: &mut [u8]) -> bool {
        let parts = self.parts.read().unwrap_or_else(PoisonError::into_inner);
        for (number, within, count) in cut(offset, buffer.len()) {
            let part = parts.get(&(file, number));
            let Some(part) = part.filter(|part| within + count <= part.length) else {
                return false;
            };
            let (now, rest) = buffer.split_at_mut(count);
            now.copy_from_slice(&part.data[within..within + count]);
            buffer = rest;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_cut_at_the_borders_of_the_parts() {
        let cuts = |offset, length| cut(offset, length).collect::<Vec<_>>();
        assert_eq!(cuts(0, 0), []);
        assert_eq!(cuts(5, 10), [(0, 5, 10)]);
        assert_eq!(cuts(0, PART), [(0, 0, PART)]);
        assert_eq!(
            cuts(PART as u64 - 1, PART + 2),
            [(0, PART - 1, 1), (1, 0, PART), (2, 0, 1)]
        );
    }
}
