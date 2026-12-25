//! Bencode, the encoding of every BitTorrent structure (BEP 3).
//!
//! Four kinds of value: integers (`i42e`), byte strings (`4:spam`), lists
//! (`l...e`) and dictionaries with byte-string keys (`d...e`).
//!
//! # Hostile input
//!
//! The decoder reads bytes from strangers, so it never panics and never
//! trusts a number in the data:
//!
//! - a string length is checked against the bytes that are left before
//!   anything is done with it, and strings are borrowed, never copied;
//! - integers are `i64` and anything larger is an error, not a wrap-around;
//! - lists and dictionaries may be nested [`MAX_DEPTH`] deep, no further.

mod decode;
mod error;
mod value;

pub use decode::{decode, decode_prefix};
pub use error::{Error, ErrorKind};
pub use value::{Kind, Value};

/// How deep lists and dictionaries may be nested: a value may sit inside at
/// most this many of them.
///
/// A `.torrent` file needs five levels. The limit keeps the decoder, and any
/// code that walks its result, from running out of stack on input made of
/// nothing but `l` bytes.
pub const MAX_DEPTH: usize = 100;
