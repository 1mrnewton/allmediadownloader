//! The pieces that can be asked for, best first, and how each peer walks
//! through them without looking at the same ones again and again.

use std::collections::{BTreeMap, BTreeSet};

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
    /// Each with the number it was put there with, 0 if that was with all.
    keys: BTreeMap<Key, u64>,
    /// Those that were put there one by one, by that number.
    recent: BTreeMap<u64, Key>,
    /// The last number that was given to one.
    latest: u64,
    /// How many have been taken out one by one.
    removed: u64,
    /// Changes when the whole order is made anew.
    edition: u64,
}

impl Order {
    pub(super) fn insert(&mut self, key: Key) {
        self.remove(&key);
        self.latest += 1;
        self.keys.insert(key, self.latest);
        self.recent.insert(self.latest, key);
    }

    pub(super) fn remove(&mut self, key: &Key) {
        if let Some(number) = self.keys.remove(key) {
            self.recent.remove(&number);
            self.removed += 1;
        }
    }

    /// Puts `keys` in place of all there were. Every [`Walk`] starts over.
    pub(super) fn replace(&mut self, keys: impl Iterator<Item = Key>) {
        self.keys = keys.map(|key| (key, 0)).collect();
        self.recent.clear();
        self.edition += 1;
    }

    /// True if a block is free in one of the pieces.
    pub(super) fn has_free(&self) -> bool {
        let first = self.keys.first_key_value();
        first.is_some_and(|(key, _)| key.stage < Stage::Asked)
    }

