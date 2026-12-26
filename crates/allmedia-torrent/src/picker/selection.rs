//! Which pieces the chosen files need.

use std::ops::RangeInclusive;

use crate::Info;

/// How much a file, or a piece of it, is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Priority {
    /// Not at all: no block of it is asked for.
    Skip,
    /// After everything else.
    Low,
    /// The usual.
    #[default]
    Normal,
    /// Before everything else.
    High,
}

/// Where the files of a torrent lie among its pieces.
#[derive(Debug)]
pub(super) struct Files {
    /// The pieces each file has a part in. `None` for a file that needs
    /// none: it is empty, or padding, which is zeros and not written.
    spans: Vec<Option<RangeInclusive<u32>>>,
    pieces: u32,
}

impl Files {
    /// `pieces` is the number of pieces of `info`.
    pub(super) fn new(info: &Info, pieces: u32) -> Self {
        let spans = info.files().iter().map(|file| {
            let last_byte = file.length().checked_sub(1)?;
            if file.is_padding() {
                return None;
            }
            // Below the number of pieces, which is a u32.
            let piece_at = |byte: u64| (byte / info.piece_length()) as u32;
            Some(piece_at(file.offset())..=piece_at(file.offset() + last_byte))
        });
        Self {
            spans: spans.collect(),
            pieces,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.spans.len()
    }

    /// The priority of every piece: the highest of the files that have a
    /// part in it.
    pub(super) fn priorities(&self, files: &[Priority]) -> Vec<Priority> {
        let mut pieces = vec![Priority::Skip; self.pieces as usize];
        for (span, priority) in self.wanted(files) {
            for piece in &mut pieces[*span.start() as usize..=*span.end() as usize] {
                *piece = (*piece).max(priority);
            }
        }
        pieces
    }

    /// The first and the last piece of every wanted file.
    pub(super) fn ends(&self, files: &[Priority]) -> impl Iterator<Item = u32> {
        self.wanted(files)
            .flat_map(|(span, _)| [*span.start(), *span.end()])
    }

    fn wanted(&self, files: &[Priority]) -> impl Iterator<Item = (&RangeInclusive<u32>, Priority)> {
        self.spans
            .iter()
            .zip(files)
            .filter(|(_, priority)| **priority != Priority::Skip)
            .filter_map(|(span, priority)| Some((span.as_ref()?, *priority)))
    }
}
