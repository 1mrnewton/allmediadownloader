//! What has happened to the files since a state was saved.

use super::disk::DiskStorage;
use super::saved::Saved;
use super::{Error, Layout, Storage};
use crate::peer::Bitfield;

/// The files as they were when a state was [saved], beside how they were when
/// [`DiskStorage::since`] was called. What happens to them after that is not
/// in it, so it is for one look and not to be kept.
///
/// Files can share a piece, by the thousand. So whoever asks about them says
/// which pieces are right: that way a piece need not be read again for each of
/// its files.
///
/// [saved]: DiskStorage::save_state
#[derive(Debug)]
pub struct Since<'a> {
    storage: &'a DiskStorage,
    then: Saved,
    now: Saved,
    /// The pieces that were known then, whether they were there or not.
    known: Bitfield,
    had: Bitfield,
}

impl<'a> Since<'a> {
    pub(super) fn new(
        storage: &'a DiskStorage,
        then: Saved,
        now: Saved,
        known: Bitfield,
        have: &Bitfield,
    ) -> Self {
        // One that was being written then is not known, whatever it was before.
        let mut had = Bitfield::none(storage.layout().piece_count());
        for piece in have.iter().filter(|piece| known.get(*piece)) {
            had.set(piece);
        }
        Self {
            storage,
            then,
            now,
            known,
            had,
        }
    }

    fn layout(&self) -> &'a Layout {
        self.storage.layout()
    }

    /// The pieces that were there, whatever has become of the files.
    pub fn had(&self) -> &Bitfield {
        &self.had
    }

    /// Whether a file is there and not as it was, or somebody else had changed
    /// it by then.
    pub fn is_changed(&self, file: usize) -> bool {
        self.now.is_there(file) && !self.now.is_same_file(&self.then, file)
    }

    /// Whether a file that has [changed](Self::is_changed) still has what it
    /// had, and nothing else: it is as long as it was, every piece of it that
    /// was there is right, and there was one. Each of the others has come
    /// since, or still has a block without a byte, which no peer had sent.
    ///
    /// It reads the file as far as `is_right` doesn't.
    pub fn still_has<E: From<Error>>(
        &self,
        file: usize,
        mut is_right: impl FnMut(u32) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let length = self.then.files[file].length();
        if length.is_some() && length != self.now.files[file].length() {
            return Ok(false);
        }
        let mut has_any = false;
        for piece in self.layout().pieces_of(file) {
            let was_there = self.had.get(piece);
            has_any |= was_there;
            let is_as_left = !was_there && self.storage.has_gap(piece, file)?;
            if !is_as_left && !is_right(piece)? {
                return Ok(false);
            }
        }
        Ok(has_any)
    }

    /// The files that were left unfinished: each lacks a piece, and is just as
    /// it was then. One that somebody has changed since is not among them, and
    /// neither is one of which nothing is known for sure.
    ///
    /// This is for whoever tidies up after a torrent that is given up.
    pub fn left_in_part<E: From<Error>>(
        &self,
        mut is_right: impl FnMut(u32) -> Result<bool, E>,
    ) -> Result<Vec<usize>, E> {
        let layout = self.layout();
        // The files are in the order of the pieces, so one that several share
        // is asked about by one after the other.
        let mut last = None;
        let mut is_missing = |piece: u32| {
            if let Some((_, is_missing)) = last.filter(|(at, _)| *at == piece) {
                return Ok(is_missing);
            }
            let is_missing = if self.known.get(piece) {
                !self.had.get(piece)
            } else {
                // It was being written, so it says something only if all of it
                // is as it was.
                let mut spans = layout.spans(piece, 0..u64::MAX);
                spans.all(|span| self.now.is_as_it_was(&self.then, span.file)) && !is_right(piece)?
            };
            last = Some((piece, is_missing));
            Ok::<bool, E>(is_missing)
        };
        let mut found = Vec::new();
        for file in 0..layout.file_count() {
            if !self.now.is_same_file(&self.then, file) {
                continue;
            }
            for piece in layout.pieces_of(file) {
                if is_missing(piece)? {
                    found.push(file);
                    break;
                }
            }
        }
        Ok(found)
    }
}
