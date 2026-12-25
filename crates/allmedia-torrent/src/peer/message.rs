//! The messages that follow the handshake, and how they are written.

use std::fmt;

/// The bytes that say which message it is.
pub(super) mod id {
    pub(crate) const CHOKE: u8 = 0;
    pub(crate) const UNCHOKE: u8 = 1;
    pub(crate) const INTERESTED: u8 = 2;
    pub(crate) const NOT_INTERESTED: u8 = 3;
    pub(crate) const HAVE: u8 = 4;
    pub(crate) const BITFIELD: u8 = 5;
    pub(crate) const REQUEST: u8 = 6;
    pub(crate) const PIECE: u8 = 7;
    pub(crate) const CANCEL: u8 = 8;
    pub(crate) const PORT: u8 = 9;
    pub(crate) const SUGGEST: u8 = 13;
    pub(crate) const HAVE_ALL: u8 = 14;
    pub(crate) const HAVE_NONE: u8 = 15;
    pub(crate) const REJECT: u8 = 16;
    pub(crate) const ALLOWED_FAST: u8 = 17;
    pub(crate) const EXTENDED: u8 = 20;
}

/// A stretch of one piece: what a request asks for, and what cancelling or
/// rejecting that request names again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Block {
    /// The piece, counted from 0.
    pub index: u32,
    /// Where in the piece the block starts, in bytes.
    pub begin: u32,
    /// How many bytes it has.
    pub length: u32,
}

/// One message of the peer protocol.
///
/// It borrows whatever has a variable length (the block of a `piece`, a
/// bitfield, the payload of an extension) from the bytes it was read from,
/// or from the caller's when it is to be sent, so passing messages on costs
/// nothing. [`Decoder`](super::Decoder) reads them;
/// [`encode_into`](Self::encode_into) writes them.
///
/// The meaning of the messages depends on what came before. A message says
/// only what its bytes say; [`Connection`](super::Connection) knows whether
/// it was allowed.
///
/// ```
/// use allmedia_torrent::peer::{Block, Message};
///
/// let mut out = Vec::new();
/// Message::Interested.encode_into(&mut out);
/// Message::Request(Block { index: 1, begin: 0, length: 16384 }).encode_into(&mut out);
/// assert_eq!(
///     out,
///     b"\0\0\0\x01\x02\
///       \0\0\0\x0d\x06\0\0\0\x01\0\0\0\0\0\0\x40\0"
/// );
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Message<'a> {
    /// Nothing, sent about every two minutes so that the connection is not
    /// taken for dead.
    KeepAlive,
    /// The sender will not answer requests from now on.
    Choke,
    /// The sender answers requests from now on.
    Unchoke,
    /// The sender would ask for blocks if it were unchoked.
    Interested,
    /// The sender wants nothing the receiver has.
    NotInterested,
    /// The sender now has this piece, with its hash checked.
    Have(u32),
    /// The pieces the sender has, one bit each. May only come first. Read
    /// it with [`Bitfield::from_bytes`](super::Bitfield::from_bytes), which
    /// needs to know how many pieces there are.
    Bitfield(&'a [u8]),
    /// Asks for a block.
    Request(Block),
    /// A block that was asked for.
    Piece {
        /// The piece, counted from 0.
        index: u32,
        /// Where in the piece the block starts, in bytes.
        begin: u32,
        /// The block.
        data: &'a [u8],
    },
    /// Takes a request back.
    Cancel(Block),
    /// The UDP port of the sender's DHT node (BEP 5).
    Port(u16),
    /// Fast extension: the sender would like the receiver to ask for this
    /// piece.
    Suggest(u32),
    /// Fast extension: the sender has every piece. Stands in for the
    /// bitfield.
    HaveAll,
    /// Fast extension: the sender has no piece. Stands in for the bitfield.
    HaveNone,
    /// Fast extension: this request will not be answered with a block.
    Reject(Block),
    /// Fast extension: the sender answers requests for this piece even
    /// while it chokes the receiver.
    AllowedFast(u32),
    /// A message of the extension protocol (BEP 10).
    Extended {
        /// Which extension it belongs to, in the numbering of the side that
        /// receives it. 0 is the extended handshake: see
        /// [`ExtendedHandshake`](super::ExtendedHandshake).
        id: u8,
        /// What follows, for the extension to read.
        payload: &'a [u8],
    },
    /// A message this crate does not know. To be ignored: clients may speak
    /// extensions we have not heard of.
    Unknown {
        /// The byte that says which message it is.
        id: u8,
        /// What follows.
        payload: &'a [u8],
    },
}

