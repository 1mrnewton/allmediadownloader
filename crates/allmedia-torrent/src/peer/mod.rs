//! The peer wire protocol: the handshake and the messages two clients
//! exchange (BEP 3, BEP 6, BEP 10). Bytes in, messages out, no I/O.

mod bitfield;
mod handshake;

pub use bitfield::{Bitfield, BitfieldError};
pub use handshake::{Handshake, HandshakeError, HandshakeReader, Reserved};
