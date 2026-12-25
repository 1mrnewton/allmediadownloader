//! The peer wire protocol: the handshake and the messages two clients
//! exchange (BEP 3, BEP 6, BEP 10). Bytes in, messages out, no I/O.

mod handshake;

pub use handshake::{Handshake, HandshakeError, HandshakeReader, Reserved};
