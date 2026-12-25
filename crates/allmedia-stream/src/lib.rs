//! Brings an HLS stream's pieces to disk.
//!
//! This crate reads a stream's playlist and downloads its pieces into a
//! folder. It does not join them: what comes back is the list of files in
//! playback order, for a muxer to take from there.

mod container;
mod control;
mod disk;
mod error;
mod fetch;
mod limits;
mod pieces;
mod plan;
mod playlist;
mod request;
mod state;

pub use container::Container;
pub use control::{BoxFuture, Cancel, Decryptor, EncryptedPiece, Progress, ProgressFn, Throttle};
pub use error::{PieceError, PieceId, StreamError};
pub use fetch::{FetchOptions, Fetched, fetch};
pub use limits::Limits;
pub use plan::{AudioTrack, MasterPlan, MediaPlan, Plan, Resolution, Variant, plan};
pub use request::StreamRequest;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;
