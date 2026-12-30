//! Where the bytes of a piece are in the files. Numbers only, no I/O.

use std::ops::Range;

use super::Error;
use crate::Info;
use crate::peer::Block;

/// How the pieces of a torrent lie across its files.
///
/// The data of a torrent is its files laid end to end, cut into pieces
/// without regard for where a file ends: a piece can hold the end of one
/// file, several small ones and the start of the next.
///
/// ```
/// use allmedia_torrent::Metainfo;
/// use allmedia_torrent::storage::Layout;
///
/// # let bytes = b"d4:infod5:filesld6:lengthi10e4:pathl1:aeed6:lengthi0e4:pathl1:beed\
/// #     6:lengthi22e4:pathl1:ceee4:name1:t12:piece lengthi16e6:pieces40:\
/// #     0123456789012345678901234567890123456789ee";
/// # let torrent = Metainfo::from_bytes(bytes)?;
/// // Files of 10, 0 and 22 bytes in pieces of 16.
/// let layout = Layout::new(torrent.info());
/// let spans: Vec<_> = layout
///     .spans(0, 8..16)
///     .map(|span| (span.file, span.range, span.at))
///     .collect();
/// assert_eq!(spans, [(0, 8..10, 0..2), (1, 0..0, 2..2), (2, 0..6, 2..8)]);
/// # Ok::<(), allmedia_torrent::metainfo::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    files: Vec<Place>,
    piece_length: u64,
    total_length: u64,
    piece_count: u32,
}

/// One file in the data of the torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    offset: u64,
    length: u64,
    padding: bool,
}

impl Place {
    fn end(self) -> u64 {
        // `Info` checked that no file ends past what 64 bits can count.
        self.offset + self.length
    }
}

/// The part of one file that a range of a piece covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// The number of the file.
    pub file: usize,
    /// Which bytes of the file. Empty for a file without bytes.
    pub range: Range<u64>,
    /// Which bytes of the range that was asked about.
    pub at: Range<u64>,
}

impl Span {
    /// True for a file without bytes.
    pub fn is_empty(&self) -> bool {
        self.range.is_empty()
    }
}

impl Layout {
    /// The layout of a torrent.
    pub fn new(info: &Info) -> Self {
        let place = |file: &crate::metainfo::File| Place {
            offset: file.offset(),
            length: file.length(),
            padding: file.is_padding(),
        };
        Self {
            files: info.files().iter().map(place).collect(),
            piece_length: info.piece_length(),
            total_length: info.total_length(),
            // The hashes of more pieces than this are 80 GiB.
            piece_count: u32::try_from(info.piece_count()).unwrap_or(u32::MAX),
        }
    }

    /// How many pieces there are.
    pub fn piece_count(&self) -> u32 {
        self.piece_count
    }

    /// Bytes in a piece; the last one may be shorter. `None` if there is no
    /// such piece.
    pub fn piece_size(&self, piece: u32) -> Option<u64> {
        let start = self.piece_start(piece)?;
        Some(self.piece_length.min(self.total_length - start))
    }

    /// Where a piece starts in the data of the torrent.
    fn piece_start(&self, piece: u32) -> Option<u64> {
        // Less than the total length for every piece there is.
        (piece < self.piece_count).then(|| u64::from(piece) * self.piece_length)
    }

    /// The most bytes a piece has.
    pub(super) fn longest_piece(&self) -> u64 {
        self.piece_length.min(self.total_length)
    }

    /// How many files there are, padding included.
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Bytes in a file. Zero if there is no such file.
    pub fn file_length(&self, file: usize) -> u64 {
        self.files.get(file).map_or(0, |file| file.length)
    }

    /// True if the file has a place on disk: it is there and is not padding.
    pub(super) fn is_real(&self, file: usize) -> bool {
        self.files.get(file).is_some_and(|file| !file.padding)
    }

    /// The pieces that hold bytes of a file. None for a file without bytes.
    pub fn pieces_of(&self, file: usize) -> Range<u32> {
        let Some(file) = self.files.get(file).filter(|file| file.length > 0) else {
            return 0..0;
        };
        let piece = |offset: u64| u32::try_from(offset / self.piece_length).unwrap_or(u32::MAX);
        piece(file.offset)..piece(file.end() - 1).saturating_add(1)
    }

