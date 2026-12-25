//! Cuts the byte stream from a peer into messages.

use std::fmt;

use super::message::id;
use super::{BLOCK_SIZE, Bitfield, Block, Message};

/// The four bytes in front of every message.
const PREFIX: usize = 4;

/// Bytes of a `piece` message that are not the block: the id, the piece and
/// the offset.
const PIECE_HEADER: u32 = 9;

/// What an unknown message may hold. The largest one we know of (`hashes`,
/// of version 2 torrents) stays under 17 KiB.
const UNKNOWN_LIMIT: u32 = 64 * 1024;

/// A buffer that grew larger than this for one message is given back
/// afterwards. A `piece` message never makes it grow this far.
const KEPT_BUFFER: usize = 2 * (PREFIX + (PIECE_HEADER + BLOCK_SIZE) as usize);

/// Turns the bytes that follow the handshake into messages.
///
/// The bytes may come in chunks of any size. [`decode`](Self::decode) takes
/// them from the front of a chunk and returns one message at a time; when
/// it returns `None` the chunk is used up and the next one is needed.
///
/// A message that lies whole in the chunk is borrowed from it, so a block
/// goes from the socket's buffer to the disk without a copy in between. Only
/// a message that is cut by the end of a chunk is put together in a buffer
/// inside the decoder.
///
/// ```
/// use allmedia_torrent::peer::{Decoder, Message};
///
/// let mut decoder = Decoder::new(Some(100));
/// let mut seen = Vec::new();
/// // An "unchoke" and a "have" that arrives in two parts.
/// for chunk in [&b"\0\0\0\x01\x01\0\0\0\x05\x04\0"[..], b"\0\0\x07"] {
///     let mut input = chunk;
///     while let Some(message) = decoder.decode(&mut input)? {
///         seen.push(format!("{message:?}"));
///     }
/// }
/// assert_eq!(seen, ["Unchoke", "Have(7)"]);
/// # Ok::<(), allmedia_torrent::peer::DecodeError>(())
/// ```
///
/// # Limits
///
/// The length in front of a message is a claim by a stranger. It is
/// compared with a limit as soon as its four bytes are there, and with the
/// limit of the kind of message as soon as the fifth byte says which that
/// is; until then nothing is stored but those five bytes. After that the
/// buffer grows with the bytes that arrive, not with the length announced.
///
/// | Message | May be long |
/// |---|---|
/// | `piece` | [`BLOCK_SIZE`] and its header |
/// | `bitfield` | what the torrent's number of pieces asks for, or [`UNKNOWN_PIECES_BITFIELD`](Self::UNKNOWN_PIECES_BITFIELD) while that is not known |
/// | extension messages | [`with_extended_limit`](Self::with_extended_limit), 1 MiB by default |
/// | messages we do not know | 64 KiB |
/// | all others | their one length |
#[derive(Debug, Clone)]
pub struct Decoder {
    /// The start of a message whose end has not arrived. Never longer than
    /// that message.
    buffer: Vec<u8>,
    /// `buffer` holds a message that was already returned.
    returned: bool,
    bitfield_limit: u32,
    extended_limit: u32,
    /// Where a message was refused, the next one cannot be found: from then
    /// on there is only the error.
    failed: Option<DecodeError>,
}

impl Decoder {
    /// The longest bitfield that is taken while the number of pieces is not
    /// known, in bytes: enough for two million pieces.
    ///
    /// That is the case at the start of a download from a magnet link. The
    /// hashes of so many pieces would make a `.torrent` file of 40 MB.
    pub const UNKNOWN_PIECES_BITFIELD: u32 = 256 * 1024;

    /// The payload an extension message may have if nothing else is said.
    pub const DEFAULT_EXTENDED_LIMIT: u32 = 1024 * 1024;

    /// The most [`with_extended_limit`](Self::with_extended_limit) accepts:
    /// 16 MiB. Every connection may have to hold one such message.
    pub const MAX_EXTENDED_LIMIT: u32 = 16 * 1024 * 1024;

