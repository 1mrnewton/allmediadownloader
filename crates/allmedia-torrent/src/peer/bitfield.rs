//! Which pieces of a torrent someone has.

use std::fmt;

/// One bit for each piece of a torrent, set for the pieces someone has.
///
/// The bytes are those of the `bitfield` message (BEP 3): the high bit of
/// the first byte is piece 0, and the bits left over at the end are zero.
///
/// The number of pieces is fixed when the value is made and always comes
/// from the torrent, never from a peer, so its size is known beforehand:
/// one byte for eight pieces.
///
/// ```
/// use allmedia_torrent::peer::Bitfield;
///
/// // A peer sent the first message about a torrent of ten pieces.
/// let mut pieces = Bitfield::from_bytes(&[0b1010_0000, 0b0100_0000], 10)?;
/// assert!(pieces.get(0) && pieces.get(2) && pieces.get(9));
/// assert_eq!(pieces.count(), 3);
///
/// // Later it says that it has piece 1 as well.
/// pieces.set(1);
/// assert_eq!(pieces.iter_missing().collect::<Vec<_>>(), [3, 4, 5, 6, 7, 8]);
/// # Ok::<(), allmedia_torrent::peer::BitfieldError>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Bitfield {
    /// Exactly `bytes_for(pieces)` bytes, with the spare bits zero.
    bytes: Vec<u8>,
    pieces: u32,
    /// How many bits are set.
    count: u32,
}

/// The mask of `index` in its byte.
fn mask(index: u32) -> u8 {
    0x80 >> (index % 8)
}

/// The byte `index` is in.
fn byte_of(index: u32) -> usize {
    (index / 8) as usize
}

impl Bitfield {
    /// None of `pieces` pieces.
    pub fn none(pieces: u32) -> Self {
        Self {
            bytes: vec![0; Self::bytes_for(pieces)],
            pieces,
            count: 0,
        }
    }

    /// All of `pieces` pieces.
    pub fn all(pieces: u32) -> Self {
        let mut bytes = vec![0xff; Self::bytes_for(pieces)];
        if let Some(last) = bytes.last_mut() {
            *last &= !Self::spare_bits(pieces);
        }
        Self {
            bytes,
            pieces,
            count: pieces,
        }
    }

    /// Reads the payload of a `bitfield` message about a torrent of
    /// `pieces` pieces.
    ///
    /// The length must be exactly right and the spare bits must be zero:
    /// anything else comes from a client that is broken or that means
    /// another torrent, and nothing it says about its pieces can be relied
    /// on.
    pub fn from_bytes(bytes: &[u8], pieces: u32) -> Result<Self, BitfieldError> {
        let expected = Self::bytes_for(pieces);
        if bytes.len() != expected {
            return Err(BitfieldError::Length {
                expected,
                actual: bytes.len(),
            });
        }
        let last = bytes.last().copied().unwrap_or(0);
        if last & Self::spare_bits(pieces) != 0 {
            return Err(BitfieldError::SpareBits);
        }
        Ok(Self {
            // At most one bit for each of `pieces`, so the sum fits.
            count: bytes.iter().map(|byte| byte.count_ones()).sum(),
            bytes: bytes.to_vec(),
            pieces,
        })
    }

    /// How many bytes the bitfield of a torrent of `pieces` pieces takes.
    pub const fn bytes_for(pieces: u32) -> usize {
        pieces.div_ceil(8) as usize
    }

    /// The bits of the last byte that belong to no piece.
    fn spare_bits(pieces: u32) -> u8 {
        match pieces % 8 {
            0 => 0,
            used => 0xff >> used,
        }
    }

    /// The payload of a `bitfield` message.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// How many pieces the torrent has.
    pub fn pieces(&self) -> u32 {
        self.pieces
    }

    /// True if piece `index` is there. False past the last piece.
    pub fn get(&self, index: u32) -> bool {
        self.bytes
            .get(byte_of(index))
            .is_some_and(|byte| byte & mask(index) != 0)
    }

    /// Adds piece `index`. True if it was not there before; false, with
    /// nothing changed, if it was or if the torrent has no such piece.
    pub fn set(&mut self, index: u32) -> bool {
        if index >= self.pieces || self.get(index) {
            return false;
        }
        self.bytes[byte_of(index)] |= mask(index);
        self.count += 1;
        true
    }

    /// How many pieces are there.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// True if every piece is there.
    pub fn is_all(&self) -> bool {
        self.count == self.pieces
    }

    /// True if no piece is there.
    pub fn is_none(&self) -> bool {
        self.count == 0
    }

    /// The pieces that are there, in order.
    pub fn iter(&self) -> impl Iterator<Item = u32> {
        self.matching(0)
    }

