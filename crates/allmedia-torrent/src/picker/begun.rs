//! The blocks of a piece that is being downloaded.

use std::collections::BTreeSet;
use std::time::Duration;

use super::PeerKey;
use crate::peer::{BLOCK_SIZE, Block};

/// From how many peers a block is asked at the same time at most. More than
/// one only in the endgame.
pub(super) const MOST_ASKED: usize = 3;

/// The peers a block is asked from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Asked([Option<PeerKey>; MOST_ASKED]);

impl Asked {
    pub(super) fn iter(&self) -> impl Iterator<Item = PeerKey> {
        self.0.iter().flatten().copied()
    }

    fn has(&self, peer: PeerKey) -> bool {
        self.0.contains(&Some(peer))
    }

    /// False if there is no room for another peer.
    fn add(&mut self, peer: PeerKey) -> bool {
        let free = self.0.iter_mut().find(|slot| slot.is_none());
        free.is_some_and(|slot| slot.replace(peer).is_none())
    }

    fn remove(&mut self, peer: PeerKey) -> bool {
        let slot = self.0.iter_mut().find(|slot| **slot == Some(peer));
        slot.is_some_and(|slot| slot.take().is_some())
    }

    fn count(&self) -> usize {
        self.iter().count()
    }
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// Nobody is asked for it. Never the case for an [`Asked`] without peers.
    Free,
    Asked(Asked),
    /// It is here, from this peer.
    Arrived(PeerKey),
}

/// A piece of which a block was asked for, until it has been checked.
#[derive(Debug)]
pub(super) struct Begun {
    index: u32,
    size: u32,
    since: Duration,
    /// When the last block arrived, or `since`.
    latest: Duration,
    blocks: Vec<State>,
    /// How many blocks are free.
    free: u32,
    /// How many blocks have not arrived.
    missing: u32,
    /// How many blocks are asked for and could be asked from one more peer.
    extendable: u32,
    /// Every block before this one is not free.
    first_free: usize,
    /// The only peer that may be asked for blocks of the piece, if it is to
    /// come from one peer.
    pub(super) owner: Option<PeerKey>,
}

impl Begun {
    /// Piece `index` of `size` bytes, begun at `now`, with every block free.
    pub(super) fn new(index: u32, size: u32, now: Duration) -> Self {
        let blocks = size.div_ceil(BLOCK_SIZE);
        Self {
            index,
            size,
            since: now,
            latest: now,
            blocks: vec![State::Free; blocks as usize],
            free: blocks,
            missing: blocks,
            extendable: 0,
            first_free: 0,
            owner: None,
        }
    }

    /// Where `block` is in the piece, if the piece is cut that way.
    pub(super) fn place(&self, block: Block) -> Option<usize> {
        let number = (block.begin / BLOCK_SIZE) as usize;
        (number < self.blocks.len() && self.block(number) == block).then_some(number)
    }

    fn block(&self, number: usize) -> Block {
        // Below `size`, because there is such a block.
        let begin = number as u32 * BLOCK_SIZE;
        Block {
            index: self.index,
            begin,
            length: (self.size - begin).min(BLOCK_SIZE),
        }
    }

    pub(super) fn has_free(&self) -> bool {
        self.free > 0
    }

    pub(super) fn is_complete(&self) -> bool {
        self.missing == 0
    }

    pub(super) fn is_extendable(&self) -> bool {
        self.extendable > 0
    }

    /// True if no block is asked for or here.
    pub(super) fn is_untouched(&self) -> bool {
        self.free as usize == self.blocks.len()
    }

    /// True if some block is asked for.
    pub(super) fn is_waiting(&self) -> bool {
        self.missing > self.free
    }

    /// How long the piece has been on its way.
    pub(super) fn age(&self, now: Duration) -> Duration {
        now.saturating_sub(self.since)
    }

    /// For how long nothing of it has arrived.
    pub(super) fn quiet(&self, now: Duration) -> Duration {
        now.saturating_sub(self.latest)
    }

    /// How much longer it will take at least, going by what has arrived so
    /// far.
    pub(super) fn time_left(&self, now: Duration) -> Duration {
        let arrived = self.blocks.len() as u32 - self.missing;
        self.age(now).saturating_mul(self.missing) / arrived.max(1)
    }

    /// Asks `peer` for the first free block.
    pub(super) fn ask_free(&mut self, peer: PeerKey) -> Option<Block> {
        let ahead = &self.blocks[self.first_free..];
        let number = self.first_free + ahead.iter().position(|b| matches!(b, State::Free))?;
        let mut asked = Asked([None; MOST_ASKED]);
        asked.add(peer);
        self.blocks[number] = State::Asked(asked);
        self.first_free = number + 1;
        self.free -= 1;
        self.extendable += 1;
        Some(self.block(number))
    }