impl<'a> Message<'a> {
    /// The byte that says which message it is. `None` for a keep-alive,
    /// which has none.
    pub fn id(&self) -> Option<u8> {
        Some(match self {
            Self::KeepAlive => return None,
            Self::Choke => id::CHOKE,
            Self::Unchoke => id::UNCHOKE,
            Self::Interested => id::INTERESTED,
            Self::NotInterested => id::NOT_INTERESTED,
            Self::Have(_) => id::HAVE,
            Self::Bitfield(_) => id::BITFIELD,
            Self::Request(_) => id::REQUEST,
            Self::Piece { .. } => id::PIECE,
            Self::Cancel(_) => id::CANCEL,
            Self::Port(_) => id::PORT,
            Self::Suggest(_) => id::SUGGEST,
            Self::HaveAll => id::HAVE_ALL,
            Self::HaveNone => id::HAVE_NONE,
            Self::Reject(_) => id::REJECT,
            Self::AllowedFast(_) => id::ALLOWED_FAST,
            Self::Extended { .. } => id::EXTENDED,
            Self::Unknown { id, .. } => *id,
        })
    }

    /// The part of variable length, which comes last in every message.
    fn tail(&self) -> &'a [u8] {
        match self {
            Self::Bitfield(bytes) => bytes,
            Self::Piece { data, .. } => data,
            Self::Extended { payload, .. } | Self::Unknown { payload, .. } => payload,
            _ => &[],
        }
    }

    /// How many bytes [`encode_into`](Self::encode_into) writes.
    pub fn encoded_len(&self) -> usize {
        let fixed = match self {
            Self::KeepAlive => 0,
            Self::Choke
            | Self::Unchoke
            | Self::Interested
            | Self::NotInterested
            | Self::HaveAll
            | Self::HaveNone
            | Self::Bitfield(_)
            | Self::Unknown { .. } => 1,
            Self::Extended { .. } => 2,
            Self::Port(_) => 3,
            Self::Have(_) | Self::Suggest(_) | Self::AllowedFast(_) => 5,
            Self::Piece { .. } => 9,
            Self::Request(_) | Self::Cancel(_) | Self::Reject(_) => 13,
        };
        4 + fixed + self.tail().len()
    }

    /// Appends the message, with its length in front, to `out`.
    ///
    /// Several messages can go into one buffer and one write. For a block
    /// that is already in memory somewhere,
    /// [`piece_header`](Self::piece_header) saves copying it.
    ///
    /// # Panics
    ///
    /// If the message is 4 GiB or longer, which the protocol cannot express.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let length = self.encoded_len();
        out.reserve(length);
        out.extend_from_slice(&frame_length(length - 4));
        if let Some(id) = self.id() {
            out.push(id);
        }
        match self {
            Self::Have(index) | Self::Suggest(index) | Self::AllowedFast(index) => {
                out.extend_from_slice(&index.to_be_bytes());
            }
            Self::Request(block) | Self::Cancel(block) | Self::Reject(block) => {
                out.extend_from_slice(&block.index.to_be_bytes());
                out.extend_from_slice(&block.begin.to_be_bytes());
                out.extend_from_slice(&block.length.to_be_bytes());
            }
            Self::Piece { index, begin, .. } => {
                out.extend_from_slice(&index.to_be_bytes());
                out.extend_from_slice(&begin.to_be_bytes());
            }
            Self::Port(port) => out.extend_from_slice(&port.to_be_bytes()),
            Self::Extended { id, .. } => out.push(*id),
            _ => {}
        }
        out.extend_from_slice(self.tail());
    }

    /// What comes before the block in a `piece` message, so that the header
    /// and the block can be written one after the other without copying the
    /// block.
    ///
    /// ```
    /// use allmedia_torrent::peer::{Block, Message};
    ///
    /// let data = [7; 5];
    /// let mut whole = Vec::new();
    /// Message::Piece { index: 3, begin: 16384, data: &data }.encode_into(&mut whole);
    ///
    /// let header = Message::piece_header(Block { index: 3, begin: 16384, length: 5 });
    /// assert_eq!(whole, [&header[..], &data[..]].concat());
    /// ```
    ///
    /// # Panics
    ///
    /// If the message would be 4 GiB or longer, which the protocol cannot
    /// express.
    pub fn piece_header(block: Block) -> [u8; 13] {
        let mut header = [0; 13];
        header[..4].copy_from_slice(&frame_length((block.length as usize).saturating_add(9)));
        header[4] = id::PIECE;
        header[5..9].copy_from_slice(&block.index.to_be_bytes());
        header[9..].copy_from_slice(&block.begin.to_be_bytes());
        header
    }
}

