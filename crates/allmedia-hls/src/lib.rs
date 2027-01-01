//! An HLS playlist parser: the text of an `.m3u8` in, typed data out. And the
//! decryption of ordinary AES-128 segments, whose key is served openly.
//!
//! Written from RFC 8216. This crate does no I/O and has no async code: the
//! caller fetches the playlist and hands over its text and the URL it came
//! from. Every link in the result is resolved against that URL.
//!
//! ```
//! use allmedia_hls::{Playlist, Url, parse};
//!
//! let text = "#EXTM3U\n\
//!     #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720,CODECS=\"avc1.64001f,mp4a.40.2\"\n\
//!     720p/index.m3u8\n";
//! let base = Url::parse("https://media.example/show/master.m3u8")?;
//!
//! match parse(text, &base)? {
//!     Playlist::Master(master) => {
//!         let variant = &master.variants[0];
//!         assert_eq!(variant.uri.as_str(), "https://media.example/show/720p/index.m3u8");
//!         assert_eq!(variant.codecs, ["avc1.64001f", "mp4a.40.2"]);
//!     }
//!     Playlist::Media(media) => println!("{} segments", media.segments.len()),
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What is refused, and what is let through
//!
//! Real playlists are sloppy, so the parser is strict only where a mistake
//! would end in wrong bytes on disk. This is every refusal:
//!
//! - **Not a playlist**: text that does not start with `#EXTM3U`; a header
//!   with nothing after it that tells the kind; master and media tags in one
//!   playlist.
//! - **Links**: a segment or variant whose link is missing; a link no tag
//!   introduces; a link that cannot be resolved, for a segment, a variant, a
//!   rendition, an `EXT-X-MAP` or an AES-128 key.
//! - **`EXTINF`**: a duration that is not a number of seconds.
//! - **`EXT-X-BYTERANGE`**: anything but `length[@offset]` in whole numbers;
//!   a range that ends past what 64 bits can count; no offset, when an
//!   earlier segment is a range of the same file and the segment just before
//!   is not.
//! - **`EXT-X-MAP`**: no `URI`; a `BYTERANGE` that is not `length[@offset]`
//!   or ends past 64 bits; an AES-128 key in force that has no `IV`.
//! - **`EXT-X-KEY`**: no `METHOD`; an AES-128 key with no `URI`, or with an
//!   `IV` that is not a 128-bit hexadecimal number; more than
//!   [`Limits::MAX_KEYS_PER_SEGMENT`] key formats in force at once.
//! - **`EXT-X-MEDIA-SEQUENCE`, `EXT-X-DISCONTINUITY-SEQUENCE`**: a value
//!   that is not a whole number of at most 64 bits; segment numbers that run
//!   past 64 bits.
//! - **Size**: more than [`Limits::max_segments`] segments; more than
//!   [`Limits::max_entries`] variants, I-frame variants, renditions and
//!   session keys together.
//!
//! Everything else is let through:
//!
//! - **Read as if it were right**: a byte-order mark, CRLF or LF line ends,
//!   blank lines, comments, spaces around lines, tags in any order, tags and
//!   attributes this crate does not know.
//! - **Read as absent**: descriptive values that are missing or malformed (a
//!   `BANDWIDTH` that is not a number), and what cannot be read in a DRM
//!   key, which is only reported and never used.
//! - **Left out, the rest of the playlist is read**: a rendition without
//!   `TYPE` or `GROUP-ID`, an I-frame variant without a link that resolves,
//!   and a session key that cannot be read. No download depends on any of
//!   them.
//!
//! The parser never panics, whatever the text. It never sizes an allocation
//! from a number in the text, and [`Limits`] bounds how much it keeps.
//!
//! # Protection
//!
//! [`MediaPlaylist::protection`] and [`MasterPlaylist::protection`] say
//! whether a stream is clear, encrypted the ordinary way (AES-128 with a key
//! any player downloads) or under DRM. For an AES-128 segment,
//! [`Segment::aes128`] gives the key link and the IV; for a stream under DRM
//! there is nothing but the name of the system.
//!
//! An initialization section has keys of its own, those in force where its
//! `EXT-X-MAP` stands: [`Map::protection`] and [`Map::aes128`]. A key written
//! after the map encrypts the segments and leaves the section clear.
//!
//! # Decryption
//!
//! [`AesKey`] is made from what the key link returned, and a [`Decrypter`]
//! turns a segment into plain media, chunk by chunk, with the IV the playlist
//! gives. [`decrypt`] does the same for data in memory.
//!
//! ```
//! use allmedia_hls::{AesKey, Decrypter, Playlist, Url, parse};
//!
//! let text = r#"#EXTM3U
//! #EXT-X-TARGETDURATION:4
//! #EXT-X-MEDIA-SEQUENCE:120
//! #EXT-X-KEY:METHOD=AES-128,URI="keys/a.bin"
//! #EXTINF:4.0,
//! segment-120.ts
//! #EXT-X-ENDLIST
//! "#;
//! let base = Url::parse("https://media.example/show/720p/index.m3u8")?;
//! let Playlist::Media(media) = parse(text, &base)? else {
//!     return Err("expected a media playlist".into());
//! };
//! let segment = &media.segments[0];
//! let aes = segment.aes128().ok_or("the segment is not AES-128")?;
//!
//! // Your HTTP client's part: fetch the key from `aes.key_uri` and the segment
//! // from `segment.uri`. These are made up.
//! let key = AesKey::from_response(b"made-up-key-0001")?;
//! let encrypted = [
//!     0x07, 0x2b, 0xa0, 0xa0, 0x10, 0x1d, 0x3d, 0x5a, 0x44, 0xc3, 0x1b, 0xd5, 0x0c, 0xa7, 0x60, 0xf1,
//!     0xcd, 0x16, 0xce, 0x48, 0xe6, 0xe5, 0xcf, 0x22, 0x1e, 0x0a, 0x98, 0xa8, 0x5d, 0x6e, 0x0e, 0xda,
//!     0x0c, 0x1d, 0xd5, 0x90, 0xd9, 0x82, 0x35, 0x9f, 0x66, 0xa6, 0x1f, 0x56, 0x31, 0x9b, 0xc4, 0x11,
//! ];
//!
//! let mut decrypter = Decrypter::new(&key, aes.iv);
//! let mut plain = Vec::new();
//! for chunk in encrypted.chunks(20) {
//!     decrypter.update(chunk, &mut plain);
//! }
//! decrypter.finish(&mut plain)?;
//! assert_eq!(plain, b"The first segment, in the clear.");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! This is for `METHOD=AES-128` with the default key format and nothing
//! else. No function here takes a DRM system's key format, license or key
//! link, and none decrypts single samples (`SAMPLE-AES`). `aes128()` returns
//! `None` for all of these, so they never get as far as a decrypter.
//!
//! The cipher is not meant for secrets: how long it takes depends on the key
//! and the data. The key of an ordinary HLS stream is no secret.

