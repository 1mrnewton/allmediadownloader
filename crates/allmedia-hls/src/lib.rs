//! An HLS playlist parser: the text of an `.m3u8` in, typed data out.
//!
//! Written from RFC 8216. This crate does no I/O and has no async code: the
//! caller fetches the playlist and hands over its text and the URL it came
//! from.

mod attributes;
mod error;
mod key;
mod master;
mod media;

pub use attributes::{AttributeList, AttributeValue, Resolution};
pub use error::HlsError;
pub use key::{DrmSystem, Key, KeyMethod, Protection, default_iv};
pub use master::{IFrameVariant, MasterPlaylist, MediaType, Rendition, Variant, VariantRenditions};
pub use media::{Aes128, ByteRange, Map, MediaPlaylist, PlaylistType, Segment};
