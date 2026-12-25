//! `.torrent` files (BEP 3, with the tracker tiers of BEP 12 and the web
//! seeds of BEP 19).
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

pub use error::{Error, PathProblem, Unsupported};
pub use info::{File, Info};
