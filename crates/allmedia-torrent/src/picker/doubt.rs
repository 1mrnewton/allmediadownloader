//! Who may be asked for a piece with which something went wrong.

use std::time::Duration;

use super::PeerKey;

/// So many times a piece that is to come from one peer is started over by
/// another because the first could not go on. After that several peers may
/// share it.
const PASSED_LIMIT: u8 = 3;

/// A slow peer keeps a piece for so long at least, and also if it needs no
/// longer for the rest.
const PATIENCE: Duration = Duration::from_secs(10);

/// After a piece was taken from somebody so many times, [`PATIENCE`] doubles
/// with each further time. So a peer that goes on sending, or comes back
/// again and again, gets the piece done, however many others want it.
const TAKEN_LIMIT: u8 = 2;

/// A peer on probation that had a part in so many failed pieces shares
/// nothing any more, not even what is open.
const FAILURES_LIMIT: u32 = 2;

/// What is special about fetching a piece after it went wrong.
#[derive(Debug, Clone, Default)]
pub(super) struct Doubt {
    /// So many times it failed with blocks from several peers, none of which
    /// is known to be bad.
    pub(super) failed: u32,
    /// How often those who had it could not go on with it. Not forgotten when
    /// it fails: it would only have to be learnt again, at the same price.
    passed: u8,
    /// How often it was taken from somebody who was slow, or away for long.
    taken: u8,
    /// One of those times it went to a peer of unknown speed.
    pub(super) guessed: bool,
    /// The connected peers it was taken from and that did not get it back, the
    /// one that lost it last at the end.
    lost: Vec<PeerKey>,
}

impl Doubt {
    /// True if the piece is to come from one peer, whoever that is.
    pub(super) fn is_from_one(&self) -> bool {
        self.failed > 0 && !self.is_open()
    }

    /// True if one peer after another could not go on with it.
    pub(super) fn is_open(&self) -> bool {
        self.passed >= PASSED_LIMIT
    }

    /// Whoever had the piece could not go on with it.
    pub(super) fn pass(&mut self) {
        self.passed = self.passed.saturating_add(1);
    }

    /// The piece was taken from its owner, if it had one, for `peer`.
    pub(super) fn take(&mut self, owner: Option<PeerKey>, peer: PeerKey) {
        self.taken = self.taken.saturating_add(1);
        self.forget(peer);
        if let Some(owner) = owner {
            self.forget(owner);
            self.lost.push(owner);
        }
    }

    /// The peer has left, or has the piece again.
    pub(super) fn forget(&mut self, peer: PeerKey) {
        self.lost.retain(|lost| *lost != peer);
    }

    /// How long whoever has the piece keeps it at least.
    pub(super) fn patience(&self) -> Duration {
        let doubled = self.taken.saturating_sub(TAKEN_LIMIT);
        PATIENCE.saturating_mul(1 << doubled.min(20))
    }

    /// How long `peer` waits before it takes the piece from somebody.
    ///
    /// Those that have lost it wait for longer, and longest who lost it last.
    /// So each has a time in which nobody behind it can be faster, and two
    /// peers cannot pass a piece to and fro while a third one waits.
    pub(super) fn wait(&self, peer: PeerKey) -> Duration {
        let place = self.lost.iter().position(|lost| *lost == peer);
        let ahead = place.map_or(0, |place| place as u32 + 1);
        self.patience().saturating_mul(1 + ahead)
    }
}

/// Which pieces a peer may be asked for together with others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sharing {
    /// All that are not to come from one peer.
    Usual,
    /// One that is open, and if it has a part in such a piece already, only
    /// that.
    OneOpen(Option<u32>),
    Nothing,
}

impl Sharing {
    /// `probation` and `failures` are those of the peer, and `shared` is the
    /// open piece it has a part in.
    pub(super) fn new(probation: u32, failures: u32, shared: Option<u32>) -> Self {
        if probation == 0 {
            Self::Usual
        } else if failures < FAILURES_LIMIT {
            Self::OneOpen(shared)
        } else {
            Self::Nothing
        }
    }

    pub(super) fn allows(self, index: u32, doubt: Option<&Doubt>) -> bool {
        match self {
            Self::Usual => !doubt.is_some_and(Doubt::is_from_one),
            Self::OneOpen(shared) => {
                shared.is_none_or(|shared| shared == index) && doubt.is_some_and(Doubt::is_open)
            }
            Self::Nothing => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: PeerKey = PeerKey(1);
    const B: PeerKey = PeerKey(2);
    const C: PeerKey = PeerKey(3);

    #[test]
    fn a_piece_that_was_open_stays_open_when_it_fails() {
        let mut doubt = Doubt::default();
        assert!(!doubt.is_from_one() && !doubt.is_open());
        doubt.failed += 1;
        assert!(doubt.is_from_one());
        for _ in 0..3 {
            assert!(!doubt.is_open());
            doubt.pass();
        }
        doubt.failed += 1;
        assert!(doubt.is_open() && !doubt.is_from_one());
    }

    #[test]
    fn who_lost_the_piece_waits_behind_the_others() {
        let s = Duration::from_secs;
        let mut doubt = Doubt::default();
        let waits = |doubt: &Doubt| [A, B, C].map(|peer| doubt.wait(peer));
        assert_eq!(waits(&doubt), [s(10); 3]);
        doubt.take(Some(A), B);
        assert_eq!(waits(&doubt), [s(20), s(10), s(10)]);
        doubt.take(Some(B), C);
        assert_eq!(waits(&doubt), [s(20), s(30), s(10)]);
        // From the third time on it takes twice as long each time. Whoever
        // has the piece does not wait for it.
        doubt.take(Some(C), A);
        assert_eq!(waits(&doubt), [s(20), s(40), s(60)]);
        doubt.take(None, A);
        assert_eq!(waits(&doubt), [s(40), s(80), s(120)]);
        doubt.forget(B);
        assert_eq!(waits(&doubt), [s(40), s(40), s(80)]);
        for _ in 0..1000 {
            doubt.take(Some(A), B);
        }
        assert!(doubt.wait(A) > doubt.wait(B));
    }

    #[test]
    fn a_peer_on_probation_shares_one_open_piece_and_only_once() {
        let mut open = Doubt::default();
        (0..3).for_each(|_| open.pass());
        let closed = Doubt {
            failed: 1,
            ..Doubt::default()
        };
        let allowed = |sharing: Sharing| {
            [None, Some(&open), Some(&closed)].map(|doubt| sharing.allows(7, doubt))
        };
        assert_eq!(allowed(Sharing::new(0, 5, None)), [true, true, false]);
        assert_eq!(allowed(Sharing::new(1, 1, None)), [false, true, false]);
        assert_eq!(allowed(Sharing::new(1, 1, Some(7))), [false, true, false]);
        assert_eq!(allowed(Sharing::new(1, 1, Some(8))), [false; 3]);
        assert_eq!(allowed(Sharing::new(1, 2, None)), [false; 3]);
    }
}
