//! The messages of `ut_metadata` (BEP 9), by which peers hand a torrent's
//! info dictionary to someone who has only its hash.

use super::{BLOCK_SIZE, ExtensionError};
use crate::bencode::{self, Item, Value};

/// One message of the `ut_metadata` extension: the payload of an
/// [`Extended`](super::Message::Extended) message with the number that
/// [`Extensions`](super::Extensions) gives for [`NAME`](Self::NAME).
///
/// The info dictionary is cut into pieces of 16 KiB, the last one shorter.
/// (They have nothing to do with the pieces of the torrent.) Once all of
/// them are there, their SHA-1 must be the info-hash; until then nothing in
/// them can be believed.
///
/// ```
/// use allmedia_torrent::peer::MetadataMessage;
///
/// let request = MetadataMessage::Request { piece: 0 };
/// assert_eq!(request.to_bytes(), b"d8:msg_typei0e5:piecei0ee");
///
/// // The data comes after the dictionary, not in it.
/// let payload = b"d8:msg_typei1e5:piecei0e10:total_sizei4eed0:e";
/// let Ok(Some(MetadataMessage::Data { data, .. })) = MetadataMessage::from_bytes(payload)
/// else {
///     panic!("not a data message");
/// };
/// assert_eq!(data, b"d0:e");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataMessage<'a> {
    /// Asks for a piece.
    Request {
        /// The piece, counted from 0.
        piece: u32,
    },
    /// A piece that was asked for.
    Data {
        /// The piece, counted from 0.
        piece: u32,
        /// How long the whole info dictionary is, in bytes. `None` when
        /// read from a client that does not say, or says nonsense; always
        /// give it when sending.
        total_size: Option<u32>,
        /// The piece. When read it has at least one byte and at most 16 KiB,
        /// and if `total_size` is there it has exactly the length that asks
        /// for.
        data: &'a [u8],
    },
    /// The sender does not have the piece, or does not want to send it.
    Reject {
        /// The piece, counted from 0.
        piece: u32,
    },
}

impl<'a> MetadataMessage<'a> {
    /// The extension's name in the extended handshake.
    pub const NAME: &'static str = "ut_metadata";

    /// Bytes in every piece but the last.
    pub const PIECE_SIZE: u32 = BLOCK_SIZE;

    /// The longest payload that is read: one piece, and more than enough
    /// for the dictionary in front of it.
    pub const MAX_LEN: usize = Self::PIECE_SIZE as usize + 1024;

    /// How many bytes piece `piece` of an info dictionary of `total_size`
    /// bytes has. `None` if there is no such piece.
    ///
    /// ```
    /// use allmedia_torrent::peer::MetadataMessage;
    ///
    /// assert_eq!(MetadataMessage::piece_len(20_000, 0), Some(16_384));
    /// assert_eq!(MetadataMessage::piece_len(20_000, 1), Some(3_616));
    /// assert_eq!(MetadataMessage::piece_len(20_000, 2), None);
    /// ```
    pub fn piece_len(total_size: u32, piece: u32) -> Option<u32> {
        let start = piece.checked_mul(Self::PIECE_SIZE)?;
        let left = total_size.checked_sub(start)?;
        (left > 0).then(|| left.min(Self::PIECE_SIZE))
    }

    /// Reads the payload of a `ut_metadata` message. `None` if it is of a
    /// type this crate does not know, which is to be ignored.
    pub fn from_bytes(payload: &'a [u8]) -> Result<Option<Self>, ExtensionError> {
        // Before decoding, which takes more memory than its input does.
        if payload.len() > Self::MAX_LEN {
            return Err(ExtensionError::TooLong {
                length: payload.len(),
                limit: Self::MAX_LEN,
            });
        }
        let (header, data) =
            bencode::decode_prefix(payload).map_err(|_| ExtensionError::NotADictionary)?;
        if header.as_dict().is_none() {
            return Err(ExtensionError::NotADictionary);
        }
        let kind = header
            .get("msg_type")
            .and_then(Value::as_int)
            .ok_or(ExtensionError::Key("msg_type"))?;
        if !(0..=2).contains(&kind) {
            return Ok(None);
        }
        let number = |key| {
            let number = header.get(key).and_then(Value::as_int)?;
            u32::try_from(number).ok()
        };
        let piece = number("piece").ok_or(ExtensionError::Key("piece"))?;
        Ok(Some(match kind {
            0 => Self::Request { piece },
            1 => {
                let total_size = number("total_size").filter(|size| *size != 0);
                let fits = match total_size {
                    Some(total) => {
                        Self::piece_len(total, piece).is_some_and(|len| len as usize == data.len())
                    }
                    None => (1..=Self::PIECE_SIZE as usize).contains(&data.len()),
                };
                if !fits {
                    return Err(ExtensionError::DataLength(data.len()));
                }
                Self::Data {
                    piece,
                    total_size,
                    data,
                }
            }
            _ => Self::Reject { piece },
        }))
    }

