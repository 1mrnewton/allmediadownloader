//! The pieces that can be asked for, best first, and how each peer walks
//! through them without looking at the same ones again and again.

use std::collections::BTreeSet;

/// How far a piece has come, in the order the picker prefers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    /// Some of its blocks were asked for and others are free.
    Begun,
    /// All of its blocks are free.
    Untouched,
    /// No block is free, but some have not arrived and may still be asked
    /// from one more peer. Only the endgame takes these.
    Asked,
}

/// Where a piece stands in the [`Order`]: the smallest is taken first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub(super) stage: Stage,
    /// 0 for the highest priority.
    pub(super) urgency: u8,
    /// How many peers have it, or what stands in for that number.
    pub(super) rank: u32,
    /// Decides between equals.
    pub(super) tie: u32,
    pub(super) index: u32,
}

impl Key {
    /// The place before every piece in `stage`.
    fn start_of(stage: Stage) -> Self {
        Self {
            stage,
            urgency: 0,
            rank: 0,
            tie: 0,
            index: 0,
        }
    }

    /// True if only the tie-break puts one before the other.
    pub(super) fn ties_with(&self, other: &Self) -> bool {
        (self.stage, self.urgency, self.rank) == (other.stage, other.urgency, other.rank)
    }
}

/// Every piece of which a block can be asked for.
#[derive(Debug, Default)]
pub(super) struct Order {
    keys: BTreeSet<Key>,
    /// Changes when the whole order is made anew.
    edition: u64,
}

impl Order {
    pub(super) fn insert(&mut self, key: Key) {
        self.keys.insert(key);
    }

    pub(super) fn remove(&mut self, key: &Key) {
        self.keys.remove(key);
    }

    /// Puts `keys` in place of all there were. Every [`Walk`] starts over.
    pub(super) fn replace(&mut self, keys: impl Iterator<Item = Key>) {
        self.keys = keys.collect();
        self.edition += 1;
    }

    /// True if a block is free in one of the pieces.
    pub(super) fn has_free(&self) -> bool {
        self.keys
            .first()
            .is_some_and(|key| key.stage < Stage::Asked)
    }

    /// The pieces in `stage`, best first.
    pub(super) fn in_stage(&self, stage: Stage) -> impl Iterator<Item = Key> {
        self.keys
            .range(Key::start_of(stage)..)
            .take_while(move |key| key.stage == stage)
            .copied()
    }
}

/// What a peer can do with a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    /// The peer does not have it.
    Lacks,
    /// The peer has it but cannot be asked for it now.
    NotNow,
    /// The peer can be asked for it.
    Yes,
}

/// How many pieces [`Walk::behind`] holds before the walk goes back for them
/// instead.
const BEHIND_LIMIT: usize = 1024;

/// How far one peer has come through the [`Order`].
///
/// A peer passes over the pieces it does not have. In a young swarm that can
/// be almost all of them, because the rarest pieces come first and most
/// peers have only the common ones. So the walk stays where it is between
/// calls: a piece that was passed over is not looked at again.
///
/// This holds between two calls: every piece in the order that the peer has
/// is at `from` or after it, or in `behind`.
#[derive(Debug)]
pub(super) struct Walk {
    edition: u64,
    from: Key,
    /// Pieces before `from` that the peer has. May name pieces that have
    /// left the order or changed places since.
    behind: BTreeSet<Key>,
    /// The walk leaves out pieces that others have begun.
    alone: bool,
}

impl Walk {
    pub(super) fn new() -> Self {
        Self {
            edition: 0,
            from: Self::start(false),
            behind: BTreeSet::new(),
            alone: false,
        }
    }

    fn start(alone: bool) -> Key {
        Key::start_of(if alone {
            Stage::Untouched
        } else {
            Stage::Begun
        })
    }

    /// Goes back to the start. With `alone` the walk leaves out pieces that
    /// others have begun.
    pub(super) fn restart(&mut self, alone: bool) {
        self.alone = alone;
        self.from = Self::start(alone);
        self.behind.clear();
    }

    /// Takes note that the piece at `key`, which the peer has, is new there.
    pub(super) fn offer(&mut self, key: Key) {
        if key >= self.from || key < Self::start(self.alone) {
            return;
        }
        self.behind.insert(key);
        if self.behind.len() > BEHIND_LIMIT {
            if let Some(first) = self.behind.first() {
                self.from = *first;
            }
            self.behind.clear();
        }
    }

