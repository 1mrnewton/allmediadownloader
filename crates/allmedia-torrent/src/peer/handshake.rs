//! The 68 bytes both sides send before anything else.

use std::fmt;

use crate::{InfoHash, PeerId};

/// What the handshake opens with: the length of the protocol's name, then
/// the name.
const PROTOCOL: &[u8; 20] = b"\x13BitTorrent protocol";

/// Where the reserved bytes end and the info-hash starts.
const INFO_HASH_AT: usize = PROTOCOL.len() + Reserved::LEN;
/// Where the info-hash ends and the peer id starts.
const PEER_ID_AT: usize = INFO_HASH_AT + InfoHash::LEN;

/// The eight reserved bytes of the handshake, in which a client says which
/// extensions of the protocol it speaks.
///
/// An extension is in use on a connection only when both sides offered it:
/// see [`shared_with`](Self::shared_with).
///
/// ```
/// use allmedia_torrent::peer::Reserved;
///
/// let ours = Reserved::NONE.with_extension_protocol().with_fast();
/// assert_eq!(ours.as_bytes(), &[0, 0, 0, 0, 0, 0x10, 0, 0x04]);
///
/// let theirs = Reserved::new([0, 0, 0, 0, 0, 0x10, 0, 0x01]);
/// let both = ours.shared_with(theirs);
/// assert!(both.has_extension_protocol());
/// assert!(!both.has_fast() && !both.has_dht());
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Reserved([u8; Reserved::LEN]);

impl Reserved {
    /// Length in bytes.
    pub const LEN: usize = 8;

    /// No extension at all.
    pub const NONE: Self = Self([0; Self::LEN]);

    /// Wraps the eight bytes as they stood in a handshake. Bits this crate
    /// has no name for are kept.
    pub const fn new(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// The bytes as the handshake carries them.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Adds the extension protocol (BEP 10).
    #[must_use]
    pub const fn with_extension_protocol(mut self) -> Self {
        self.0[5] |= 0x10;
        self
    }

    /// Adds the fast extension (BEP 6).
    #[must_use]
    pub const fn with_fast(mut self) -> Self {
        self.0[7] |= 0x04;
        self
    }

    /// Adds the DHT (BEP 5): this client runs a node and will name its port.
    #[must_use]
    pub const fn with_dht(mut self) -> Self {
        self.0[7] |= 0x01;
        self
    }

    /// True if the extension protocol (BEP 10) is offered.
    pub const fn has_extension_protocol(self) -> bool {
        self.0[5] & 0x10 != 0
    }

    /// True if the fast extension (BEP 6) is offered.
    pub const fn has_fast(self) -> bool {
        self.0[7] & 0x04 != 0
    }

    /// True if the DHT (BEP 5) is offered.
    pub const fn has_dht(self) -> bool {
        self.0[7] & 0x01 != 0
    }

    /// What both sides offer.
    #[must_use]
    pub fn shared_with(self, other: Self) -> Self {
        let mut both = self.0;
        for (byte, theirs) in both.iter_mut().zip(other.0) {
            *byte &= theirs;
        }
        Self(both)
    }
}

impl fmt::Debug for Reserved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Reserved(")?;
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        f.write_str(")")
    }
}

/// The first thing each side sends (BEP 3): which torrent the connection is
/// for, who is speaking and which extensions it offers.
///
/// The side that opened the connection sends its handshake at once. The
/// other side may wait for the info-hash, to learn which of its torrents is
/// meant; [`HandshakeReader`] gives it out as soon as it has arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handshake {
    /// The extensions the sender offers.
    pub reserved: Reserved,
    /// The torrent. A connection whose two sides name different torrents
    /// must be closed.
    pub info_hash: InfoHash,
    /// The sender. A client that finds its own id here has connected to
    /// itself.
    pub peer_id: PeerId,
}

impl Handshake {
    /// Length in bytes.
    pub const LEN: usize = PEER_ID_AT + PeerId::LEN;