mod aes;
mod attributes;
mod decrypt;
mod error;
mod key;
mod master;
mod media;
mod parser;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;

pub use attributes::{AttributeList, AttributeValue, Resolution};
pub use decrypt::{AesKey, DecryptError, Decrypter, KeyError, Padding, decrypt};
pub use error::HlsError;
pub use key::{DrmSystem, Key, KeyMethod, Protection, default_iv};
pub use master::{IFrameVariant, MasterPlaylist, MediaType, Rendition, Variant, VariantRenditions};
pub use media::{Aes128, ByteRange, Map, MediaPlaylist, PackedAudio, PlaylistType, Segment};

/// A parsed playlist: one of the two kinds HLS has.
#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    /// A list of qualities, each with its own media playlist.
    Master(MasterPlaylist),
    /// A list of segments.
    Media(MediaPlaylist),
}

impl Playlist {
    /// The master playlist, if this is one.
    pub fn as_master(&self) -> Option<&MasterPlaylist> {
        match self {
            Self::Master(master) => Some(master),
            Self::Media(_) => None,
        }
    }

    /// The media playlist, if this is one.
    pub fn as_media(&self) -> Option<&MediaPlaylist> {
        match self {
            Self::Media(media) => Some(media),
            Self::Master(_) => None,
        }
    }

    /// What the playlist says about protection: its session keys for a
    /// master playlist, its keys for a media playlist.
    pub fn protection(&self) -> Protection {
        match self {
            Self::Master(master) => master.protection(),
            Self::Media(media) => media.protection(),
        }
    }
}

/// How much of a playlist the parser keeps before it gives up.
///
/// Each kept segment costs a resolved link, so a playlist's size in memory
/// is a multiple of its size as text. The limits keep a hostile or broken
/// playlist from turning into a very large one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The most segments a media playlist may have. The default is 100 000:
    /// almost a week of six-second segments, far past any real stream.
    pub max_segments: usize,
    /// The most variants, I-frame variants, renditions and session keys a
    /// master playlist may have, counted together. The default is 10 000.
    pub max_entries: usize,
}

impl Limits {
    /// The most keys that may apply to one segment at the same time (one per
    /// key format). Past it the playlist is refused. Real playlists use up
    /// to four: an ordinary key and one for each DRM system.
    pub const MAX_KEYS_PER_SEGMENT: usize = 8;
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_segments: 100_000,
            max_entries: 10_000,
        }
    }
}

/// Parses the text of a playlist that was fetched from `base`.
///
/// The tags decide whether it is a master or a media playlist. Links are
/// resolved against `base`: relative paths, absolute paths and full links
/// all work, and query strings are kept. Uses the default [`Limits`].
///
/// # Errors
///
/// See [`HlsError`] and the crate documentation for what is refused.
pub fn parse(text: &str, base: &Url) -> Result<Playlist, HlsError> {
    parse_with(text, base, &Limits::default())
}

/// [`parse`] with limits of the caller's choosing.
///
/// # Errors
///
/// See [`HlsError`] and the crate documentation for what is refused.
pub fn parse_with(text: &str, base: &Url, limits: &Limits) -> Result<Playlist, HlsError> {
    parser::parse(text, base, limits)
}

/// The examples in the README are compiled and run with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
