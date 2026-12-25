//! Numbers that look random and depend on nothing but a seed.

/// Spreads every bit of `number` over all 64: the last step of SplitMix64.
fn mix(mut number: u64) -> u64 {
    number = (number ^ (number >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    number = (number ^ (number >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    number ^ (number >> 31)
}

/// What SplitMix64 adds from one number to the next.
const STEP: u64 = 0x9e37_79b9_7f4a_7c15;

/// SplitMix64: the same sequence for the same seed. Good for choosing
/// fairly, not for secrets.
#[derive(Debug, Clone)]
pub(super) struct Random(u64);

impl Random {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// A number below `bound`; 0 if `bound` is 0.
    pub(super) fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(STEP);
        // The remainder favours small numbers by less than one part in 2^40
        // for the bounds used here.
        mix(self.0).checked_rem(bound).unwrap_or(0)
    }
}

/// A number for `index` that is always the same for the same seed. Sorting
/// by it shuffles.
pub(super) fn shuffled(seed: u64, index: u32) -> u32 {
    let mixed = mix(seed.wrapping_add(STEP.wrapping_mul(u64::from(index) + 1)));
    (mixed >> 32) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seed_decides_the_order() {
        let order = |seed| {
            let mut all: Vec<u32> = (0..100).collect();
            all.sort_by_key(|index| shuffled(seed, *index));
            all
        };
        assert_eq!(order(7), order(7));
        assert_ne!(order(7), order(8));
        assert_ne!(order(7), (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn every_number_below_the_bound_comes_up() {
        let mut random = Random::new(1);
        let mut seen = [0; 5];
        for _ in 0..5000 {
            seen[random.below(5) as usize] += 1;
        }
        assert!(
            seen.iter().all(|count| (900..1100).contains(count)),
            "{seen:?}"
        );
        assert_eq!(random.below(0), 0);
    }
}
