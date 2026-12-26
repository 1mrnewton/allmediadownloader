//! Made-up values for the tests, from a small generator with a fixed seed: the
//! same on every run, so that a failure can be repeated.

// Each test file uses a part of this.
#![allow(dead_code)]

use allmedia_settings::{Days, Slot, Time};

/// A xorshift generator.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }

    pub(crate) fn coin(&mut self) -> bool {
        self.below(2) == 0
    }

    pub(crate) fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

/// A time of day. Half of them are whole hours, so that slots often begin
/// where another one ends.
pub(crate) fn time(random: &mut Random) -> Time {
    let minute = if random.coin() { 0 } else { random.below(60) };
    Time::new(random.below(24) as u16, minute as u16).unwrap()
}

/// A slot on at least one day.
pub(crate) fn slot(random: &mut Random) -> Slot {
    let start = time(random);
    // Every day, often enough for schedules that never change.
    let days = if random.below(4) == 0 {
        127
    } else {
        1 + random.below(127)
    };
    Slot {
        days: Days::of((0..7).filter(|day| days & 1 << day != 0)),
        start,
        // Now and then a whole day.
        stop: if random.below(8) == 0 {
            start
        } else {
            time(random)
        },
        limit: random.pick(&[None, None, Some(512), Some(1), Some(999_999)]),
    }
}

/// A schedule of up to `most` slots. Few of them make a week with gaps.
pub(crate) fn schedule(random: &mut Random, most: usize) -> Vec<Slot> {
    let count = random.below(most + 1);
    (0..count).map(|_| slot(random)).collect()
}
