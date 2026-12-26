//! Whether there is a peer that can be asked for a piece, without going
//! through the peers.

use std::collections::BTreeMap;

use super::doubt::{Doubt, Sharing};
use crate::peer::Bitfield;

/// So many peers are compared in one step: their bits are next to each other,
/// in 64 bytes, which a processor loads at once.
const AT_ONCE: usize = 512;

/// The peers that share a word of a set.
const WORD: usize = u64::BITS as usize;

/// Some of the peers, one bit for each at its place. What is behind the end is
/// not in it.
#[derive(Debug, Clone, Default)]
struct Set(Vec<u64>);

impl Set {
    fn put(&mut self, place: usize, is_in: bool) {
        let (word, bit) = (place / WORD, 1 << (place % WORD));
        if is_in {
            if self.0.len() <= word {
                self.0.resize(word + 1, 0);
            }
            self.0[word] |= bit;
        } else if let Some(word) = self.0.get_mut(word) {
            *word &= !bit;
        }
    }

    fn word(&self, number: usize) -> u64 {
        self.0.get(number).copied().unwrap_or(0)
    }

    fn is_empty(&self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }
}

/// A set for each piece that has one. Those that are empty are left out.
#[derive(Debug, Default)]
struct Sets(BTreeMap<u32, Set>);

impl Sets {
    fn put(&mut self, index: u32, place: usize, is_in: bool) {
        if is_in {
            self.0.entry(index).or_default().put(place, true);
        } else if let Some(set) = self.0.get_mut(&index) {
            set.put(place, false);
            if set.is_empty() {
                self.0.remove(&index);
            }
        }
    }

    fn word(&self, index: u32) -> impl Fn(usize) -> u64 {
        let set = self.0.get(&index);
        move |number| set.map_or(0, |set| set.word(number))
    }
}

/// What a peer may be asked for, whatever pieces it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Standing {
    pub(super) choking: bool,
    /// It has sent something since it last let a request run out.
    pub(super) answers: bool,
    /// What it may have a part in. That it has one in an open piece already is
    /// told by [`Reach::share`].
    pub(super) sharing: Sharing,
}

/// What each peer has and may be asked for, turned round: for each piece the
/// peers.
///
/// Every peer has a place, and so one bit in each of the sets. To find out
/// whether one of them can be asked for a piece, the sets are laid over each
/// other. This takes one step for [`AT_ONCE`] peers, however many of them are
/// of no use. The holders of all pieces take about as much memory as the peers'
/// own lists of what they have.
#[derive(Debug, Default)]
pub(super) struct Reach {
    /// Places that nobody has, and all from `next` on.
    free: Vec<usize>,
    next: usize,
    /// How many words the holders of one piece take.
    width: usize,
    /// The holders of each piece, one after the other. Those that have every
    /// piece are in `seeds` only.
    holders: Vec<u64>,
    pieces: usize,
    seeds: Set,
    /// Peers that choke us and let us have a piece all the same.
    allowed: Sets,
    /// Peers that are not asked for a piece for a while.
    avoiding: Sets,
    /// Peers whose last part in an open piece was in this one.
    partners: Sets,
    /// Those of the `partners` whose piece is still begun.
    engaged: Set,
    serving: Set,
    answering: Set,
    /// Peers that share whatever is not to come from one peer.
    usual: Set,
    /// Peers that may have a part in one open piece.
    single: Set,
}

impl Reach {
    pub(super) fn new(pieces: u32) -> Self {
        Self {
            pieces: pieces as usize,
            ..Self::default()
        }
    }

    /// A place for a new peer.
    pub(super) fn join(&mut self) -> usize {
        let place = self.free.pop().unwrap_or_else(|| {
            self.next += 1;
            self.next - 1
        });
        if place >= self.width * WORD {
            self.widen();
        }
        place
    }

    /// Makes room for twice as many peers.
    fn widen(&mut self) {
        let width = (self.width * 2).max(1);
        let mut holders = vec![0; self.pieces * width];
        if self.width > 0 {
            let old = self.holders.chunks_exact(self.width);
            for (new, old) in holders.chunks_exact_mut(width).zip(old) {
                new[..self.width].copy_from_slice(old);
            }
        }
        (self.width, self.holders) = (width, holders);
    }