    /// The bytes to send.
    pub fn to_bytes(&self) -> [u8; Self::LEN] {
        let mut bytes = [0; Self::LEN];
        bytes[..PROTOCOL.len()].copy_from_slice(PROTOCOL);
        bytes[PROTOCOL.len()..INFO_HASH_AT].copy_from_slice(self.reserved.as_bytes());
        bytes[INFO_HASH_AT..PEER_ID_AT].copy_from_slice(self.info_hash.as_bytes());
        bytes[PEER_ID_AT..].copy_from_slice(self.peer_id.as_bytes());
        bytes
    }
}

/// Reads a handshake from chunks of any size.
///
/// It takes the 68 bytes of the handshake and leaves the rest, which are the
/// first messages, for the [`Decoder`](super::Decoder). A stream that is not
/// BitTorrent is refused at its first wrong byte, and the info-hash can be
/// checked before the peer id is there.
///
/// ```
/// use allmedia_torrent::peer::{Handshake, HandshakeReader, Reserved};
/// use allmedia_torrent::{InfoHash, PeerId};
///
/// let sent = Handshake {
///     reserved: Reserved::NONE.with_fast(),
///     info_hash: InfoHash::of(b"abc"),
///     peer_id: PeerId::with_suffix(*b"abcdefghijkl"),
/// };
/// let bytes = sent.to_bytes();
///
/// let mut reader = HandshakeReader::new();
/// let mut first: &[u8] = &bytes[..50];
/// assert_eq!(reader.read(&mut first)?, None);
/// assert_eq!(reader.info_hash(), Some(sent.info_hash));
///
/// let mut second = bytes[50..].to_vec();
/// second.extend_from_slice(b"\0\0\0\x01\x02"); // the first message
/// let mut second: &[u8] = &second;
/// assert_eq!(reader.read(&mut second)?, Some(sent));
/// assert_eq!(second, b"\0\0\0\x01\x02");
/// # Ok::<(), allmedia_torrent::peer::HandshakeError>(())
/// ```
#[derive(Debug, Clone)]
pub struct HandshakeReader {
    bytes: [u8; Handshake::LEN],
    /// How many of `bytes` have arrived. The first of them were checked
    /// against [`PROTOCOL`].
    filled: usize,
}

impl Default for HandshakeReader {
    fn default() -> Self {
        Self::new()
    }
}

impl HandshakeReader {
    /// A reader that has seen nothing yet.
    pub const fn new() -> Self {
        Self {
            bytes: [0; Handshake::LEN],
            filled: 0,
        }
    }

    /// Takes what it needs from the front of `input` and returns the
    /// handshake once all of it has arrived.
    ///
    /// Called again after that, it takes nothing and returns the same
    /// handshake.
    pub fn read(&mut self, input: &mut &[u8]) -> Result<Option<Handshake>, HandshakeError> {
        let wanted = Handshake::LEN - self.filled;
        let (taken, rest) = input.split_at(wanted.min(input.len()));
        let end = self.filled + taken.len();
        self.bytes[self.filled..end].copy_from_slice(taken);
        self.filled = end;
        *input = rest;

        let name = end.min(PROTOCOL.len());
        if self.bytes[..name] != PROTOCOL[..name] {
            return Err(HandshakeError::Protocol);
        }
        Ok(self.handshake())
    }

    /// The extensions the peer offers, once they have arrived.
    pub fn reserved(&self) -> Option<Reserved> {
        self.field(PROTOCOL.len()).map(Reserved)
    }

    /// The torrent the peer asks for, once it has arrived. That is 20 bytes
    /// before the handshake is complete, and some clients do wait at this
    /// point for the other side's handshake.
    pub fn info_hash(&self) -> Option<InfoHash> {
        self.field(INFO_HASH_AT).map(InfoHash::new)
    }