    /// The payload to send.
    pub fn to_bytes(&self) -> Vec<u8> {
        let (kind, piece, total_size, data) = match *self {
            Self::Request { piece } => (0, piece, None, &[][..]),
            Self::Data {
                piece,
                total_size,
                data,
            } => (1, piece, total_size, data),
            Self::Reject { piece } => (2, piece, None, &[][..]),
        };
        let mut entries = vec![("msg_type", Item::Int(kind)), ("piece", Item::from(piece))];
        if let Some(size) = total_size {
            entries.push(("total_size", Item::from(size)));
        }
        let mut bytes = Item::dict(entries).encode();
        bytes.extend_from_slice(data);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_messages_are_those_of_the_document() {
        let piece = [b'x'; 16384];
        for (message, header) in [
            (
                MetadataMessage::Request { piece: 0 },
                &b"d8:msg_typei0e5:piecei0ee"[..],
            ),
            (
                MetadataMessage::Data {
                    piece: 0,
                    total_size: Some(34256),
                    data: &piece,
                },
                b"d8:msg_typei1e5:piecei0e10:total_sizei34256ee",
            ),
            (
                MetadataMessage::Reject { piece: 0 },
                b"d8:msg_typei2e5:piecei0ee",
            ),
        ] {
            let bytes = message.to_bytes();
            assert!(bytes.starts_with(header));
            assert_eq!(MetadataMessage::from_bytes(&bytes), Ok(Some(message)));
        }
    }

    #[test]
    fn a_type_we_do_not_know_is_ignored() {
        for payload in [
            &b"d8:msg_typei3e5:piecei0ee"[..],
            b"d8:msg_typei-1ee",
            b"d8:msg_typei9223372036854775807eexyz",
        ] {
            assert_eq!(MetadataMessage::from_bytes(payload), Ok(None));
        }
    }

    #[test]
    fn what_cannot_be_used_is_an_error() {
        let read = MetadataMessage::from_bytes;
        for payload in [
            &b""[..],
            b"i1e",
            b"le",
            b"d8:msg_type",
            b"d1:xi99999999999999999999ee",
        ] {
            assert_eq!(read(payload), Err(ExtensionError::NotADictionary));
        }
        assert_eq!(read(b"de"), Err(ExtensionError::Key("msg_type")));
        for payload in [
            &b"d8:msg_typei0ee"[..],
            b"d8:msg_typei0e5:piecei-1ee",
            b"d8:msg_typei0e5:piecei4294967296ee",
            b"d8:msg_typei2e5:piece1:0e",
        ] {
            assert_eq!(read(payload), Err(ExtensionError::Key("piece")));
        }
        assert_eq!(
            read(&[b'l'; MetadataMessage::MAX_LEN + 1]),
            Err(ExtensionError::TooLong {
                length: MetadataMessage::MAX_LEN + 1,
                limit: MetadataMessage::MAX_LEN
            })
        );
    }

    #[test]
    fn the_data_has_the_length_its_place_asks_for() {
        let data = |piece: u32, total: &str, length: usize| {
            let mut payload =
                format!("d8:msg_typei1e5:piecei{piece}e10:total_size{total}e").into_bytes();
            payload.resize(payload.len() + length, 1);
            MetadataMessage::from_bytes(&payload)
                .map(|message| matches!(message, Some(MetadataMessage::Data { .. })))
        };
        let wrong = |length| Err(ExtensionError::DataLength(length));
        assert_eq!(data(0, "i20000e", 16384), Ok(true));
        assert_eq!(data(1, "i20000e", 3616), Ok(true));
        assert_eq!(data(1, "i20000e", 3615), wrong(3615));
        assert_eq!(data(1, "i20000e", 16384), wrong(16384));
        assert_eq!(data(0, "i20000e", 3616), wrong(3616));
        assert_eq!(data(2, "i20000e", 0), wrong(0));
        assert_eq!(data(1, "i16384e", 0), wrong(0));
        assert_eq!(data(u32::MAX, "i4294967295e", 5), wrong(5));
        // Without a size that can be used, any length a piece can have.
        for total in ["i0e", "i-5e", "1:x"] {
            assert_eq!(data(7, total, 1), Ok(true));
            assert_eq!(data(7, total, 16384), Ok(true));
            assert_eq!(data(7, total, 0), wrong(0));
            assert_eq!(data(7, total, 16385), wrong(16385));
        }
    }
}