    /// The peer has left. What was said about single pieces has been taken
    /// back.
    pub(super) fn leave(&mut self, place: usize) {
        for set in [
            &mut self.seeds,
            &mut self.engaged,
            &mut self.serving,
            &mut self.answering,
            &mut self.usual,
            &mut self.single,
        ] {
            set.put(place, false);
        }
        self.free.push(place);
    }

    /// The peer has all of `pieces`, or no longer has them. `is_seed` says
    /// whether those were all there are when it told us.
    pub(super) fn hold(&mut self, place: usize, pieces: &Bitfield, is_seed: bool, has: bool) {
        if is_seed && pieces.pieces() as usize == self.pieces {
            self.seeds.put(place, has);
        } else {
            for index in pieces.iter() {
                self.hold_one(place, index, has);
            }
        }
    }

    /// The peer has one more piece, which it did not have before, or no longer
    /// has it.
    pub(super) fn hold_one(&mut self, place: usize, index: u32, has: bool) {
        let word = index as usize * self.width + place / WORD;
        if let Some(word) = self.holders.get_mut(word) {
            let bit = 1 << (place % WORD);
            *word = if has { *word | bit } else { *word & !bit };
        }
    }

    /// The peer lets us have the piece while it chokes us.
    pub(super) fn allow(&mut self, place: usize, index: u32, allowed: bool) {
        // Nobody asks for a piece that there is not.
        if (index as usize) < self.pieces {
            self.allowed.put(index, place, allowed);
        }
    }

    /// The peer is not asked for the piece until this is taken back.
    pub(super) fn avoid(&mut self, place: usize, index: u32, avoided: bool) {
        self.avoiding.put(index, place, avoided);
    }

    /// The peer, which had a part in the open piece `before`, has one in
    /// `after` now, which is begun.
    pub(super) fn share(&mut self, place: usize, before: Option<u32>, after: Option<u32>) {
        if let Some(before) = before {
            self.partners.put(before, place, false);
        }
        if let Some(after) = after {
            self.partners.put(after, place, true);
        }
        self.engaged.put(place, after.is_some());
    }

    /// The piece is begun, or is not any more. Until it is, a part in it does
    /// not count.
    pub(super) fn begin(&mut self, index: u32, begun: bool) {
        let partners = self.partners.word(index);
        for number in 0..self.engaged.0.len() {
            let engaged = &mut self.engaged.0[number];
            if begun {
                *engaged |= partners(number);
            } else {
                *engaged &= !partners(number);
            }
        }
    }

    /// Says what the peer may be asked for. `None` if nothing at all.
    pub(super) fn stand(&mut self, place: usize, standing: Option<Standing>) {
        let is = |test: fn(Standing) -> bool| standing.is_some_and(test);
        let sharing = standing.map(|standing| standing.sharing);
        self.serving.put(place, is(|standing| !standing.choking));
        self.answering.put(place, is(|standing| standing.answers));
        self.usual.put(place, sharing == Some(Sharing::Usual));
        let is_single = matches!(sharing, Some(Sharing::OneOpen(_)));
        self.single.put(place, is_single);
    }

    /// True if one of the peers can be asked for piece `index`, which is begun
    /// and shared, and about which there is this `doubt`. With `answering`
    /// only peers count that answer.
    pub(super) fn has(&self, index: u32, doubt: Option<&Doubt>, answering: bool) -> bool {
        let anybody = !doubt.is_some_and(Doubt::is_from_one);
        let is_open = doubt.is_some_and(Doubt::is_open);
        let allowed = self.allowed.word(index);
        let avoiding = self.avoiding.word(index);
        let partners = self.partners.word(index);
        let first = index as usize * self.width;
        let Some(holders) = self.holders.get(first..first + self.width) else {
            return false;
        };
        holders.iter().enumerate().any(|(number, holders)| {
            let all = |is: bool| if is { u64::MAX } else { 0 };
            let has = (holders | self.seeds.word(number)) & !avoiding(number);
            let may = self.serving.word(number) | allowed(number);
            let is_free = !self.engaged.word(number) | partners(number);
            let shares = self.usual.word(number) & all(anybody)
                | self.single.word(number) & all(is_open) & is_free;
            has & may & shares & (self.answering.word(number) | all(!answering)) != 0
        })
    }

