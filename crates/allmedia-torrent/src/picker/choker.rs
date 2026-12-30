//! Which peers to serve.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::PeerKey;
use super::random::Random;
use super::rate::Rate;

/// How often the peers to serve are chosen.
const ROUND: Duration = Duration::from_secs(10);

/// How long a peer is served on trial.
const TURN: Duration = Duration::from_secs(30);

/// A peer that was asked for blocks for so long and sent none is snubbed.
const SNUBBED_AFTER: Duration = Duration::from_secs(60);

/// A peer that was never served is drawn so many times as often.
const NEWCOMER_WEIGHT: u64 = 3;

/// The seconds over which speeds are compared: two rounds, so that one slow
/// moment does not cost a peer its slot.
const SPEED_WINDOW: usize = 20;

/// What there is to know about a peer.
#[derive(Debug)]
struct Peer {
    interested: bool,
    unchoked: bool,
    /// It was never unchoked.
    is_new: bool,
    /// Since when it has been choked, if it is.
    waiting_since: Duration,
    /// What it sends us.
    from: Rate<SPEED_WINDOW>,
    /// What we send it.
    to: Rate<SPEED_WINDOW>,
    /// Since when requests to it are open, or since its last block if that
    /// is later.
    asked_since: Option<Duration>,
    /// How long requests were open before that, since its last block.
    asked_before: Duration,
}

impl Peer {
    fn is_snubbed(&self, now: Duration) -> bool {
        let asked_now = self.asked_since.map(|since| now.saturating_sub(since));
        self.asked_before + asked_now.unwrap_or_default() >= SNUBBED_AFTER
    }
}

/// A peer that is served on trial, and since when.
#[derive(Debug, Clone, Copy)]
struct Turn {
    peer: PeerKey,
    since: Duration,
}

/// Decides which peers are served, which is to say unchoked.
///
/// See the [module](super) for the rules it follows and for how it is used
/// together with [`Connection`](crate::peer::Connection). Methods that name a
/// peer that has not joined do nothing.
#[derive(Debug)]
pub struct Choker {
    slots: usize,
    seeding: bool,
    random: Random,
    peers: BTreeMap<PeerKey, Peer>,
    last_round: Option<Duration>,
    optimistic: Option<Turn>,
    /// While seeding: the peer that waited longest and has its turn.
    waited: Option<Turn>,
}

impl Choker {
    /// How many peers are served by default, beside the one on trial.
    pub const DEFAULT_SLOTS: usize = 4;

    /// A choker with [`DEFAULT_SLOTS`](Self::DEFAULT_SLOTS), for a torrent
    /// that is downloading. `seed` decides who is served on trial; take a
    /// random number.
    pub fn new(seed: u64) -> Self {
        Self {
            slots: Self::DEFAULT_SLOTS,
            seeding: false,
            random: Random::new(seed),
            peers: BTreeMap::new(),
            last_round: None,
            optimistic: None,
            waited: None,
        }
    }

    /// How many peers are served, beside the one on trial. With 0 nobody is
    /// served at all. Another number than before makes a round due at once,
    /// however long ago the last one was.
    pub fn set_slots(&mut self, slots: usize) {
        if slots != self.slots {
            self.last_round = None;
        }
        self.slots = slots;
    }

    /// Says whether the torrent is complete and only serves others. Counts
    /// from the next round on.
    pub fn set_seeding(&mut self, seeding: bool) {
        self.seeding = seeding;
    }

    /// A peer has joined. It is choked and not interested, as every
    /// connection starts.
    pub fn join(&mut self, peer: PeerKey, now: Duration) {
        self.leave(peer);
        let new = Peer {
            interested: false,
            unchoked: false,
            is_new: true,
            waiting_since: now,
            from: Rate::new(),
            to: Rate::new(),
            asked_since: None,
            asked_before: Duration::ZERO,
        };
        self.peers.insert(peer, new);
    }

    /// The peer has left. Its slot is given away in the next round.
    pub fn leave(&mut self, peer: PeerKey) {
        self.peers.remove(&peer);
        for turn in [&mut self.optimistic, &mut self.waited] {
            turn.take_if(|turn| turn.peer == peer);
        }
    }