    /// The first piece in a stage before `end`, or in any stage without it,
    /// for which `fit` says yes. Counts in `looked` how many pieces it had to
    /// look at.
    pub(super) fn find(
        &mut self,
        order: &Order,
        end: Option<Stage>,
        looked: &mut u64,
        mut fit: impl FnMut(u32) -> Fit,
    ) -> Option<Key> {
        if self.edition != order.edition {
            self.edition = order.edition;
            self.restart(self.alone);
        }
        let before_end = |key: &Key| end.is_none_or(|end| key.stage < end);

        let mut stale = Vec::new();
        let mut found = None;
        for key in self.behind.iter().take_while(|key| before_end(key)) {
            *looked += 1;
            if !order.keys.contains(key) {
                stale.push(*key);
            } else if fit(key.index) == Fit::Yes {
                found = Some(*key);
                break;
            }
        }
        for key in stale {
            self.behind.remove(&key);
        }
        if found.is_some() {
            return found;
        }

        for key in order.keys.range(self.from..) {
            if !before_end(key) {
                self.from = *key;
                return None;
            }
            *looked += 1;
            match fit(key.index) {
                Fit::Lacks => {}
                Fit::NotNow => {
                    self.behind.insert(*key);
                }
                Fit::Yes => {
                    self.from = *key;
                    return Some(*key);
                }
            }
        }
        // Past the last one. Whatever is put there later comes as an offer.
        self.from = Key {
            stage: Stage::Asked,
            urgency: u8::MAX,
            rank: u32::MAX,
            tie: u32::MAX,
            index: u32::MAX,
        };
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(stage: Stage, rank: u32, index: u32) -> Key {
        Key {
            stage,
            urgency: 0,
            rank,
            tie: 0,
            index,
        }
    }

    fn untouched(count: u32) -> Order {
        let mut order = Order::default();
        order.replace((0..count).map(|index| key(Stage::Untouched, 1, index)));
        order
    }

    #[test]
    fn a_piece_that_was_passed_over_is_not_looked_at_again() {
        let mut order = untouched(1000);
        let mut walk = Walk::new();
        let has = |index| if index >= 900 { Fit::Yes } else { Fit::Lacks };
        let mut looked = 0;
        let first = walk.find(&order, None, &mut looked, has);
        assert_eq!((first.map(|key| key.index), looked), (Some(900), 901));

        order.remove(&key(Stage::Untouched, 1, 900));
        looked = 0;
        let second = walk.find(&order, None, &mut looked, has);
        assert_eq!((second.map(|key| key.index), looked), (Some(901), 1));
    }

    #[test]
    fn a_piece_put_before_the_walk_is_found() {
        let mut order = untouched(10);
        let mut walk = Walk::new();
        let mut looked = 0;
        let none = walk.find(&order, None, &mut looked, |_| Fit::Lacks);
        assert_eq!(none, None);

        let new = key(Stage::Begun, 5, 4);
        order.remove(&key(Stage::Untouched, 1, 4));
        order.insert(new);
        walk.offer(new);
        looked = 0;
        let has = |index| if index == 4 { Fit::Yes } else { Fit::Lacks };
        assert_eq!(walk.find(&order, None, &mut looked, has), Some(new));
        assert_eq!(looked, 1);

        // It has left again.
        order.remove(&new);
        assert_eq!(walk.find(&order, None, &mut looked, has), None);
        assert!(walk.behind.is_empty());
    }

    #[test]
    fn what_cannot_be_had_now_is_offered_again_later() {
        let order = untouched(10);
        let mut walk = Walk::new();
        let mut looked = 0;
        let busy = walk.find(&order, None, &mut looked, |index| {
            if index < 2 { Fit::NotNow } else { Fit::Yes }
        });
        assert_eq!(busy.map(|key| key.index), Some(2));
        let free = walk.find(&order, None, &mut looked, |_| Fit::Yes);
        assert_eq!(free.map(|key| key.index), Some(0));
    }

    #[test]
    fn the_end_stops_the_walk_and_does_not_lose_what_follows() {
        let mut order = Order::default();
        order.insert(key(Stage::Untouched, 1, 1));
        order.insert(key(Stage::Asked, 1, 2));
        let mut walk = Walk::new();
        let mut looked = 0;
        let end = Some(Stage::Asked);
        let lacks_1 = |index| if index == 1 { Fit::Lacks } else { Fit::Yes };
        assert_eq!(walk.find(&order, end, &mut looked, lacks_1), None);
        let found = walk.find(&order, None, &mut looked, lacks_1);
        assert_eq!(found.map(|key| key.index), Some(2));
    }

    #[test]
    fn alone_leaves_out_what_others_have_begun() {
        let mut order = untouched(3);
        order.insert(key(Stage::Begun, 1, 9));
        let mut walk = Walk::new();
        walk.restart(true);
        let mut looked = 0;
        let found = walk.find(&order, None, &mut looked, |_| Fit::Yes);
        assert_eq!(found.map(|key| key.index), Some(0));
        walk.offer(key(Stage::Begun, 1, 9));
        assert!(walk.behind.is_empty());
        walk.restart(false);
        let found = walk.find(&order, None, &mut looked, |_| Fit::Yes);
        assert_eq!(found.map(|key| key.index), Some(9));
    }

    #[test]
    fn many_offers_send_the_walk_back() {
        let order = untouched(5000);
        let mut walk = Walk::new();
        let mut looked = 0;
        walk.find(&order, None, &mut looked, |_| Fit::Lacks);
        for index in 1000..4000 {
            walk.offer(key(Stage::Untouched, 1, index));
        }
        assert!(walk.behind.len() <= BEHIND_LIMIT);
        let mut left: BTreeSet<u32> = (1000..4000).collect();
        while let Some(found) = walk.find(&order, None, &mut looked, |index| {
            if left.contains(&index) {
                Fit::Yes
            } else {
                Fit::Lacks
            }
        }) {
            left.remove(&found.index);
        }
        assert!(left.is_empty());
    }
}