    /// Which parts of which files the bytes `range` of a piece are, in
    /// order.
    ///
    /// What is left out is padding: those bytes are zeros and belong to no
    /// file on disk. A file without bytes is part of the range that has the
    /// byte after it, and at the end of the torrent of the range that ends
    /// there; so cutting a piece into blocks gives each of them to exactly
    /// one block.
    ///
    /// A range is cut off at the end of the piece. There is nothing in a
    /// piece that does not exist.
    pub fn spans(&self, piece: u32, range: Range<u64>) -> impl Iterator<Item = Span> {
        let base = self.piece_start(piece).unwrap_or(0);
        let size = self.piece_size(piece).unwrap_or(0);
        let start = base + range.start.min(size);
        let end = base + range.end.min(size);
        let total = self.total_length;
        // A file that ends where the range starts is over, unless it has no
        // bytes: then it stands right at the start.
        let first = self
            .files
            .partition_point(|file| file.end() < start || (file.end() == start && file.length > 0));
        self.files[first..]
            .iter()
            .enumerate()
            .take_while(move |(_, file)| {
                start < end && (file.offset < end || (file.offset == total && end == total))
            })
            .filter(|(_, file)| !file.padding)
            .map(move |(index, file)| {
                let from = file.offset.max(start);
                let to = file.end().min(end);
                Span {
                    file: first + index,
                    range: from - file.offset..to - file.offset,
                    at: from - start..to - start,
                }
            })
    }

    /// The part of a piece that this file has, as [`spans`](Self::spans) has
    /// it for all of the piece, but without going through the other files.
    /// `None` if it has no byte there, or is padding.
    pub fn span_of(&self, piece: u32, file: usize) -> Option<Span> {
        let start = self.piece_start(piece)?;
        let end = start + self.piece_size(piece)?;
        let place = self.files.get(file).filter(|file| !file.padding)?;
        let (from, to) = (place.offset.max(start), place.end().min(end));
        (from < to).then(|| Span {
            file,
            range: from - place.offset..to - place.offset,
            at: from - start..to - start,
        })
    }