    /// The pieces in `stage`, best first.
    pub(super) fn in_stage(&self, stage: Stage) -> impl Iterator<Item = Key> {
        self.keys
            .range(Key::start_of(stage)..)
            .map(|(key, _)| *key)
            .take_while(move |key| key.stage == stage)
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
/// Nobody tells the walk when a piece moves in the order, because there is one
/// walk for each peer, and most of the peers may not be asked for anything in a
/// long time. It [catches up](Self::catch_up) when it is needed.
///
/// This holds after that: every piece in the order that the peer has is at
/// `from` or after it, or in `behind`.
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct Walk {
    edition: u64,
    /// The last number in the order that the walk has caught up with.
    seen: u64,
    from: Key,
    /// The pieces before `from` that the peer has. Some may have moved since.
    behind: BTreeSet<Key>,
    /// What [`Order::removed`] was when none of them had moved.
    tidy_at: u64,
    /// The walk leaves out pieces that others have begun.
    alone: bool,
}

impl Walk {
    pub(super) fn new() -> Self {
        Self {
            edition: 0,
            seen: 0,
            from: Self::start(false),
            behind: BTreeSet::new(),
            tidy_at: 0,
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

    /// Starts over if the whole order was made anew.
    fn renew(&mut self, order: &Order) {
        if self.edition != order.edition {
            self.edition = order.edition;
            self.restart(self.alone);
        }
    }

    /// Takes note of the pieces that have moved in the order since the last
    /// time, if the peer `has` them. Returns how many there were to go
    /// through.
    pub(super) fn catch_up(&mut self, order: &Order, has: impl Fn(u32) -> bool) -> u64 {
        self.renew(order);
        let mut steps = 0;
        // One that is at the start has everything ahead of it.
        if self.from > Self::start(self.alone) {
            for (_, key) in order.recent.range(self.seen + 1..) {
                steps += 1;
                if *key < self.from && has(key.index) {
                    if self.behind.len() >= BEHIND_LIMIT {
                        steps += self.behind.len() as u64;
                        self.tidy(order);
                    }
                    self.offer(*key);
                }
            }
        }
        self.seen = order.latest;
        steps
    }

    /// Makes room in `behind`. If much of it is still where it was, the walk
    /// goes back, or it would have to do this again soon.
    fn tidy(&mut self, order: &Order) {
        self.behind.retain(|key| order.keys.contains_key(key));
        if self.behind.len() > BEHIND_LIMIT / 2 {
            self.go_back();
        }
    }

    /// Goes back to the first of the pieces in `behind`.
    fn go_back(&mut self) {
        if let Some(first) = self.behind.first() {
            self.from = *first;
        }
        self.behind.clear();
    }

    /// Takes note that the piece at `key`, which the peer has, is new there.
    pub(super) fn offer(&mut self, key: Key) {
        if key >= self.from || key < Self::start(self.alone) {
            return;
        }
        self.behind.insert(key);
        if self.behind.len() > BEHIND_LIMIT {
            self.go_back();
        }
    }

    /// Takes note that the piece at `key`, which the peer has, is no longer
    /// there.
    fn withdraw(&mut self, key: &Key) {
        if *key < self.from {
            self.behind.remove(key);
        }
    }

    /// The first piece in a stage before `end`, or in any stage without it,
    /// for which `fit` says yes. Counts in `looked` how many pieces it had to
    /// look at. Without [`catch_up`](Self::catch_up) before it, it may pass
    /// over some that have moved.
    pub(super) fn find(
        &mut self,
        order: &Order,
        end: Option<Stage>,
        looked: &mut u64,
        mut fit: impl FnMut(u32) -> Fit,
    ) -> Option<Key> {
        self.renew(order);
        let before_end = |key: &Key| end.is_none_or(|end| key.stage < end);

        let is_tidy = self.tidy_at == order.removed;
        let mut moved = Vec::new();
        let mut stopped_at = None;
        for key in &self.behind {
            if !before_end(key) {
                stopped_at = Some((*key, false));
                break;
            }
            *looked += 1;
            if !is_tidy && !order.keys.contains_key(key) {
                moved.push(*key);
            } else if fit(key.index) == Fit::Yes {
                stopped_at = Some((*key, true));
                break;
            }
        }
        for key in &moved {
            self.withdraw(key);
        }
        match stopped_at {
            Some((key, true)) => return Some(key),
            Some(_) => {}
            None => self.tidy_at = order.removed,
        }
        for (key, _) in order.keys.range(self.from..) {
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
        // Past the last one. The walk catches up with what is put there later.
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

        let gone = key(Stage::Untouched, 1, 900);
        order.remove(&gone);
        walk.withdraw(&gone);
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
        walk.withdraw(&new);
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
    fn the_walk_catches_up_with_what_has_moved() {
        let mut order = untouched(100);
        let mut walk = Walk::new();
        let mut looked = 0;
        walk.catch_up(&order, |_| true);
        let has = |index| if index >= 50 { Fit::Yes } else { Fit::Lacks };
        let found = walk.find(&order, None, &mut looked, has);
        assert_eq!(found.map(|key| key.index), Some(50));

        // Three move to the front, one of them twice, and one goes away.
        for (index, stage) in [(60, Stage::Begun), (10, Stage::Begun), (61, Stage::Begun)] {
            order.remove(&key(Stage::Untouched, 1, index));
            order.insert(key(stage, 9, index));
        }
        order.remove(&key(Stage::Begun, 9, 60));
        order.insert(key(Stage::Begun, 5, 60));
        order.remove(&key(Stage::Begun, 9, 61));
        looked = 0;
        assert_eq!(walk.catch_up(&order, |index| index >= 50), 2);
        assert_eq!(walk.behind.len(), 1);
        let found = walk.find(&order, None, &mut looked, has);
        assert_eq!((found, looked), (Some(key(Stage::Begun, 5, 60)), 1));

        // It moves on without being asked for, and nobody says so.
        order.remove(&key(Stage::Begun, 5, 60));
        order.insert(key(Stage::Asked, 1, 60));
        looked = 0;
        assert_eq!(walk.catch_up(&order, |_| true), 1);
        let found = walk.find(&order, None, &mut looked, has);
        // The place that is empty now, and the piece after it.
        assert_eq!((found.map(|key| key.index), looked), (Some(50), 2));
        assert!(walk.behind.is_empty());
        assert_eq!(walk.catch_up(&order, |_| true), 0);
        // It has found the end of `behind`, where nothing has moved since.
        assert_eq!(walk.tidy_at, order.removed);
    }

    #[test]
    fn a_walk_that_starts_over_has_nothing_to_catch_up_with() {
        let mut order = untouched(100);
        let mut walk = Walk::new();
        let mut looked = 0;
        walk.catch_up(&order, |_| true);
        walk.find(&order, None, &mut looked, |_| Fit::Lacks);
        for index in 0..50 {
            order.remove(&key(Stage::Untouched, 1, index));
            order.insert(key(Stage::Begun, 1, index));
        }
        walk.restart(true);
        assert_eq!(walk.catch_up(&order, |_| true), 0);
        let found = walk.find(&order, None, &mut looked, |_| Fit::Yes);
        assert_eq!(found.map(|key| key.index), Some(50));
        order.replace((0..100).map(|index| key(Stage::Untouched, 1, index)));
        assert_eq!(walk.catch_up(&order, |_| true), 0);
        let found = walk.find(&order, None, &mut looked, |_| Fit::Yes);
        assert_eq!(found.map(|key| key.index), Some(0));
    }

    #[test]
    fn places_that_are_empty_do_not_send_the_walk_back() {
        let mut order = untouched(5000);
        let mut walk = Walk::new();
        let mut looked = 0;
        walk.catch_up(&order, |_| true);
        walk.find(&order, None, &mut looked, |_| Fit::Lacks);
        // Each piece is begun and done, one after the other.
        for index in 0..5000 {
            order.remove(&key(Stage::Untouched, 1, index));
            order.insert(key(Stage::Begun, 1, index));
            walk.catch_up(&order, |_| true);
            order.remove(&key(Stage::Begun, 1, index));
        }
        let end = walk.from;
        assert_eq!(end.stage, Stage::Asked);
        assert!(walk.behind.len() <= BEHIND_LIMIT);
        looked = 0;
        assert_eq!(walk.find(&order, None, &mut looked, |_| Fit::Yes), None);
        assert!(looked <= BEHIND_LIMIT as u64 && walk.behind.is_empty());

        // As many as are there do.
        order.replace((0..5000).map(|index| key(Stage::Untouched, 1, index)));
        walk.catch_up(&order, |_| true);
        walk.find(&order, None, &mut looked, |_| Fit::Lacks);
        for index in 0..2000 {
            order.remove(&key(Stage::Untouched, 1, index));
            order.insert(key(Stage::Begun, 1, index));
        }
        walk.catch_up(&order, |_| true);
        assert!(walk.from < end && walk.behind.len() <= BEHIND_LIMIT);
        for index in 0..2000 {
            let found = walk.find(&order, None, &mut looked, |_| Fit::Yes);
            assert_eq!(found.map(|key| key.index), Some(index));
            order.remove(&key(Stage::Begun, 1, index));
        }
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
