//! Blocks in a row, and the bytes of files they consist of.

use std::collections::VecDeque;
use std::ops::Range;

use crate::Info;
use crate::peer::Block;

/// A range of a file, for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// Which file of the torrent.
    pub file: usize,
    /// Which bytes of it. Never empty.
    pub range: Range<u64>,
    /// How long the whole file is.
    pub length: u64,
}

/// Bytes of the torrent that are in one file.
#[derive(Debug)]
struct Stretch {
    part: Part,
    is_padding: bool,
}

/// Blocks that follow each other without a gap, on their way from a web seed.
///
/// Ask for the [`part`](Self::part), [`push`](Self::push) what comes of it,
/// [`take`](Self::take) the blocks until there is none, and go on like that.
#[derive(Debug)]
pub struct Run {
    /// The first can have come in part.
    stretches: VecDeque<Stretch>,
    /// Those that are not complete.
    blocks: VecDeque<Block>,
    /// What there is of the first one.
    buffer: Vec<u8>,
}

impl Run {
    /// `None` if there are no blocks, if there is a gap between them, or if
    /// they are not all in the torrent.
    pub fn new(info: &Info, blocks: &[Block]) -> Option<Self> {
        let start = |block: &Block| {
            let piece = u64::from(block.index).checked_mul(info.piece_length())?;
            piece.checked_add(u64::from(block.begin))
        };
        let from = start(blocks.first()?)?;
        let mut to = from;
        for block in blocks {
            if start(block)? != to {
                return None;
            }
            to = to.checked_add(u64::from(block.length))?;
        }
        if to > info.total_length() {
            return None;
        }

        let files = info.files();
        let end = |at: usize| files[at].offset() + files[at].length();
        // Files without a byte are passed over here and below.
        let first = files.partition_point(|file| file.offset() + file.length() <= from);
        let stretches = (first..files.len())
            .take_while(|at| files[*at].offset() < to)
            .filter(|at| files[*at].length() > 0)
            .map(|at| Stretch {
                part: Part {
                    file: at,
                    range: files[at].offset().max(from) - files[at].offset()
                        ..end(at).min(to) - files[at].offset(),
                    length: files[at].length(),
                },
                is_padding: files[at].is_padding(),
            });
        Some(Self {
            stretches: stretches.collect(),
            blocks: blocks.iter().copied().collect(),
            buffer: Vec::new(),
        })
    }

    /// What to ask for next, or what is still to come of it. `None` at the
    /// end, and as long as there is a block to [`take`](Self::take).
    pub fn part(&self) -> Option<Part> {
        let next = self.stretches.front()?;
        (!next.is_padding).then(|| next.part.clone())
    }

    /// Takes the next bytes of the [`part`](Self::part). Returns how many of
    /// them belong to it; what is beyond is not looked at.
    pub fn push(&mut self, bytes: &[u8]) -> usize {
        let Some(next) = self.stretches.front_mut().filter(|next| !next.is_padding) else {
            return 0;
        };
        let range = &mut next.part.range;
        let left = usize::try_from(range.end - range.start).unwrap_or(usize::MAX);
        let taken = left.min(bytes.len());
        self.buffer.extend_from_slice(&bytes[..taken]);
        range.start += taken as u64;
        if range.is_empty() {
            self.stretches.pop_front();
        }
        taken
    }

    /// The next block that is complete.
    pub fn take(&mut self) -> Option<(Block, Vec<u8>)> {
        let block = *self.blocks.front()?;
        let length = block.length as usize;
        while self.buffer.len() < length
            && let Some(next) = self.stretches.front_mut().filter(|next| next.is_padding)
        {
            let range = &mut next.part.range;
            let left = usize::try_from(range.end - range.start).unwrap_or(usize::MAX);
            let zeros = left.min(length - self.buffer.len());
            self.buffer.resize(self.buffer.len() + zeros, 0);
            range.start += zeros as u64;
            if range.is_empty() {
                self.stretches.pop_front();
            }
        }
        if self.buffer.len() < length {
            return None;
        }
        self.blocks.pop_front();
        let rest = self.buffer.split_off(length);
        Some((block, std::mem::replace(&mut self.buffer, rest)))
    }