    /// The block that is asked from the fewest peers, and from fewer than
    /// `most`, `peer` not being one of them.
    fn least_asked(&self, peer: PeerKey, most: usize) -> Option<usize> {
        let candidates = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(number, state)| {
                let State::Asked(asked) = state else {
                    return None;
                };
                let count = asked.count();
                (count < most && !asked.has(peer)).then_some((count, number))
            });
        candidates.min().map(|(_, number)| number)
    }

    /// True if `peer` can be asked for a block that others are asked for, but
    /// fewer than `most`.
    pub(super) fn can_ask_again(&self, peer: PeerKey, most: usize) -> bool {
        self.extendable > 0 && self.least_asked(peer, most).is_some()
    }

    /// Asks `peer` for a block that others are asked for already, but fewer
    /// than `most`, which is no more than [`MOST_ASKED`].
    pub(super) fn ask_again(&mut self, peer: PeerKey, most: usize) -> Option<Block> {
        let number = self.least_asked(peer, most)?;
        if let State::Asked(asked) = &mut self.blocks[number] {
            asked.add(peer);
            if asked.count() == MOST_ASKED {
                self.extendable -= 1;
            }
        }
        Some(self.block(number))
    }

    /// How many blocks in a row are free, from the first free one on.
    pub(super) fn free_in_a_row(&self) -> usize {
        let is_free = |state: &&State| matches!(state, State::Free);
        let ahead = self.blocks[self.first_free..].iter();
        ahead
            .skip_while(|state| !is_free(state))
            .take_while(is_free)
            .count()
    }

    /// The same as [`ask_again`](Self::ask_again), for up to `how_many` blocks
    /// that follow each other.
    pub(super) fn ask_again_in_a_row(
        &mut self,
        peer: PeerKey,
        most: usize,
        how_many: usize,
    ) -> Vec<Block> {
        let mut blocks = Vec::new();
        let Some(first) = self.least_asked(peer, most) else {
            return blocks;
        };
        for number in first..self.blocks.len() {
            let State::Asked(asked) = &mut self.blocks[number] else {
                break;
            };
            if blocks.len() == how_many || asked.count() >= most || asked.has(peer) {
                break;
            }
            asked.add(peer);
            if asked.count() == MOST_ASKED {
                self.extendable -= 1;
            }
            blocks.push(self.block(number));
        }
        blocks
    }

    /// Takes back that `peer` is asked for block `number`.
    pub(super) fn release(&mut self, number: usize, peer: PeerKey) {
        let Some(State::Asked(asked)) = self.blocks.get_mut(number) else {
            return;
        };
        let before = asked.count();
        if !asked.remove(peer) {
            return;
        }
        if before == MOST_ASKED {
            self.extendable += 1;
        }
        if before == 1 {
            self.blocks[number] = State::Free;
            self.first_free = self.first_free.min(number);
            self.extendable -= 1;
            self.free += 1;
        }
    }

    /// Takes block `number` from `peer`. `None` if it was here already,
    /// otherwise the peers it was asked from.
    pub(super) fn arrive(&mut self, number: usize, peer: PeerKey, now: Duration) -> Option<Asked> {
        let state = self.blocks.get_mut(number)?;
        let asked = match *state {
            State::Arrived(_) => return None,
            State::Free => {
                self.free -= 1;
                Asked([None; MOST_ASKED])
            }
            State::Asked(asked) => {
                self.extendable -= u32::from(asked.count() < MOST_ASKED);
                asked
            }
        };
        *state = State::Arrived(peer);
        self.latest = self.latest.max(now);
        self.missing -= 1;
        Some(asked)
    }

    /// The requests that are open, and who has to answer them.
    pub(super) fn waiting(&self) -> impl Iterator<Item = (PeerKey, Block)> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(number, state)| match state {
                State::Asked(asked) => Some((number, *asked)),
                _ => None,
            })
            .flat_map(|(number, asked)| {
                let block = self.block(number);
                asked.0.into_iter().flatten().map(move |peer| (peer, block))
            })
    }

    /// Who sent the blocks that are here.
    pub(super) fn senders(&self) -> BTreeSet<PeerKey> {
        let senders = self.blocks.iter().filter_map(|state| match state {
            State::Arrived(peer) => Some(*peer),
            _ => None,
        });
        senders.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: PeerKey = PeerKey(1);
    const B: PeerKey = PeerKey(2);
    const C: PeerKey = PeerKey(3);
    const D: PeerKey = PeerKey(4);

    fn block(begin: u32, length: u32) -> Block {
        Block {
            index: 7,
            begin,
            length,
        }
    }

    #[test]
    fn blocks_are_asked_in_order_and_the_last_one_is_short() {
        let mut piece = Begun::new(7, 2 * BLOCK_SIZE + 5, Duration::ZERO);
        assert!(piece.is_untouched());
        assert_eq!(piece.ask_free(A), Some(block(0, BLOCK_SIZE)));
        assert_eq!(piece.ask_free(A), Some(block(BLOCK_SIZE, BLOCK_SIZE)));
        assert_eq!(piece.ask_free(B), Some(block(2 * BLOCK_SIZE, 5)));
        assert_eq!(piece.ask_free(B), None);
        assert!(!piece.is_untouched() && !piece.has_free() && piece.is_waiting());
        assert_eq!(piece.waiting().count(), 3);

        piece.release(1, A);
        assert!(piece.has_free());
        assert_eq!(piece.ask_free(C), Some(block(BLOCK_SIZE, BLOCK_SIZE)));
    }

    #[test]
    fn only_blocks_as_the_piece_is_cut_have_a_place() {
        let piece = Begun::new(7, BLOCK_SIZE + 5, Duration::ZERO);
        assert_eq!(piece.place(block(0, BLOCK_SIZE)), Some(0));
        assert_eq!(piece.place(block(BLOCK_SIZE, 5)), Some(1));
        for wrong in [
            block(0, 5),
            block(5, BLOCK_SIZE),
            block(BLOCK_SIZE, BLOCK_SIZE),
            block(2 * BLOCK_SIZE, 5),
            block(u32::MAX, 5),
        ] {
            assert_eq!(piece.place(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_block_is_asked_again_from_three_peers_at_most() {
        let mut piece = Begun::new(7, 2 * BLOCK_SIZE, Duration::ZERO);
        piece.ask_free(A);
        piece.ask_free(A);
        assert!(!piece.can_ask_again(A, MOST_ASKED) && piece.can_ask_again(B, MOST_ASKED));
        // The second time around it is the block with fewer peers.
        assert_eq!(piece.ask_again(B, MOST_ASKED), Some(block(0, BLOCK_SIZE)));
        assert_eq!(
            piece.ask_again(C, MOST_ASKED),
            Some(block(BLOCK_SIZE, BLOCK_SIZE))
        );
        // Both are asked from two peers now.
        assert!(!piece.can_ask_again(D, 2));
        assert_eq!(piece.ask_again(C, MOST_ASKED), Some(block(0, BLOCK_SIZE)));
        assert_eq!(
            piece.ask_again(D, MOST_ASKED),
            Some(block(BLOCK_SIZE, BLOCK_SIZE))
        );
        assert!(!piece.is_extendable());
        assert_eq!(piece.ask_again(PeerKey(5), MOST_ASKED), None);

        piece.release(0, A);
        assert!(piece.is_extendable() && !piece.has_free());
        assert_eq!(piece.ask_again(D, MOST_ASKED), Some(block(0, BLOCK_SIZE)));
    }

    #[test]
    fn an_arrival_says_who_else_was_asked() {
        let mut piece = Begun::new(7, 2 * BLOCK_SIZE, Duration::ZERO);
        piece.ask_free(A);
        piece.ask_again(B, MOST_ASKED);
        let asked = piece
            .arrive(0, B, Duration::ZERO)
            .map(|asked| asked.iter().collect::<Vec<_>>());
        assert_eq!(asked, Some(vec![A, B]));
        assert!(piece.arrive(0, A, Duration::ZERO).is_none());
        assert!(!piece.is_extendable() && !piece.is_waiting() && !piece.is_complete());
        // Nobody was asked for this one any more.
        assert_eq!(
            piece
                .arrive(1, A, Duration::ZERO)
                .map(|asked| asked.iter().count()),
            Some(0)
        );
        assert!(piece.is_complete() && !piece.has_free());
        assert_eq!(piece.senders(), BTreeSet::from([A, B]));
    }

    #[test]
    fn what_has_arrived_says_how_long_the_rest_takes() {
        let s = Duration::from_secs;
        let mut piece = Begun::new(7, 4 * BLOCK_SIZE, s(100));
        for _ in 0..4 {
            piece.ask_free(A);
        }
        assert_eq!((piece.age(s(110)), piece.quiet(s(110))), (s(10), s(10)));
        // At least one block every ten seconds would have been seen.
        assert_eq!(piece.time_left(s(110)), s(40));
        piece.arrive(0, A, s(110));
        piece.arrive(1, A, s(112));
        assert_eq!(piece.time_left(s(112)), s(12));
        piece.arrive(2, A, s(112));
        assert_eq!(piece.time_left(s(112)), s(4));
        // The last one does not come.
        assert_eq!(piece.quiet(s(130)), s(18));
        assert_eq!(piece.time_left(s(130)), s(10));
        piece.arrive(3, A, s(130));
        assert_eq!(piece.time_left(s(130)), s(0));
        assert_eq!(piece.age(s(0)), s(0));
    }
}
