//! Handing the info dictionary to others.

use std::collections::BTreeMap;
use std::fmt;

use super::assembly::piece_count;
use crate::peer::MetadataMessage;

/// Answers the requests of peers for the info dictionary.
///
/// `K` is the caller's name for a peer. What a peer has had is counted under
/// it until [`left`](Self::left), so with the number of a connection the
/// count starts again when the peer connects again, and with an IP address it
/// does not have to.
///
/// Every request gets an answer, as BEP 9 asks. A caller that has not yet
/// written the last answers to a peer should read no further requests from
/// it.
pub struct Serve<K> {
    /// Empty when there is nothing to give.
    info: Box<[u8]>,
    /// How many pieces each peer has had.
    given: BTreeMap<K, u32>,
}

impl<K: Copy + Ord> Serve<K> {
    /// How often one peer gets every piece. Once is enough for an honest
    /// one, unless a liar made it start again.
    pub const TIMES: u32 = 4;

    /// Serves the raw bytes of an info dictionary: [`Info::as_bytes`].
    ///
    /// They must be the ones that the info-hash names. A piece may only be
    /// passed on once the whole has been checked.
    ///
    /// [`Info::as_bytes`]: crate::Info::as_bytes
    pub fn new(info: &[u8]) -> Self {
        Self {
            info: info.into(),
            given: BTreeMap::new(),
        }
    }

    /// Rejects everything, for as long as we do not know the dictionary
    /// ourselves.
    pub fn nothing() -> Self {
        Self::new(&[])
    }

    /// How long the dictionary is, for
    /// [`ExtendedHandshake::metadata_size`](crate::peer::ExtendedHandshake::metadata_size).
    pub fn size(&self) -> Option<u32> {
        u32::try_from(self.info.len())
            .ok()
            .filter(|size| *size != 0)
    }

    /// What to send to a peer that asked for `piece`: the piece, or a reject
    /// if there is no such piece or the peer has had its share.
    pub fn answer(&mut self, peer: K, piece: u32) -> MetadataMessage<'_> {
        let Some((total_size, data)) = self.find(piece) else {
            return MetadataMessage::Reject { piece };
        };
        let most = piece_count(total_size).saturating_mul(Self::TIMES);
        let given = self.given.entry(peer).or_insert(0);
        if *given >= most {
            return MetadataMessage::Reject { piece };
        }
        *given += 1;
        MetadataMessage::Data {
            piece,
            total_size: Some(total_size),
            data: &self.info[data],
        }
    }

    /// The size of the dictionary, and where in it `piece` is.
    fn find(&self, piece: u32) -> Option<(u32, std::ops::Range<usize>)> {
        let size = self.size()?;
        let length = MetadataMessage::piece_len(size, piece)?;
        let start = piece as usize * MetadataMessage::PIECE_SIZE as usize;
        Some((size, start..start + length as usize))
    }

    /// Forgets what a peer has had.
    pub fn left(&mut self, peer: K) {
        self.given.remove(&peer);
    }
}

impl<K> fmt::Debug for Serve<K> {
    /// Without the bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Serve")
            .field("size", &self.info.len())
            .field("peers", &self.given.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REJECT: MetadataMessage<'_> = MetadataMessage::Reject { piece: 1 };

    #[test]
    fn pieces_are_cut_from_the_bytes() {
        let info: Vec<u8> = (0..20_000u32).map(|n| n as u8).collect();
        let mut serve = Serve::new(&info);
        assert_eq!(serve.size(), Some(20_000));
        for (piece, data) in [(0, &info[..16_384]), (1, &info[16_384..])] {
            assert_eq!(
                serve.answer('a', piece),
                MetadataMessage::Data {
                    piece,
                    total_size: Some(20_000),
                    data
                }
            );
        }
        for piece in [2, 3, u32::MAX] {
            assert_eq!(serve.answer('a', piece), MetadataMessage::Reject { piece });
        }
        // Bytes that end with a full piece have no empty one after it.
        assert_eq!(Serve::new(&info[..16_384]).answer('a', 1), REJECT);
    }

    #[test]
    fn a_peer_gets_everything_four_times() {
        let mut serve = Serve::new(&[1; 20_000]);
        for _ in 0..4 {
            for piece in [0, 1, 2] {
                // What is not there does not count.
                let there = matches!(serve.answer('a', piece), MetadataMessage::Data { .. });
                assert_eq!(there, piece < 2);
            }
        }
        assert_eq!(serve.answer('a', 1), REJECT);
        assert_ne!(serve.answer('b', 1), REJECT, "another peer has its own");
        serve.left('a');
        assert_ne!(serve.answer('a', 1), REJECT);
    }

    #[test]
    fn without_the_dictionary_everything_is_rejected() {
        let mut serve = Serve::nothing();
        assert_eq!(serve.size(), None);
        assert_eq!(serve.answer('a', 1), REJECT);
        assert!(serve.given.is_empty());
    }
}