    /// The peer wants something from us, or no longer does.
    pub fn interested(&mut self, peer: PeerKey, interested: bool) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.interested = interested;
        }
    }

    /// Says whether requests to the peer are open. Call it whenever that may
    /// have changed; saying the same again changes nothing.
    pub fn asking(&mut self, peer: PeerKey, asking: bool, now: Duration) {
        let Some(known) = self.peers.get_mut(&peer) else {
            return;
        };
        if asking {
            known.asked_since.get_or_insert(now);
        } else if let Some(since) = known.asked_since.take() {
            known.asked_before += now.saturating_sub(since);
        }
    }

    /// The peer has sent us a block of so many bytes.
    pub fn received(&mut self, peer: PeerKey, bytes: u32, now: Duration) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.from.add(u64::from(bytes), now);
            known.asked_before = Duration::ZERO;
            if let Some(since) = &mut known.asked_since {
                *since = now;
            }
        }
    }

    /// We have sent the peer a block of so many bytes.
    pub fn sent(&mut self, peer: PeerKey, bytes: u32, now: Duration) {
        if let Some(known) = self.peers.get_mut(&peer) {
            known.to.add(u64::from(bytes), now);
        }
    }

    /// True if the peer is served, going by the last round.
    pub fn is_unchoked(&self, peer: PeerKey) -> bool {
        self.peers.get(&peer).is_some_and(|known| known.unchoked)
    }

    /// The peer that is served on trial.
    pub fn optimistic(&self) -> Option<PeerKey> {
        self.optimistic.map(|turn| turn.peer)
    }

    /// True if requests to the peer were open for 60 seconds without a block
    /// from it. The next block clears that.
    pub fn is_snubbed(&self, peer: PeerKey, now: Duration) -> bool {
        let known = self.peers.get(&peer);
        known.is_some_and(|known| known.is_snubbed(now))
    }

    /// When the next round is due. Zero before the first one, and after
    /// [`set_slots`](Self::set_slots).
    pub fn next_round(&self) -> Duration {
        self.last_round.map_or(Duration::ZERO, |last| last + ROUND)
    }

    /// Chooses anew whom to serve, if the last time was 10 seconds ago or
    /// more, or there are more or fewer slots since. Returns what is different
    /// from before, and nothing between two rounds.
    pub fn round(&mut self, now: Duration) -> Changes {
        if now < self.next_round() {
            return Changes::default();
        }
        self.last_round = Some(now);

        let mut served = BTreeSet::new();
        if self.slots > 0 {
            if self.seeding {
                self.serve_takers(&mut served, now);
            } else {
                self.waited = None;
                served.extend(self.fastest(now).into_iter().take(self.slots));
            }
            self.optimistic = self.next_optimistic(&served, now);
            served.extend(self.optimistic());
        } else {
            (self.optimistic, self.waited) = (None, None);
        }

        let mut changes = Changes::default();
        for (key, peer) in &mut self.peers {
            let serve = served.contains(key);
            if serve == peer.unchoked {
                continue;
            }
            peer.unchoked = serve;
            if serve {
                peer.is_new = false;
                changes.unchoke.push(*key);
            } else {
                peer.waiting_since = now;
                changes.choke.push(*key);
            }
        }
        changes
    }

    /// The peers that can have a slot for what they give or take, best
    /// first. Among equals, those that have one keep it, and then those that
    /// have waited longest get one.
    fn fastest(&self, now: Duration) -> Vec<PeerKey> {
        let mut ranked: Vec<_> = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.interested && (self.seeding || !peer.is_snubbed(now)))
            .map(|(key, peer)| {
                let rate = if self.seeding { &peer.to } else { &peer.from };
                let speed = Reverse(rate.per_second(now));
                (speed, !peer.unchoked, peer.waiting_since, *key)
            })
            .collect();
        ranked.sort_unstable();
        ranked.into_iter().map(|(.., key)| key).collect()
    }

    /// While seeding: all slots but one for those that take most, and the
    /// last one for whoever has waited longest. Peers that are choked take
    /// nothing, so without that turn the first ones would keep their slots.
    fn serve_takers(&mut self, served: &mut BTreeSet<PeerKey>, now: Duration) {
        let ranked = self.fastest(now);
        let mut ranked = ranked.into_iter();
        // With a single slot the turn is that of the peer on trial.
        let for_speed = (self.slots - 1).max(1);
        served.extend(ranked.by_ref().take(for_speed));
        if self.slots == for_speed {
            self.waited = None;
            return;
        }
        let rest: Vec<PeerKey> = ranked.collect();

        self.waited = self
            .waited
            .filter(|turn| now < turn.since + TURN && rest.contains(&turn.peer))
            .or_else(|| {
                let waiting = rest.iter().filter_map(|key| {
                    let peer = self.peers.get(key)?;
                    (!peer.unchoked).then_some((peer.waiting_since, *key))
                });
                waiting.min().map(|(_, peer)| Turn { peer, since: now })
            });
        // If nobody waits, the slot goes by speed like the others.
        let last = self.waited.map(|turn| turn.peer).or(rest.first().copied());
        served.extend(last);
    }

    /// The peer to serve on trial, beside those in `served`. It stays for 30
    /// seconds, unless it has earned a slot of its own.
    fn next_optimistic(&mut self, served: &BTreeSet<PeerKey>, now: Duration) -> Option<Turn> {
        let can_have = |key: &PeerKey, peer: &Peer| peer.interested && !served.contains(key);
        let current = self.optimistic.filter(|turn| {
            let peer = self.peers.get(&turn.peer);
            peer.is_some_and(|peer| can_have(&turn.peer, peer))
        });
        if let Some(turn) = current
            && now < turn.since + TURN
        {
            return current;
        }

        let others: Vec<(PeerKey, u64)> = self
            .peers
            .iter()
            .filter(|(key, peer)| {
                can_have(key, peer) && current.is_none_or(|turn| turn.peer != **key)
            })
            .map(|(key, peer)| (*key, if peer.is_new { NEWCOMER_WEIGHT } else { 1 }))
            .collect();
        let mut drawn = self
            .random
            .below(others.iter().map(|(_, weight)| weight).sum());
        let next = others.iter().find(|(_, weight)| {
            let is_it = drawn < *weight;
            drawn = drawn.saturating_sub(*weight);
            is_it
        });
        let peer = next
            .map(|(key, _)| *key)
            .or(current.map(|turn| turn.peer))?;
        Some(Turn { peer, since: now })
    }
}

