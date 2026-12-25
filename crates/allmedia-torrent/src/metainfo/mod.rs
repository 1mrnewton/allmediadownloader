//! `.torrent` files (BEP 3, with the tracker tiers of BEP 12 and the web
//! seeds of BEP 19).
//!
//! [`Metainfo`] is the whole file. [`Info`] is its `info` dictionary, the
//! part that says what the torrent contains and that the info-hash names;
//! it can also be read on its own, which is how a download from a magnet
//! link gets it.
//!
//! # The info-hash
//!
//! It is the SHA-1 of the `info` dictionary **as its bytes stood in the
//! file**. The decoder hands those bytes back untouched, so a file whose
//! keys are out of order, or which has keys this crate knows nothing about,
//! still gets the hash every other client gives it.
//!
//! # What is checked
//!
//! Inside `info`, everything: the piece length is positive, `pieces` is a
//! whole number of 20-byte hashes and exactly as many as the lengths need,
//! no length is negative and their sum fits in 64 bits, there is at least
//! one file, and the torrent is either one file or a list of files. A
//! version 2 torrent without version 1 hashes is [`Unsupported`]; a hybrid
//! one is read as version 1.
//!
//! Around `info` the keys are hints (trackers, web seeds, a comment), and
//! one that is malformed is skipped instead of failing the file.
//!
//! # Text
//!
//! BEP 3 says text is UTF-8. Older torrents hold names in other encodings,
//! and some carry a second key with the UTF-8 form: `name.utf-8` beside
//! `name`, `path.utf-8` beside `path`. That form is used when it is there
//! and is valid UTF-8. Otherwise the plain key is read, and any bytes that
//! are not UTF-8 become U+FFFD, the replacement character: such a name is
//! only good for showing, but nothing else depends on it. The info-hash and
//! the piece hashes are taken from the bytes, so the torrent stays the same
//! torrent and downloads.
//!
//! # Paths
//!
//! The name of a torrent and the paths of its files come from whoever made
//! the torrent, and a careless join would let them write anywhere on the
//! disk. Two things are done about that.
//!
//! A torrent is **refused** if its name or any part of a file's path is
//! empty, is `.` or `..`, holds a `/` or a `\` (on every system, so a
//! torrent means the same everywhere), is a drive such as `C:`, or holds a
//! NUL byte. A path with no parts and a path starting with an empty part
//! (an absolute path, split) are refused as well. See [`PathProblem`].
//!
//! What is left is **made safe** by [`Info::safe_path`], the only path that
//! should reach the disk: characters Windows refuses (`< > : " | ? *`) and
//! control characters become `_`, so do dots and spaces at the end of a
//! name, and names Windows keeps for devices (`CON`, `NUL`, `COM1` ...) get
//! a `_` in front. The rules are the same on every system. A torrent is
//! refused if two of its files would land on the same safe path, or if one
//! file's path is a folder in another's ([`Error::PathConflict`]).
//!
//! Not covered here, because it depends on the disk: names that differ only
//! in letter case, and names too long for the file system.

mod error;
mod info;
mod path;
mod torrent;

pub use error::{Error, PathProblem, Unsupported};
pub use info::{File, Info};
pub use torrent::Metainfo;
