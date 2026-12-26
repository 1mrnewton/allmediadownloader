//! The peer wire protocol: the handshake and the messages two clients
//! exchange (BEP 3), the fast extension (BEP 6), the extension protocol
//! (BEP 10) and the messages by which peers hand over a torrent's info
//! dictionary (BEP 9).
//!
//! Bytes in, messages out. Nothing here opens a socket, reads a clock or
//! decides anything: the caller owns the connection, its timeouts, and the
//! choice of what to ask for and whom to serve.
//!
//! In the order a connection needs them:
//!
//! 1. [`Handshake`] is what each side sends first, and [`HandshakeReader`]
//!    reads the other side's. The caller compares the info-hash.
//! 2. [`Decoder`] cuts the bytes that follow into [`Message`]s, and
//!    [`Message::encode_into`] writes them.
//! 3. [`Connection`] takes every message in both directions, keeps the state
//!    they add up to, and says what is not allowed. What the peer sent
//!    comes out as an [`Event`].
//! 4. [`ExtendedHandshake`] tells which extensions the peer speaks, and
//!    [`MetadataMessage`] is the first of them.
//!
//! Beside them stand [`Bitfield`], for the pieces someone has, and
//! [`allowed_fast_set`], for the pieces to give a newcomer.
//!
//! ```
//! use allmedia_torrent::peer::{
//!     Connection, Decoder, Event, Handshake, HandshakeReader, Message, Reserved,
//! };
//! use allmedia_torrent::{InfoHash, PeerId};
//!
//! let pieces = 8;
//! let ours = Handshake {
//!     reserved: Reserved::NONE.with_extension_protocol().with_fast(),
//!     info_hash: InfoHash::of(b"the info dictionary"),
//!     peer_id: PeerId::with_suffix(*b"abcdefghijkl"),
//! };
//! // To the socket goes ours.to_bytes(). From the socket, in one read:
//! let theirs = Handshake { peer_id: PeerId::with_suffix(*b"mnopqrstuvwx"), ..ours };
//! let mut received = theirs.to_bytes().to_vec();
//! Message::HaveAll.encode_into(&mut received);
//! Message::Unchoke.encode_into(&mut received);
//!
//! let mut input = &received[..];
//! let mut reader = HandshakeReader::new();
//! let theirs = reader.read(&mut input)?.expect("it was in the first read");
//! assert_eq!(theirs.info_hash, ours.info_hash);
//!
//! let mut decoder = Decoder::new(Some(pieces));
//! let mut connection = Connection::new(ours.reserved, theirs.reserved, Some(pieces));
//! let mut to_send = Vec::new();
//! while let Some(message) = decoder.decode(&mut input)? {
//!     match connection.receive(message)? {
//!         Event::Pieces => {
//!             let answer = Message::Interested;
//!             connection.send(&answer)?;
//!             answer.encode_into(&mut to_send);
//!         }
//!         Event::Unchoked => { /* time to ask for blocks */ }
//!         _ => {}
//!     }
//! }
//! assert!(connection.peer_pieces().is_some_and(|pieces| pieces.is_all()));
//! assert!(!connection.is_choked_by_peer());
//! assert_eq!(to_send, b"\0\0\0\x01\x02");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Hostile input
//!
//! A peer is a stranger, so nothing it sends makes this code panic, and no
//! number it sends decides how much memory is taken: a length is compared
//! with a limit before anything is stored, buffers grow with the bytes that
//! arrive, and every list a peer can add to has an end. [`Decoder`] and
//! [`Connection`] name their limits.
//!
//! What this module cannot check, because it does not know the length of a
//! piece, is whether a block ends within its piece. That is for the code
//! that reads and writes pieces, before it does either.

mod allowed_fast;
mod bitfield;
mod connection;
mod decoder;
mod extension;
mod handshake;
mod message;
mod metadata;

pub use allowed_fast::{ALLOWED_FAST_COUNT, allowed_fast_set};
pub use bitfield::{Bitfield, BitfieldError};
pub use connection::{Connection, Event, Violation};
pub use decoder::{DecodeError, Decoder};
pub use extension::{ExtendedHandshake, ExtensionError, Extensions};
pub(crate) use extension::{byte_string, for_each_entry};
pub use handshake::{Handshake, HandshakeError, HandshakeReader, Reserved};
pub use message::{Block, Message};
pub use metadata::MetadataMessage;

/// The size of a block, the unit pieces are asked for in: 16 KiB. Only the
/// last block of a piece may be smaller.
///
/// It is also the most a `piece` message may carry to us: we never ask for
/// more, and what nobody asked for is refused anyway.
pub const BLOCK_SIZE: u32 = 16 * 1024;