    /// A decoder for a connection about a torrent of `pieces` pieces, or
    /// `None` if that is not known yet.
    pub fn new(pieces: Option<u32>) -> Self {
        Self {
            buffer: Vec::new(),
            returned: false,
            bitfield_limit: pieces.map_or(Self::UNKNOWN_PIECES_BITFIELD, bitfield_bytes),
            extended_limit: Self::DEFAULT_EXTENDED_LIMIT,
            failed: None,
        }
    }

    /// Sets how many bytes the payload of an extension message may have, up
    /// to [`MAX_EXTENDED_LIMIT`](Self::MAX_EXTENDED_LIMIT).
    #[must_use]
    pub fn with_extended_limit(mut self, bytes: u32) -> Self {
        self.extended_limit = bytes.min(Self::MAX_EXTENDED_LIMIT);
        self
    }

    /// Says how many pieces the torrent has, once that is known.
    pub fn set_pieces(&mut self, pieces: u32) {
        self.bitfield_limit = bitfield_bytes(pieces);
    }

    /// Takes the next message from the front of `input`.
    ///
    /// `None` means that all of `input` was taken and the message in it, if
    /// any, goes on in the next chunk. An error is final: the connection
    /// must be closed, and calling again gives the same error.
    pub fn decode<'a, 'i: 'a>(
        &'a mut self,
        input: &mut &'i [u8],
    ) -> Result<Option<Message<'a>>, DecodeError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        match self.frame(input) {
            Ok(Some(Frame::Input(body))) => Ok(Some(parse(body))),
            Ok(Some(Frame::Buffer)) => Ok(Some(parse(&self.buffer[PREFIX..]))),
            Ok(None) => Ok(None),
            Err(error) => {
                self.failed = Some(error);
                self.buffer = Vec::new();
                Err(error)
            }
        }
    }

    /// Finds the next whole message, whose length is then right for its
    /// kind.
    fn frame<'i>(&mut self, input: &mut &'i [u8]) -> Result<Option<Frame<'i>>, DecodeError> {
        if self.returned {
            self.returned = false;
            self.buffer.clear();
            if self.buffer.capacity() > KEPT_BUFFER {
                self.buffer = Vec::new();
            }
        }
        if self.buffer.is_empty()
            && let Needed::Whole(length) = self.needed(input)?
            && let Some((frame, rest)) = input.split_at_checked(length)
        {
            *input = rest;
            return Ok(Some(Frame::Input(&frame[PREFIX..])));
        }
        // Put together in the buffer: first the length, then the byte that
        // says which message it is, then the rest, each checked before the
        // next is taken.
        loop {
            let needed = self.needed(&self.buffer)?;
            let (Needed::Header(length) | Needed::Whole(length)) = needed;
            let missing = length - self.buffer.len();
            if missing == 0 {
                self.returned = true;
                return Ok(Some(Frame::Buffer));
            }
            if input.is_empty() {
                return Ok(None);
            }
            let (taken, rest) = input.split_at(missing.min(input.len()));
            self.buffer.extend_from_slice(taken);
            *input = rest;
        }
    }

    /// How many bytes the message that starts with `start` needs, as far as
    /// `start` tells, after checking the length it announces.
    fn needed(&self, start: &[u8]) -> Result<Needed, DecodeError> {
        let Some((prefix, body)) = start.split_first_chunk::<PREFIX>() else {
            return Ok(Needed::Header(PREFIX));
        };
        let length = u32::from_be_bytes(*prefix);
        if length == 0 {
            return Ok(Needed::Whole(PREFIX));
        }
        let limit = self.longest();
        if length > limit {
            return Err(DecodeError::TooLong {
                id: None,
                length,
                limit,
            });
        }
        let Some(&id) = body.first() else {
            return Ok(Needed::Header(PREFIX + 1));
        };
        self.check_length(id, length)?;
        // The limits keep `length` far below 4 GiB.
        Ok(Needed::Whole(PREFIX + length as usize))
    }

    /// The longest message of any kind, without its four length bytes.
    fn longest(&self) -> u32 {
        (PIECE_HEADER + BLOCK_SIZE)
            .max(1 + UNKNOWN_LIMIT)
            .max(1 + self.bitfield_limit)
            .max(2 + self.extended_limit)
    }

    /// Checks the announced length against what this kind of message may
    /// have. Both lengths count the byte with the id.
    fn check_length(&self, id: u8, length: u32) -> Result<(), DecodeError> {
        let (shortest, limit) = match id {
            id::CHOKE
            | id::UNCHOKE
            | id::INTERESTED
            | id::NOT_INTERESTED
            | id::HAVE_ALL
            | id::HAVE_NONE => (1, None),
            id::HAVE | id::SUGGEST | id::ALLOWED_FAST => (5, None),
            id::REQUEST | id::CANCEL | id::REJECT => (13, None),
            id::PORT => (3, None),
            id::BITFIELD => (1, Some(1 + self.bitfield_limit)),
            id::PIECE => (PIECE_HEADER, Some(PIECE_HEADER + BLOCK_SIZE)),
            id::EXTENDED => (2, Some(2 + self.extended_limit)),
            _ => (1, Some(1 + UNKNOWN_LIMIT)),
        };
        match limit {
            Some(limit) if length > limit => Err(DecodeError::TooLong {
                id: Some(id),
                length,
                limit,
            }),
            Some(_) if length >= shortest => Ok(()),
            None if length == shortest => Ok(()),
            _ => Err(DecodeError::WrongLength { id, length }),
        }
    }

    /// Heap memory the decoder holds, in bytes. At most twice the size of
    /// the longest message its limits allow, and little between messages.
    pub fn memory(&self) -> usize {
        self.buffer.capacity()
    }
}