/// What a round of the [`Choker`] has changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Peers that are not served any more.
    pub choke: Vec<PeerKey>,
    /// Peers that are served from now on.
    pub unchoke: Vec<PeerKey>,
}

impl Changes {
    /// True if nothing is different.
    pub fn is_empty(&self) -> bool {
        self.choke.is_empty() && self.unchoke.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u32 = 1024;

    const fn s(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// Peers 1 to `count`, all interested since the start.
    fn choker(count: u64) -> Choker {
        let mut choker = Choker::new(1);
        for key in 1..=count {
            choker.join(PeerKey(key), s(0));
            choker.interested(PeerKey(key), true);
        }
        choker
    }

    fn unchoked(choker: &Choker) -> Vec<u64> {
        let keys = choker.peers.keys();
        let served = keys.filter(|key| choker.is_unchoked(**key));
        served.map(|key| key.0).collect()
    }

    /// The served peers without the one on trial.
    fn regular(choker: &Choker) -> Vec<u64> {
        let mut served = unchoked(choker);
        served.retain(|key| Some(PeerKey(*key)) != choker.optimistic());
        served
    }

    /// Lets each peer send its number times 10 KiB in every second.
    fn all_send(choker: &mut Choker, peers: u64, seconds: std::ops::Range<u64>) {
        for second in seconds {
            for key in 1..=peers {
                choker.received(PeerKey(key), key as u32 * 10 * KIB, s(second));
            }
        }
    }

    #[test]
    fn the_four_that_send_most_are_served_and_one_more() {
        let mut choker = choker(10);
        all_send(&mut choker, 10, 0..10);
        let changes = choker.round(s(10));
        assert_eq!(regular(&choker), [7, 8, 9, 10]);
        assert_eq!(changes.unchoke.len(), 5);
        assert!(changes.choke.is_empty());
        assert!(choker.optimistic().is_some_and(|key| key.0 < 7));
    }

    #[test]
    fn a_peer_that_sends_more_takes_the_place_of_the_slowest() {
        let mut choker = choker(10);
        all_send(&mut choker, 10, 0..10);
        choker.round(s(10));
        let trial = choker.optimistic().map_or(0, |key| key.0);
        let riser = (1..7).find(|key| *key != trial).unwrap_or(0);
        all_send(&mut choker, 10, 10..20);
        choker.received(PeerKey(riser), 10_000 * KIB, s(19));
        let changes = choker.round(s(20));
        assert_eq!(changes.unchoke, [PeerKey(riser)]);
        assert_eq!(changes.choke, [PeerKey(7)]);
    }

    #[test]
    fn between_rounds_nothing_happens() {
        let mut choker = choker(3);
        assert!(!choker.round(s(5)).is_empty());
        assert_eq!(choker.next_round(), s(15));
        choker.interested(PeerKey(1), false);
        assert!(choker.round(Duration::from_millis(14_999)).is_empty());
        assert_eq!(choker.round(s(15)).choke, [PeerKey(1)]);
    }

    #[test]
    fn another_number_of_slots_does_not_wait_for_its_round() {
        let mut choker = choker(10);
        choker.round(s(0));
        assert_eq!(unchoked(&choker).len(), 5);
        choker.set_slots(1);
        assert_eq!(choker.round(s(1)).choke.len(), 3);
        assert_eq!(unchoked(&choker).len(), 2);
        // The same number is no news.
        choker.set_slots(1);
        assert_eq!(choker.next_round(), s(11));
        choker.set_slots(6);
        assert_eq!(choker.round(s(2)).choke.len(), 0);
        assert_eq!(unchoked(&choker).len(), 7);
    }

    #[test]
    fn nothing_comes_out_when_nothing_changes() {
        // Five peers and five places: even the one on trial stays.
        let mut choker = choker(5);
        assert_eq!(choker.round(s(0)).unchoke.len(), 5);
        for round in 1..30 {
            all_send(&mut choker, 5, round * 10 - 10..round * 10);
            assert!(choker.round(s(round * 10)).is_empty(), "round {round}");
        }
    }

    #[test]
    fn the_trial_moves_on_every_thirty_seconds() {
        let mut choker = choker(12);
        let mut trials = Vec::new();
        for round in 0..30 {
            all_send(&mut choker, 12, round * 10..round * 10 + 10);
            choker.round(s(round * 10 + 10));
            assert_eq!(regular(&choker), [9, 10, 11, 12]);
            trials.push(choker.optimistic());
        }
        for (number, three) in trials.chunks(3).enumerate() {
            assert!(three.iter().all(|trial| *trial == three[0]), "{trials:?}");
            if number > 0 {
                assert_ne!(three[0], trials[number * 3 - 1], "{trials:?}");
            }
        }
    }

    #[test]
    fn a_newcomer_is_tried_three_times_as_often() {
        let mut newcomers = 0;
        for seed in 0..1000 {
            let mut choker = choker(5);
            choker.random = Random::new(seed);
            // All five are served, so none of them is new. Then five more
            // join, and four of the first ones send.
            choker.round(s(0));
            for key in 6..=9 {
                choker.join(PeerKey(key), s(1));
                choker.interested(PeerKey(key), true);
            }
            choker.optimistic = None;
            for key in 1..=2 {
                choker.received(PeerKey(key), KIB, s(9));
            }
            choker.set_slots(2);
            choker.round(s(10));
            // 3, 4 and 5 against 6, 7, 8 and 9: 3 to 12.
            newcomers += u32::from(choker.optimistic().is_some_and(|key| key.0 > 5));
        }
        assert!((760..840).contains(&newcomers), "{newcomers}");
    }

    #[test]
    fn a_snubbed_peer_is_only_served_on_trial() {
        let mut choker = choker(10);
        for key in 7..=10 {
            choker.asking(PeerKey(key), true, s(0));
        }
        all_send(&mut choker, 10, 0..10);
        choker.round(s(10));
        assert_eq!(regular(&choker), [7, 8, 9, 10]);

        // Peer 10 goes silent after 9 seconds. The others are slow.
        for second in 10..80 {
            for key in 1..=9 {
                choker.received(PeerKey(key), key as u32, s(second));
            }
            if second % 10 == 0 {
                choker.round(s(second));
            }
            let silent = second - 9;
            assert_eq!(choker.is_snubbed(PeerKey(10), s(second)), silent >= 60);
        }
        assert_eq!(regular(&choker), [6, 7, 8, 9]);

        // One block is enough to be taken seriously again.
        choker.received(PeerKey(10), 100 * KIB, s(80));
        assert!(!choker.is_snubbed(PeerKey(10), s(80)));
        choker.round(s(80));
        assert!(regular(&choker).contains(&10));
    }

    #[test]
    fn a_snubbed_peer_with_a_free_slot_still_gets_only_the_trial() {
        let mut choker = choker(2);
        choker.asking(PeerKey(1), true, s(0));
        choker.asking(PeerKey(2), true, s(0));
        choker.round(s(60));
        assert_eq!(unchoked(&choker).len(), 1);
        assert_eq!(regular(&choker), [] as [u64; 0]);
    }

    #[test]
    fn only_time_with_open_requests_counts_as_silence() {
        let mut choker = choker(1);
        let peer = PeerKey(1);
        choker.asking(peer, true, s(0));
        choker.asking(peer, true, s(30));
        choker.asking(peer, false, s(40));
        assert!(!choker.is_snubbed(peer, s(1000)));
        choker.asking(peer, true, s(1000));
        assert!(!choker.is_snubbed(peer, s(1019)));
        assert!(choker.is_snubbed(peer, s(1020)));
        // It does not get out of it by choking us.
        choker.asking(peer, false, s(1020));
        assert!(choker.is_snubbed(peer, s(1021)));
    }

    #[test]
    fn while_seeding_those_that_take_most_are_served() {
        let mut choker = choker(10);
        choker.set_seeding(true);
        // What they send does not matter any more.
        choker.received(PeerKey(1), 100_000 * KIB, s(9));
        for key in 5..=10 {
            choker.sent(PeerKey(key), key as u32 * 10 * KIB, s(9));
        }
        choker.round(s(10));
        let served = regular(&choker);
        assert_eq!(served.len(), 4);
        assert!(served.ends_with(&[8, 9, 10]), "{served:?}");
    }

    #[test]
    fn while_seeding_everybody_gets_a_turn() {
        let mut choker = choker(20);
        choker.set_seeding(true);
        let mut turns = Vec::new();
        for round in 0..60 {
            let now = s(round * 10);
            for key in [18, 19, 20] {
                choker.sent(PeerKey(key), 500 * KIB, now);
            }
            choker.round(now);
            assert!(unchoked(&choker).len() <= 5);
            if let Some(turn) = choker.waited {
                turns.push(turn.peer.0);
            }
        }
        // Each turn is three rounds long and goes to who has waited longest.
        assert!(
            turns
                .chunks(3)
                .all(|turn| turn.iter().all(|key| *key == turn[0]))
        );
        let had_a_turn: BTreeSet<u64> = turns.into_iter().collect();
        assert!(had_a_turn.len() >= 12, "{had_a_turn:?}");
        assert!((1..=20).all(|key| !choker.peers[&PeerKey(key)].is_new));
    }

    #[test]
    fn a_single_slot_goes_by_speed() {
        let mut choker = choker(4);
        choker.set_slots(1);
        choker.set_seeding(true);
        choker.sent(PeerKey(3), KIB, s(0));
        choker.round(s(0));
        assert_eq!(regular(&choker), [3]);
        assert_eq!(unchoked(&choker).len(), 2);
        choker.set_slots(0);
        assert_eq!(choker.round(s(10)).choke.len(), 2);
        assert_eq!(choker.optimistic(), None);
    }

    #[test]
    fn who_left_is_not_named_and_the_trial_goes_to_another() {
        let mut choker = choker(6);
        choker.round(s(0));
        let trial = choker.optimistic().unwrap_or(PeerKey(0));
        choker.leave(trial);
        assert_eq!(choker.optimistic(), None);
        let changes = choker.round(s(10));
        assert!(changes.choke.is_empty());
        assert_eq!(changes.unchoke.len(), 1);
        assert_eq!(Some(changes.unchoke[0]), choker.optimistic());
    }
}