    fn handshake(&self) -> Option<Handshake> {
        Some(Handshake {
            reserved: self.reserved()?,
            info_hash: self.info_hash()?,
            peer_id: self.field(PEER_ID_AT).map(PeerId::new)?,
        })
    }

    /// The `N` bytes at `start`, if they have arrived and the stream is a
    /// handshake.
    fn field<const N: usize>(&self, start: usize) -> Option<[u8; N]> {
        let arrived = &self.bytes[..self.filled];
        if !arrived.starts_with(PROTOCOL) {
            return None;
        }
        arrived.get(start..start + N)?.try_into().ok()
    }
}

/// Why a stream does not start with a handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HandshakeError {
    /// It does not start with the name of the protocol. Among others, that
    /// is what a client that insists on an encrypted connection looks like.
    Protocol,
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protocol => f.write_str("the peer does not speak the BitTorrent protocol"),
        }
    }
}

impl std::error::Error for HandshakeError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Handshake {
        Handshake {
            reserved: Reserved::NONE.with_extension_protocol().with_dht(),
            info_hash: InfoHash::new([0xaa; 20]),
            peer_id: PeerId::new(*b"-AM0100-abcdefghijkl"),
        }
    }

    #[test]
    fn each_extension_has_its_bit() {
        let none = Reserved::NONE;
        assert_eq!(
            none.with_extension_protocol().as_bytes(),
            &[0, 0, 0, 0, 0, 0x10, 0, 0]
        );
        assert_eq!(none.with_fast().as_bytes(), &[0, 0, 0, 0, 0, 0, 0, 4]);
        assert_eq!(none.with_dht().as_bytes(), &[0, 0, 0, 0, 0, 0, 0, 1]);
        assert!(!none.has_extension_protocol() && !none.has_fast() && !none.has_dht());
        // The other way round: every other bit set, these three not.
        let others = Reserved::new([0xff, 0xff, 0xff, 0xff, 0xff, 0xef, 0xff, 0xfa]);
        assert!(!others.has_extension_protocol() && !others.has_fast() && !others.has_dht());
        assert_eq!(
            format!("{:?}", none.with_fast()),
            "Reserved(0000000000000004)"
        );
    }

    #[test]
    fn every_split_gives_the_same_handshake() {
        let bytes = sample().to_bytes();
        for split in 0..=bytes.len() {
            let mut reader = HandshakeReader::new();
            let (mut first, mut second) = bytes.split_at(split);
            let early = reader.read(&mut first).unwrap();
            assert_eq!(early.is_some(), split == bytes.len());
            assert_eq!(reader.reserved().is_some(), split >= 28);
            assert_eq!(reader.info_hash().is_some(), split >= 48);
            assert_eq!(reader.read(&mut second), Ok(Some(sample())));
            assert!(first.is_empty() && second.is_empty());
        }
    }

    #[test]
    fn a_complete_reader_takes_nothing_more() {
        let bytes = sample().to_bytes();
        let mut reader = HandshakeReader::default();
        assert_eq!(reader.read(&mut &bytes[..]), Ok(Some(sample())));
        let mut more: &[u8] = b"more";
        assert_eq!(reader.read(&mut more), Ok(Some(sample())));
        assert_eq!(more, b"more");
    }

    #[test]
    fn another_protocol_is_refused_at_its_first_wrong_byte() {
        for wrong in 0..PROTOCOL.len() {
            let mut bytes = sample().to_bytes();
            bytes[wrong] ^= 1;
            let mut reader = HandshakeReader::new();
            assert_eq!(reader.read(&mut &bytes[..wrong]), Ok(None));
            let result = reader.read(&mut &bytes[wrong..=wrong]);
            assert_eq!(result, Err(HandshakeError::Protocol));
            // And stays refused, with nothing to be read from it.
            let result = reader.read(&mut &bytes[wrong + 1..]);
            assert_eq!(result, Err(HandshakeError::Protocol));
            assert_eq!(reader.info_hash(), None);
        }
    }
}
