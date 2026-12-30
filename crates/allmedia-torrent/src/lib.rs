//! BitTorrent: sessions that download and seed, and the parts they are made
//! of, each usable alone.
//!
//! Some parts do I/O. [`storage`] reads and writes files, with functions that
//! block. The sessions, the tracker client and the DHT on a socket use the
//! network and tokio; they are behind the cargo feature `net`, which is on by
//! default. Everything else works on bytes the caller already holds: it opens
//! no file, socket or clock. Without `net` nothing needs an async runtime, and
//! the crate depends only on `ring`, for SHA-1 and random numbers, and
//! `icu_normalizer`, to compare file names.
//!
//! - [`bencode`]: the encoding every BitTorrent structure uses. A decoder
//!   that borrows from its input and keeps the exact bytes of every value,
//!   and a canonical encoder.
//! - [`metainfo`]: `.torrent` files, single-file and multi-file, with
//!   tracker tiers and web seeds, and file paths that are safe to write to.
//! - [`magnet`]: magnet links, parsed and printed.
//! - [`tracker`]: what clients and trackers say to each other over HTTP and
//!   UDP, the order trackers are asked in, and with the feature `net` the
//!   `Announcer`, which does the asking.
//! - [`peer`]: the peer wire protocol (BEP 3) with the fast extension
//!   (BEP 6), the extension protocol (BEP 10) and metadata exchange (BEP 9),
//!   as messages and state without sockets.
//! - [`metadata`]: getting the info dictionary of a magnet link from peers,
//!   and giving it to others.
//! - [`pex`]: peers that tell each other of peers (BEP 11).
//! - [`dht`]: the distributed hash table (BEP 5), which finds peers without
//!   a tracker.
//! - [`picker`]: which block to ask which peer for.
//! - [`storage`]: pieces on disk. Which part of which file a block belongs
//!   to, writing and reading blocks, checking pieces, and finding out what is
//!   there already.
//! - `webseed`, with the feature `webseed`: web servers that have the files of
//!   a torrent (BEP 19). Where each file is there, what to ask for, and what
//!   an answer is worth.
//! - `session`, with the feature `net`: running torrents, which join the
//!   parts above.
//!
//! They share [`InfoHash`], the 20-byte name of a torrent, and [`PeerId`],
//! the 20-byte name of a client.
//!
//! ```
//! use allmedia_torrent::{Magnet, Metainfo};
//!
//! // A whole .torrent file: one file of 5 bytes and one tracker.
//! let bytes = b"d8:announce20:http://t.example/ann4:infod6:lengthi5e4:name5:a.txt\
//!     12:piece lengthi16384e6:pieces20:01234567890123456789ee";
//! let torrent = Metainfo::from_bytes(bytes)?;
//! assert_eq!(torrent.info().name(), "a.txt");
//!
//! // The same torrent as a magnet link, and back.
//! let link = torrent.magnet().to_string();
//! let magnet: Magnet = link.parse()?;
//! assert_eq!(magnet.info_hash(), torrent.info_hash());
//! assert_eq!(magnet.trackers(), ["http://t.example/ann"]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! All input is treated as hostile: decoding never panics, nesting is
//! bounded, lengths are checked before use, a torrent whose paths try to
//! leave its folder is refused, and no link in that folder is followed out of
//! it. See each module for what is accepted.

pub mod bencode;
pub mod dht;
mod info_hash;
pub mod magnet;
pub mod metadata;
pub mod metainfo;
pub mod peer;
mod peer_id;
pub mod pex;
pub mod picker;
#[cfg(feature = "net")]
pub mod session;
pub mod storage;
pub mod tracker;
#[cfg(feature = "webseed")]
pub mod webseed;

pub use info_hash::{InfoHash, ParseInfoHashError};
pub use magnet::Magnet;
pub use metainfo::{Info, Metainfo};
pub use peer_id::{NoRandomBytes, PeerId};

/// Runs the examples of the README as tests, so they cannot go stale. One of
/// them needs the feature `net`.
#[cfg(all(doctest, feature = "net"))]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