    /// The pieces that are not there, in order.
    pub fn iter_missing(&self) -> impl Iterator<Item = u32> {
        self.matching(0xff)
    }

    /// The pieces whose bit is set once each byte is XORed with `flip`.
    /// Skips eight at a time where there are none, because both ends of a
    /// download look for a few bits among many.
    fn matching(&self, flip: u8) -> impl Iterator<Item = u32> {
        let pieces = self.pieces;
        self.bytes
            .iter()
            .zip((0u32..).step_by(8))
            .map(move |(byte, first)| (first, byte ^ flip))
            .filter(|(_, byte)| *byte != 0)
            .flat_map(|(first, byte)| {
                (0..8)
                    .filter(move |bit| byte & mask(*bit) != 0)
                    .map(move |bit| first + bit)
            })
            .take_while(move |index| *index < pieces)
    }
}

impl fmt::Debug for Bitfield {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bitfield({} of {})", self.count, self.pieces)
    }
}

/// Why bytes are not the bitfield of a torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BitfieldError {
    /// Too short or too long for the number of pieces. In bytes.
    Length {
        /// What the torrent's number of pieces asks for.
        expected: usize,
        /// What there was.
        actual: usize,
    },
    /// A bit after the last piece is set.
    SpareBits,
}

impl fmt::Display for BitfieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length { expected, actual } => write!(
                f,
                "a bitfield is {actual} bytes long, and the torrent's is {expected}"
            ),
            Self::SpareBits => f.write_str("a bitfield has a bit set after the last piece"),
        }
    }
}

impl std::error::Error for BitfieldError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_piece_is_the_high_bit() {
        let mut pieces = Bitfield::none(20);
        assert!(pieces.set(0));
        assert_eq!(pieces.as_bytes(), [0x80, 0, 0]);
        assert!(pieces.set(7) && pieces.set(8) && pieces.set(19));
        assert_eq!(pieces.as_bytes(), [0x81, 0x80, 0x10]);
        assert_eq!(pieces.iter().collect::<Vec<_>>(), [0, 7, 8, 19]);
        assert_eq!(pieces.count(), 4);
        assert_eq!(format!("{pieces:?}"), "Bitfield(4 of 20)");
    }

    #[test]
    fn setting_twice_or_past_the_end_changes_nothing() {
        let mut pieces = Bitfield::none(10);
        assert!(pieces.set(9));
        for index in [9, 10, 15, 16, u32::MAX] {
            assert!(!pieces.set(index), "{index}");
            assert_eq!(pieces.get(index), index == 9);
        }
        assert_eq!(pieces.as_bytes(), [0, 0x40]);
        assert_eq!(pieces.count(), 1);
    }

    #[test]
    fn all_and_none_at_every_length() {
        for count in 0..70 {
            let all = Bitfield::all(count);
            assert!(all.is_all());
            assert_eq!(all.count(), count);
            assert_eq!(all.is_none(), count == 0);
            assert_eq!(all.iter().collect::<Vec<_>>(), Vec::from_iter(0..count));
            assert_eq!(all.iter_missing().count(), 0);
            // Its own bytes are valid, so its spare bits are zero.
            assert_eq!(Bitfield::from_bytes(all.as_bytes(), count), Ok(all.clone()));

            let mut none = Bitfield::none(count);
            assert!(none.is_none());
            assert_eq!(none.iter().count(), 0);
            assert_eq!(
                none.iter_missing().collect::<Vec<_>>(),
                Vec::from_iter(0..count)
            );
            for index in 0..count {
                assert!(!none.is_all());
                assert!(none.set(index));
            }
            assert_eq!(none, all);
        }
    }

    #[test]
    fn every_spare_bit_is_checked() {
        for pieces in 1..=16u32 {
            for bit in 0..Bitfield::bytes_for(pieces) as u32 * 8 {
                let mut bytes = vec![0; Bitfield::bytes_for(pieces)];
                bytes[byte_of(bit)] = mask(bit);
                let result = Bitfield::from_bytes(&bytes, pieces);
                if bit < pieces {
                    let read = result.unwrap();
                    assert_eq!(read.iter().collect::<Vec<_>>(), [bit]);
                    assert_eq!(read.count(), 1);
                } else {
                    assert_eq!(result, Err(BitfieldError::SpareBits));
                }
            }
        }
    }

    #[test]
    fn a_wrong_length_is_refused() {
        for (length, pieces) in [(0, 1), (1, 0), (1, 9), (3, 16), (2, 17)] {
            assert_eq!(
                Bitfield::from_bytes(&vec![0; length], pieces),
                Err(BitfieldError::Length {
                    expected: Bitfield::bytes_for(pieces),
                    actual: length
                })
            );
        }
        assert_eq!(Bitfield::bytes_for(u32::MAX), 1 << 29);
    }
}