/// What [`Decoder::needed`] can say about a message from its first bytes.
enum Needed {
    /// This many bytes, and then it can say more.
    Header(usize),
    /// This many bytes are the whole message.
    Whole(usize),
}

/// Where a whole message is.
enum Frame<'i> {
    /// In the input. Without the four length bytes.
    Input(&'i [u8]),
    /// In the decoder's buffer, with them.
    Buffer,
}

/// The bytes a torrent of `pieces` pieces needs for its bitfield: at most
/// 512 MiB, so it fits.
fn bitfield_bytes(pieces: u32) -> u32 {
    Bitfield::bytes_for(pieces) as u32
}

/// Reads a message from its bytes without the four of the length, which
/// [`Decoder::check_length`] has found right for its id.
fn parse(body: &[u8]) -> Message<'_> {
    let Some((&id, rest)) = body.split_first() else {
        return Message::KeepAlive;
    };
    let number =
        |at: usize| u32::from_be_bytes([rest[at], rest[at + 1], rest[at + 2], rest[at + 3]]);
    let block = || Block {
        index: number(0),
        begin: number(4),
        length: number(8),
    };
    match id {
        id::CHOKE => Message::Choke,
        id::UNCHOKE => Message::Unchoke,
        id::INTERESTED => Message::Interested,
        id::NOT_INTERESTED => Message::NotInterested,
        id::HAVE => Message::Have(number(0)),
        id::BITFIELD => Message::Bitfield(rest),
        id::REQUEST => Message::Request(block()),
        id::PIECE => Message::Piece {
            index: number(0),
            begin: number(4),
            data: &rest[8..],
        },
        id::CANCEL => Message::Cancel(block()),
        id::PORT => Message::Port(u16::from_be_bytes([rest[0], rest[1]])),
        id::SUGGEST => Message::Suggest(number(0)),
        id::HAVE_ALL => Message::HaveAll,
        id::HAVE_NONE => Message::HaveNone,
        id::REJECT => Message::Reject(block()),
        id::ALLOWED_FAST => Message::AllowedFast(number(0)),
        id::EXTENDED => Message::Extended {
            id: rest[0],
            payload: &rest[1..],
        },
        _ => Message::Unknown { id, payload: rest },
    }
}

