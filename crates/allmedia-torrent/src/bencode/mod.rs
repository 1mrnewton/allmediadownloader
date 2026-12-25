//! Bencode, the encoding of every BitTorrent structure (BEP 3).
//!
//! Four kinds of value: integers (`i42e`), byte strings (`4:spam`), lists
//! (`l...e`) and dictionaries with byte-string keys (`d...e`).
//!
//! [`decode`] reads bytes into a [`Value`] that borrows from them and keeps
//! the exact bytes of every value. [`Item`] is the owned counterpart for
//! building data, and [`encode`] writes it canonically.
//!
//! ```
//! use allmedia_torrent::bencode::{self, Item};
//!
//! let bytes = Item::dict([("cow", Item::from("moo")), ("legs", Item::from(4))]).encode();
//! assert_eq!(bytes, b"d3:cow3:moo4:legsi4ee");
//!
//! let value = bencode::decode(&bytes).unwrap();
//! assert_eq!(value.get("cow").and_then(|v| v.as_str()), Some("moo"));
//! assert_eq!(value.get("legs").and_then(|v| v.as_int()), Some(4));
//! assert_eq!(value.get("legs").unwrap().raw(), b"i4e");
//! ```
//!
//! # Hostile input
//!
//! The decoder reads bytes from strangers, so it never panics and never
//! trusts a number in the data:
//!
//! - a string length is checked against the bytes that are left before
//!   anything is done with it, and strings are borrowed, never copied;
//! - integers are `i64` and anything larger is an error, not a wrap-around;
//! - lists and dictionaries may be nested [`MAX_DEPTH`] deep, no further;
//! - lists and dictionaries grow one item at a time as items are read, so
//!   memory use is a fixed multiple of the input size at worst (a few dozen
//!   bytes per input byte, reached only by input made of empty values) and
//!   never follows a number read from the data.
//!
//! # What is accepted
//!
//! Integers and lengths must be written the one way BEP 3 allows: no leading
//! zeros, no `-0`. Dictionary keys must be byte strings and each key may
//! appear once. Keys out of order are accepted, because such files exist
//! and their bytes are kept as they are; see [`Dict`].

mod decode;
mod encode;
mod error;
mod value;

pub use decode::{decode, decode_prefix};
pub use encode::{Item, encode};
pub use error::{Error, ErrorKind};
pub use value::{Dict, Kind, Value};

/// How deep lists and dictionaries may be nested: a value may sit inside at
/// most this many of them.
///
/// A `.torrent` file needs five levels. The limit keeps the decoder, and any
/// code that walks its result, from running out of stack on input made of
/// nothing but `l` bytes: the decoder calls itself once per level, and at
/// the limit decoding, copying, encoding and debug-printing a value together
/// fit in 512 KiB of stack (a test holds them to that).
pub const MAX_DEPTH: usize = 100;