    /// The blocks that have a byte in what is still to come of the
    /// [`part`](Self::part). If none of them is wanted any more, nor is it.
    pub fn blocks_of_part(&self) -> impl Iterator<Item = Block> {
        let part = self
            .part()
            .map_or(0, |part| part.range.end - part.range.start);
        let end = self.buffer.len() as u64 + part;
        let mut start = 0;
        self.blocks.iter().copied().take_while(move |block| {
            let is_part = part > 0 && start < end;
            start += u64::from(block.length);
            is_part
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::Item;
    use crate::peer::BLOCK_SIZE;

    const BLOCK: u64 = BLOCK_SIZE as u64;

    /// Files with these lengths; those with a `true` are padding. Pieces have
    /// two blocks.
    fn info(files: &[(u64, bool)]) -> Info {
        let total: u64 = files.iter().map(|(length, _)| length).sum();
        let file = |(at, (length, is_padding)): (usize, &(u64, bool))| {
            let mut dict = vec![
                ("length", Item::from(*length as i64)),
                ("path", Item::list([Item::from(format!("{at}"))])),
            ];
            if *is_padding {
                dict.push(("attr", Item::from("p")));
            }
            Item::dict(dict)
        };
        let hashes = vec![0; total.div_ceil(2 * BLOCK) as usize * 20];
        let dict = Item::dict([
            ("files", Item::list(files.iter().enumerate().map(file))),
            ("name", Item::from("test")),
            ("piece length", Item::from(2 * BLOCK as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        Info::from_bytes(&dict.encode()).expect("a torrent")
    }

    /// All blocks from piece `from` up to piece `to`.
    fn blocks(info: &Info, pieces: Range<u32>) -> Vec<Block> {
        let blocks = pieces.flat_map(|index| {
            let size = info.piece_size(index as usize).expect("a piece") as u32;
            (0..size)
                .step_by(BLOCK_SIZE as usize)
                .map(move |begin| Block {
                    index,
                    begin,
                    length: (size - begin).min(BLOCK_SIZE),
                })
        });
        blocks.collect()
    }

    /// The byte at a place of the torrent, if it is not padding.
    fn byte(at: u64) -> u8 {
        (at % 251) as u8 + 1
    }

    /// Plays a server that sends `step` bytes at a time. Returns what was
    /// asked for, and checks every block.
    fn load(info: &Info, wanted: &[Block], step: usize) -> Vec<(usize, Range<u64>)> {
        let mut run = Run::new(info, wanted).expect("a run");
        let (mut asked, mut done) = (Vec::new(), Vec::new());
        let mut take = |run: &mut Run| {
            while let Some((block, data)) = run.take() {
                let start = u64::from(block.index) * info.piece_length() + u64::from(block.begin);
                assert_eq!(data.len(), block.length as usize);
                for (at, found) in (start..).zip(&data) {
                    let mut files = info.files().iter();
                    let file = files.find(|file| at < file.offset() + file.length());
                    let is_padding = file.expect("a file").is_padding();
                    assert_eq!(*found, if is_padding { 0 } else { byte(at) }, "{at}");
                }
                done.push(block);
            }
        };
        take(&mut run);
        while let Some(part) = run.part() {
            let file = &info.files()[part.file];
            assert_eq!(part.length, file.length());
            assert!(part.range.start < part.range.end && part.range.end <= file.length());
            let body: Vec<u8> = part
                .range
                .clone()
                .map(|at| byte(file.offset() + at))
                .collect();
            for bytes in body.chunks(step) {
                assert!(run.blocks_of_part().count() > 0);
                assert_eq!(run.push(bytes), bytes.len());
                take(&mut run);
            }
            asked.push((part.file, part.range));
        }
        assert_eq!(done, wanted);
        assert_eq!(run.blocks_of_part().count(), 0);
        asked
    }

    #[test]
    fn a_run_within_one_file_is_one_part() {
        let info = info(&[(10 * BLOCK - 7, false)]);
        for step in [1000, BLOCK as usize, usize::MAX] {
            assert_eq!(
                load(&info, &blocks(&info, 1..3), step),
                [(0, 2 * BLOCK..6 * BLOCK)]
            );
            // The last piece is short.
            let last = 8 * BLOCK..10 * BLOCK - 7;
            assert_eq!(load(&info, &blocks(&info, 4..5), step), [(0, last)]);
        }
        // From the middle of a piece on.
        let some = &blocks(&info, 0..2)[1..3];
        assert_eq!(load(&info, some, 5000), [(0, BLOCK..3 * BLOCK)]);
    }

    #[test]
    fn files_are_asked_for_one_by_one_without_empty_ones() {
        let info = info(&[
            (0, false),
            (100, false),
            (0, false),
            (2 * BLOCK, false),
            (9, false),
            (0, false),
        ]);
        let all = load(&info, &blocks(&info, 0..2), 777);
        assert_eq!(all, [(1, 0..100), (3, 0..2 * BLOCK), (4, 0..9)]);
        // The first piece needs the start of a file, and no more of it.
        let first = load(&info, &blocks(&info, 0..1), 777);
        assert_eq!(first, [(1, 0..100), (3, 0..2 * BLOCK - 100)]);
        let second = load(&info, &blocks(&info, 1..2), 777);
        assert_eq!(second, [(3, 2 * BLOCK - 100..2 * BLOCK), (4, 0..9)]);
    }

    #[test]
    fn padding_is_never_asked_for() {
        let info = info(&[
            (100, false),
            (2 * BLOCK - 100, true),
            (50, false),
            (4 * BLOCK - 50, true),
            (5, false),
        ]);
        let all = load(&info, &blocks(&info, 0..4), 13);
        assert_eq!(all, [(0, 0..100), (2, 0..50), (4, 0..5)]);
        // A piece of nothing else needs no request at all.
        assert_eq!(load(&info, &blocks(&info, 2..3), 13), []);
    }

    #[test]
    fn what_is_beyond_the_part_is_not_taken() {
        let info = info(&[(100, false), (100, false)]);
        let mut run = Run::new(&info, &blocks(&info, 0..1)).expect("a run");
        assert_eq!(run.push(&[1; 150]), 100);
        assert_eq!(run.take(), None);
        assert_eq!(run.part().expect("a part").file, 1);
    }

    #[test]
    fn the_blocks_of_a_part_are_those_it_has_a_byte_of() {
        let info = info(&[(BLOCK + 10, false), (3 * BLOCK - 10, false)]);
        let all = blocks(&info, 0..2);
        let mut run = Run::new(&info, &all).expect("a run");
        assert_eq!(run.blocks_of_part().collect::<Vec<_>>(), all[..2]);
        run.push(&vec![1; BLOCK as usize]);
        run.take().expect("a block");
        assert_eq!(run.blocks_of_part().collect::<Vec<_>>(), all[1..2]);
        run.push(&[1; 10]);
        assert_eq!(run.blocks_of_part().collect::<Vec<_>>(), all[1..]);
    }

    #[test]
    fn blocks_with_a_gap_are_no_run() {
        let info = info(&[(8 * BLOCK, false)]);
        let all = blocks(&info, 0..4);
        assert!(Run::new(&info, &[]).is_none());
        assert!(Run::new(&info, &[all[0], all[2]]).is_none());
        assert!(Run::new(&info, &[all[1], all[0]]).is_none());
        let beyond = Block {
            index: 4,
            begin: 0,
            length: 1,
        };
        assert!(Run::new(&info, &[beyond]).is_none());
        let far = Block {
            index: u32::MAX,
            ..beyond
        };
        assert!(Run::new(&info, &[far]).is_none());
    }
}
