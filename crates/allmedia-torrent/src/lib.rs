//! BitTorrent data formats, with no I/O.
//!
//! Everything here works on bytes the caller already holds: nothing opens a
//! file, a socket or a clock, and nothing needs an async runtime.

pub mod bencode;
mod info_hash;
pub mod magnet;
pub mod metainfo;

pub use info_hash::{InfoHash, ParseInfoHashError};