/// The four bytes in front of a message of `length` bytes.
fn frame_length(length: usize) -> [u8; 4] {
    u32::try_from(length)
        .expect("a peer message is shorter than 4 GiB")
        .to_be_bytes()
}

impl fmt::Debug for Message<'_> {
    /// Blocks and payloads are shown by their length, so that a log line
    /// stays a line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.tail().len();
        match self {
            Self::KeepAlive => f.write_str("KeepAlive"),
            Self::Choke => f.write_str("Choke"),
            Self::Unchoke => f.write_str("Unchoke"),
            Self::Interested => f.write_str("Interested"),
            Self::NotInterested => f.write_str("NotInterested"),
            Self::Have(index) => write!(f, "Have({index})"),
            Self::Bitfield(_) => write!(f, "Bitfield({bytes} bytes)"),
            Self::Request(block) => write!(f, "Request({block:?})"),
            Self::Piece { index, begin, .. } => write!(
                f,
                "Piece {{ index: {index}, begin: {begin}, data: {bytes} bytes }}"
            ),
            Self::Cancel(block) => write!(f, "Cancel({block:?})"),
            Self::Port(port) => write!(f, "Port({port})"),
            Self::Suggest(index) => write!(f, "Suggest({index})"),
            Self::HaveAll => f.write_str("HaveAll"),
            Self::HaveNone => f.write_str("HaveNone"),
            Self::Reject(block) => write!(f, "Reject({block:?})"),
            Self::AllowedFast(index) => write!(f, "AllowedFast({index})"),
            Self::Extended { id, .. } => {
                write!(f, "Extended {{ id: {id}, payload: {bytes} bytes }}")
            }
            Self::Unknown { id, .. } => {
                write!(f, "Unknown {{ id: {id}, payload: {bytes} bytes }}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_block_does_not_flood_a_log() {
        let message = Message::Piece {
            index: 1,
            begin: 2,
            data: &[0; 16384],
        };
        assert_eq!(
            format!("{message:?}"),
            "Piece { index: 1, begin: 2, data: 16384 bytes }"
        );
    }

    #[test]
    fn encoding_appends_and_knows_its_length() {
        let mut out = b"before".to_vec();
        let message = Message::Extended {
            id: 3,
            payload: b"abc",
        };
        message.encode_into(&mut out);
        assert_eq!(out, b"before\0\0\0\x05\x14\x03abc");
        assert_eq!(message.encoded_len(), out.len() - 6);
    }
}