    /// What [`has`](Self::has) costs, in steps.
    pub(super) fn steps(&self) -> u64 {
        self.width.div_ceil(AT_ONCE / WORD) as u64
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::super::random::Random;
    use super::*;

    const PIECES: u32 = 6;

    impl Reach {
        /// True if nothing is left of the peers that were there.
        pub(in super::super) fn is_empty(&self) -> bool {
            let pieces = [&self.allowed, &self.avoiding, &self.partners];
            let peers = [
                &self.seeds,
                &self.engaged,
                &self.serving,
                &self.answering,
                &self.usual,
                &self.single,
            ];
            self.free.len() == self.next
                && self.holders.iter().all(|word| *word == 0)
                && pieces.iter().all(|sets| sets.0.is_empty())
                && peers.iter().all(|set| set.is_empty())
        }
    }

    /// What the sets say, peer by peer.
    #[derive(Debug, Clone)]
    struct Peer {
        place: usize,
        pieces: Bitfield,
        is_seed: bool,
        allowed: BTreeSet<u32>,
        avoided: BTreeSet<u32>,
        shared: Option<u32>,
        standing: Option<Standing>,
    }

    impl Peer {
        fn can_be_asked(
            &self,
            index: u32,
            begun: &BTreeSet<u32>,
            doubt: &Doubt,
            answering: bool,
        ) -> bool {
            let Some(standing) = self.standing else {
                return false;
            };
            let shared = self.shared.filter(|index| begun.contains(index));
            let sharing = match standing.sharing {
                Sharing::OneOpen(_) => Sharing::OneOpen(shared),
                other => other,
            };
            self.pieces.get(index)
                && (!standing.choking || self.allowed.contains(&index))
                && !self.avoided.contains(&index)
                && (standing.answers || !answering)
                && sharing.allows(index, Some(doubt))
        }
    }

    fn some_pieces(random: &mut Random) -> Bitfield {
        let mut pieces = Bitfield::none(PIECES);
        let all = random.below(3) == 0;
        for index in 0..PIECES {
            if all || random.below(8) == 0 {
                pieces.set(index);
            }
        }
        pieces
    }

    fn some_standing(random: &mut Random) -> Option<Standing> {
        let sharing = match random.below(3) {
            0 => Sharing::Usual,
            1 => Sharing::OneOpen(None),
            _ => Sharing::Nothing,
        };
        (random.below(4) > 0).then(|| Standing {
            choking: random.below(3) > 0,
            answers: random.below(3) == 0,
            sharing,
        })
    }

    /// One of a kind, reserved for one peer, and open.
    fn doubts() -> [Doubt; 3] {
        let mut failed = Doubt::default();
        failed.failed = 1;
        let mut open = failed.clone();
        (0..3).for_each(|_| open.pass());
        [Doubt::default(), failed, open]
    }

    #[test]
    fn the_sets_say_what_going_through_the_peers_says() {
        let mut counts = [0; 2];
        for (seed, most) in (0..40).flat_map(|seed| [2, 5, 70, 300].map(|most| (seed, most))) {
            let mut random = Random::new(seed);
            let mut reach = Reach::new(PIECES);
            let mut peers: Vec<Peer> = Vec::new();
            let mut begun = BTreeSet::new();
            for _ in 0..4 * most + 200 {
                let index = random.below(u64::from(PIECES)) as u32;
                if peers.len() < most as usize && random.below(2) == 0 {
                    let pieces = some_pieces(&mut random);
                    let peer = Peer {
                        place: reach.join(),
                        is_seed: pieces.is_all(),
                        pieces,
                        allowed: BTreeSet::new(),
                        avoided: BTreeSet::new(),
                        shared: None,
                        standing: some_standing(&mut random),
                    };
                    assert!(peers.iter().all(|other| other.place != peer.place));
                    reach.hold(peer.place, &peer.pieces, peer.is_seed, true);
                    reach.stand(peer.place, peer.standing);
                    peers.push(peer);
                }
                if peers.is_empty() {
                    continue;
                }
                let number = random.below(peers.len() as u64) as usize;
                let peer = &mut peers[number];
                match random.below(9) {
                    0 => {
                        peer.standing = some_standing(&mut random);
                        reach.stand(peer.place, peer.standing);
                    }
                    1 => {
                        if peer.pieces.set(index) {
                            reach.hold_one(peer.place, index, true);
                        }
                    }
                    2 => {
                        reach.hold(peer.place, &peer.pieces, peer.is_seed, false);
                        peer.pieces = some_pieces(&mut random);
                        peer.is_seed = peer.pieces.is_all();
                        reach.hold(peer.place, &peer.pieces, peer.is_seed, true);
                    }
                    3 => {
                        let is_new = peer.allowed.insert(index);
                        if !is_new {
                            peer.allowed.remove(&index);
                        }
                        reach.allow(peer.place, index, is_new);
                    }
                    4 => {
                        let is_new = peer.avoided.insert(index);
                        if !is_new {
                            peer.avoided.remove(&index);
                        }
                        reach.avoid(peer.place, index, is_new);
                    }
                    5 if begun.contains(&index) => {
                        let before = peer.shared.replace(index);
                        reach.share(peer.place, before, peer.shared);
                    }
                    6 | 7 => {
                        let is_new = begun.insert(index);
                        if !is_new {
                            begun.remove(&index);
                        }
                        reach.begin(index, is_new);
                    }
                    8 if random.below(3) == 0 => {
                        let gone = peers.swap_remove(number);
                        reach.hold(gone.place, &gone.pieces, gone.is_seed, false);
                        for index in gone.allowed {
                            reach.allow(gone.place, index, false);
                        }
                        for index in gone.avoided {
                            reach.avoid(gone.place, index, false);
                        }
                        reach.share(gone.place, gone.shared, None);
                        reach.leave(gone.place);
                    }
                    _ => {}
                }
                for index in &begun {
                    let [none, failed, open] = &doubts();
                    for (doubt, answering) in [none, failed, open]
                        .into_iter()
                        .flat_map(|doubt| [(doubt, false), (doubt, true)])
                    {
                        let expected = peers
                            .iter()
                            .any(|peer| peer.can_be_asked(*index, &begun, doubt, answering));
                        let answer = reach.has(*index, Some(doubt), answering);
                        assert_eq!(
                            answer, expected,
                            "seed {seed}, {index}, {doubt:?}, {peers:?}"
                        );
                        counts[usize::from(answer)] += 1;
                    }
                }
            }
            for peer in peers {
                reach.hold(peer.place, &peer.pieces, peer.is_seed, false);
                for index in peer.allowed {
                    reach.allow(peer.place, index, false);
                }
                for index in peer.avoided {
                    reach.avoid(peer.place, index, false);
                }
                reach.share(peer.place, peer.shared, None);
                reach.leave(peer.place);
            }
            assert!(reach.is_empty() && reach.next <= most as usize);
        }
        println!("{counts:?}");
        assert!(counts.iter().all(|count| *count > 50_000), "{counts:?}");
    }

    #[test]
    fn the_steps_go_by_hundreds_of_peers() {
        let mut reach = Reach::new(PIECES);
        assert!(!reach.has(0, None, false));
        for (peers, steps) in [(1, 1), (64, 1), (65, 1), (512, 1), (513, 2), (1024, 2)] {
            while reach.next < peers {
                reach.join();
            }
            assert_eq!(reach.steps(), steps, "{peers} peers");
        }
        // A piece that there is not.
        assert!(!reach.has(PIECES, None, false));
        reach.allow(0, u32::MAX, true);
        assert!(reach.allowed.0.is_empty());
    }
}
