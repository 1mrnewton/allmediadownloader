//! Brings an HLS stream's pieces to disk.
//!
//! This crate reads a stream's playlist and downloads its pieces into a
//! folder. It does not join them: what comes back is the list of files in
//! playback order, for a muxer to take from there.

mod error;

pub use error::{PieceError, PieceId, StreamError};