/// Why a stream cannot be cut into messages any further. The connection
/// must be closed.
///
/// Lengths are as the protocol counts them: with the byte that says which
/// message it is, without the four of the length itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// A message is announced that is longer than we take.
    TooLong {
        /// Which message, or `None` if it was too long for any.
        id: Option<u8>,
        /// The length announced.
        length: u32,
        /// The most it may be.
        limit: u32,
    },
    /// A message is announced with a length its kind cannot have.
    WrongLength {
        /// Which message.
        id: u8,
        /// The length announced.
        length: u32,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong {
                id: None,
                length,
                limit,
            } => write!(
                f,
                "a peer announced a message of {length} bytes, and the longest may have {limit}"
            ),
            Self::TooLong {
                id: Some(id),
                length,
                limit,
            } => write!(
                f,
                "a peer announced a message of kind {id} with {length} bytes, and it may have {limit}"
            ),
            Self::WrongLength { id, length } => write!(
                f,
                "a peer announced a message of kind {id} with {length} bytes, which it cannot have"
            ),
        }
    }
}

impl std::error::Error for DecodeError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `bytes` in chunks of `size` and returns the messages, written
    /// out again, and the error that ended it.
    fn decode_all(
        mut decoder: Decoder,
        bytes: &[u8],
        size: usize,
    ) -> (Vec<u8>, Option<DecodeError>) {
        let mut out = Vec::new();
        for mut chunk in bytes.chunks(size) {
            loop {
                match decoder.decode(&mut chunk) {
                    Ok(Some(message)) => message.encode_into(&mut out),
                    Ok(None) => break,
                    Err(error) => {
                        assert_eq!(decoder.decode(&mut &b"\0\0\0\0"[..]), Err(error));
                        assert_eq!(decoder.memory(), 0);
                        return (out, Some(error));
                    }
                }
            }
            assert!(chunk.is_empty());
        }
        (out, None)
    }

    #[test]
    fn four_gigabytes_are_refused_from_the_length_alone() {
        let mut decoder = Decoder::new(Some(100));
        let refused = Err(DecodeError::TooLong {
            id: None,
            length: u32::MAX,
            limit: 2 + Decoder::DEFAULT_EXTENDED_LIMIT,
        });
        // Straight from the input, and byte by byte through the buffer.
        assert_eq!(decoder.clone().decode(&mut &[0xff; 4][..]), refused);
        for _ in 0..3 {
            assert_eq!(decoder.decode(&mut &[0xff][..]), Ok(None));
            assert!(decoder.memory() <= 8);
        }
        assert_eq!(decoder.decode(&mut &[0xff][..]), refused);
        assert_eq!(decoder.memory(), 0);
    }

    #[test]
    fn an_announced_length_allocates_nothing() {
        // The largest message there may be, of which one byte arrives.
        let mut decoder = Decoder::new(None);
        let start = [
            &(2 + Decoder::DEFAULT_EXTENDED_LIMIT).to_be_bytes()[..],
            &[20, 1],
        ]
        .concat();
        assert_eq!(decoder.decode(&mut &start[..]), Ok(None));
        assert!(decoder.memory() < 64, "{}", decoder.memory());
    }

    #[test]
    fn every_kind_has_its_own_limit() {
        let decoder = || Decoder::new(Some(100)).with_extended_limit(1000);
        // Kind, shortest, longest.
        let kinds = [
            (0u8, 1u32, 1u32),
            (1, 1, 1),
            (2, 1, 1),
            (3, 1, 1),
            (4, 5, 5),
            (5, 1, 1 + 13),
            (6, 13, 13),
            (7, 9, 9 + 16384),
            (8, 13, 13),
            (9, 3, 3),
            (13, 5, 5),
            (14, 1, 1),
            (15, 1, 1),
            (16, 13, 13),
            (17, 5, 5),
            (20, 2, 2 + 1000),
            (21, 1, 1 + 65536),
        ];
        for (id, shortest, longest) in kinds {
            for length in [
                1,
                2,
                3,
                4,
                5,
                6,
                9,
                12,
                13,
                14,
                15,
                shortest,
                longest,
                longest + 1,
            ] {
                let mut bytes = length.to_be_bytes().to_vec();
                bytes.push(id);
                bytes.resize(PREFIX + length as usize, 0);
                let fine = (shortest..=longest).contains(&length);
                for size in [bytes.len(), 1] {
                    let (out, error) = decode_all(decoder(), &bytes, size);
                    assert_eq!(
                        error.is_none(),
                        fine,
                        "kind {id}, {length} bytes: {error:?}"
                    );
                    assert_eq!(out == bytes, fine);
                }
                if !fine {
                    // Refused at the fifth byte already.
                    assert!(decoder().decode(&mut &bytes[..5]).is_err());
                }
            }
        }
    }

    #[test]
    fn the_bitfield_limit_follows_the_piece_count() {
        let bitfield = |length: u32| [&(1 + length).to_be_bytes()[..], &[5]].concat();
        let mut decoder = Decoder::new(None);
        assert_eq!(decoder.decode(&mut &bitfield(262_144)[..]), Ok(None));
        // The count arrives while a longer bitfield is on its way.
        decoder.set_pieces(80);
        assert_eq!(
            decoder.decode(&mut &[0][..]),
            Err(DecodeError::TooLong {
                id: Some(5),
                length: 262_145,
                limit: 11
            })
        );
        let mut decoder = Decoder::new(None);
        assert!(decoder.decode(&mut &bitfield(262_145)[..]).is_err());
        // A torrent with more pieces than that is no problem once it is known.
        let mut decoder = Decoder::new(Some(16_000_000));
        assert_eq!(decoder.decode(&mut &bitfield(2_000_000)[..]), Ok(None));
        // Nor is the largest number there is.
        assert_eq!(Decoder::new(Some(u32::MAX)).longest(), 1 + (1 << 29));
    }

    #[test]
    fn a_whole_message_is_borrowed_from_the_input() {
        let mut bytes = Vec::new();
        Message::Piece {
            index: 1,
            begin: 0,
            data: &[7; 16384],
        }
        .encode_into(&mut bytes);
        let mut decoder = Decoder::new(Some(2));
        let mut input = &bytes[..];
        let Ok(Some(Message::Piece { data, .. })) = decoder.decode(&mut input) else {
            panic!("not a piece");
        };
        assert!(std::ptr::eq(data, &bytes[13..]));
        assert_eq!(decoder.memory(), 0);
    }

    #[test]
    fn a_large_buffer_is_given_back() {
        let mut decoder = Decoder::new(Some(2));
        for (id, length, kept) in [(7, 9 + 16384, true), (20, 100_000u32, false)] {
            let mut bytes = length.to_be_bytes().to_vec();
            bytes.push(id);
            bytes.resize(PREFIX + length as usize, 0);
            for mut chunk in bytes.chunks(1000) {
                if let Some(message) = decoder.decode(&mut chunk).unwrap() {
                    assert_eq!(message.encoded_len(), bytes.len());
                }
            }
            assert!(decoder.memory() >= bytes.len());
            assert!(decoder.memory() <= 2 * bytes.len());
            assert_eq!(decoder.decode(&mut &[][..]), Ok(None));
            assert_eq!(decoder.memory() > 0, kept);
        }
    }

    #[test]
    fn the_extended_limit_has_a_limit() {
        let decoder = Decoder::new(None).with_extended_limit(u32::MAX);
        assert_eq!(decoder.longest(), 2 + Decoder::MAX_EXTENDED_LIMIT);
    }

    #[test]
    fn errors_say_what_was_announced() {
        let (_, error) = decode_all(Decoder::new(Some(8)), b"\0\0\0\x03\x05\0\0", 7);
        assert_eq!(
            error.unwrap().to_string(),
            "a peer announced a message of kind 5 with 3 bytes, and it may have 2"
        );
        let (_, error) = decode_all(Decoder::new(Some(8)), b"\0\0\0\x02\x00\0", 6);
        assert_eq!(
            error.unwrap().to_string(),
            "a peer announced a message of kind 0 with 2 bytes, which it cannot have"
        );
    }
}