    /// Checks that a block has bytes and that all of them are in its piece.
    pub fn check_block(&self, block: Block) -> Result<(), Error> {
        let piece_size = self
            .piece_size(block.index)
            .ok_or(Error::NoSuchPiece(block.index))?;
        let end = u64::from(block.begin) + u64::from(block.length);
        if block.length == 0 || end > piece_size {
            return Err(Error::OutsidePiece { block, piece_size });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A layout of files of these lengths; `true` is padding.
    fn layout(piece_length: u64, files: &[(u64, bool)]) -> Layout {
        let mut total_length = 0;
        let files = files
            .iter()
            .map(|&(length, padding)| {
                let offset = total_length;
                total_length += length;
                Place {
                    offset,
                    length,
                    padding,
                }
            })
            .collect();
        Layout {
            files,
            piece_length,
            total_length,
            piece_count: total_length.div_ceil(piece_length) as u32,
        }
    }

    fn spans(layout: &Layout, piece: u32, range: Range<u64>) -> Vec<(usize, Range<u64>, u64)> {
        layout
            .spans(piece, range)
            .inspect(|span| {
                assert_eq!(
                    span.at.end - span.at.start,
                    span.range.end - span.range.start
                );
            })
            .map(|span| (span.file, span.range, span.at.start))
            .collect()
    }

    #[test]
    fn a_piece_across_files() {
        let layout = layout(10, &[(4, false), (3, false), (20, false)]);
        assert_eq!(layout.piece_count(), 3);
        assert_eq!(layout.piece_size(1), Some(10));
        assert_eq!(layout.piece_size(2), Some(7));
        assert_eq!(layout.piece_size(3), None);
        assert_eq!(
            spans(&layout, 0, 0..10),
            [(0, 0..4, 0), (1, 0..3, 4), (2, 0..3, 7)]
        );
        assert_eq!(spans(&layout, 0, 4..7), [(1, 0..3, 0)]);
        assert_eq!(spans(&layout, 0, 5..8), [(1, 1..3, 0), (2, 0..1, 2)]);
        assert_eq!(spans(&layout, 1, 0..10), [(2, 3..13, 0)]);
        assert_eq!(spans(&layout, 2, 2..7), [(2, 15..20, 0)]);
    }

    #[test]
    fn padding_is_left_out() {
        let layout = layout(
            8,
            &[(5, false), (3, true), (8, false), (2, false), (6, true)],
        );
        assert_eq!(spans(&layout, 0, 0..8), [(0, 0..5, 0)]);
        assert_eq!(spans(&layout, 0, 5..8), []);
        assert_eq!(spans(&layout, 1, 0..8), [(2, 0..8, 0)]);
        assert_eq!(spans(&layout, 2, 0..8), [(3, 0..2, 0)]);
        assert!(layout.is_real(0) && !layout.is_real(1) && !layout.is_real(5));
    }

    #[test]
    fn a_file_without_bytes_is_in_exactly_one_block() {
        let layout = layout(
            4,
            &[
                (0, false),
                (4, false),
                (0, false),
                (0, false),
                (3, false),
                (0, false),
            ],
        );
        assert_eq!(spans(&layout, 0, 0..2), [(0, 0..0, 0), (1, 0..2, 0)]);
        assert_eq!(spans(&layout, 0, 2..4), [(1, 2..4, 0)]);
        assert_eq!(
            spans(&layout, 1, 0..2),
            [(2, 0..0, 0), (3, 0..0, 0), (4, 0..2, 0)]
        );
        assert_eq!(spans(&layout, 1, 2..3), [(4, 2..3, 0), (5, 0..0, 1)]);
    }

    #[test]
    fn what_is_not_there_has_no_spans() {
        let layout = layout(4, &[(6, false)]);
        assert_eq!(spans(&layout, 2, 0..4), []);
        assert_eq!(spans(&layout, 0, 2..2), []);
        assert_eq!(spans(&layout, 1, 2..9), []);
        assert_eq!(spans(&layout, 1, 1..9), [(0, 5..6, 0)]);
        assert_eq!(spans(&layout, 1, u64::MAX - 1..u64::MAX), []);
    }

    #[test]
    fn the_pieces_of_a_file() {
        let layout = layout(4, &[(4, false), (0, false), (1, false), (7, false)]);
        assert_eq!(layout.pieces_of(0), 0..1);
        assert!(layout.pieces_of(1).is_empty());
        assert_eq!(layout.pieces_of(2), 1..2);
        assert_eq!(layout.pieces_of(3), 1..3);
        assert!(layout.pieces_of(4).is_empty());
    }

    #[test]
    fn the_part_of_one_file_is_the_same_as_among_all() {
        let files = [(5, false), (3, true), (0, false), (8, false), (20, false)];
        let layout = layout(8, &files);
        for piece in 0..=layout.piece_count() {
            for file in 0..=files.len() {
                let mut all = layout.spans(piece, 0..u64::MAX);
                let among_all = all.find(|span| span.file == file && !span.is_empty());
                assert_eq!(layout.span_of(piece, file), among_all, "{piece} {file}");
            }
        }
    }

    #[test]
    fn a_block_must_lie_in_its_piece() {
        let layout = layout(8, &[(12, false)]);
        let check = |index, begin, length| {
            layout.check_block(Block {
                index,
                begin,
                length,
            })
        };
        assert!(check(0, 0, 8).is_ok());
        assert!(check(1, 3, 1).is_ok());
        assert!(matches!(
            check(0, 1, 8),
            Err(Error::OutsidePiece { piece_size: 8, .. })
        ));
        assert!(matches!(
            check(1, 0, 5),
            Err(Error::OutsidePiece { piece_size: 4, .. })
        ));
        assert!(matches!(check(0, 0, 0), Err(Error::OutsidePiece { .. })));
        assert!(matches!(
            check(0, u32::MAX, u32::MAX),
            Err(Error::OutsidePiece { .. })
        ));
        assert!(matches!(check(2, 0, 1), Err(Error::NoSuchPiece(2))));
    }
}
