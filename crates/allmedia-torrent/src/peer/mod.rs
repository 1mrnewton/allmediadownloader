//! The peer wire protocol: the handshake and the messages two clients
//! exchange (BEP 3, BEP 6, BEP 10). Bytes in, messages out, no I/O.

/// The size of a block, the unit pieces are asked for in: 16 KiB. Only the
/// last block of a piece may be smaller.
///
/// It is also the most a `piece` message may carry to us: we never ask for
/// more, and what nobody asked for is refused anyway.
pub const BLOCK_SIZE: u32 = 16 * 1024;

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
pub use handshake::{Handshake, HandshakeError, HandshakeReader, Reserved};
pub use message::{Block, Message};
pub use metadata::MetadataMessage;
