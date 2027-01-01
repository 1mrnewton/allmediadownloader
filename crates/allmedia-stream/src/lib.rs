//! Brings the pieces of an HLS or DASH stream to disk.
//!
//! This crate reads a stream's playlist or manifest and downloads its pieces
//! into a folder: the initialization section and every segment, several at a
//! time, each under a temporary name until it is complete. It does not join
//! them: what comes back is the list of files in playback order, for a muxer
//! to take from there.
//!
//! - [`plan`] fetches one playlist and says what it is. A master playlist
//!   comes back as its variants and audio tracks, with absolute links.
//! - [`fetch`] downloads every piece of a media playlist into a folder and
//!   returns a [`Fetched`]. A fetch into a folder an earlier one left asks
//!   only for what is missing.
//! - [`dash`] does both for a DASH manifest: [`dash::plan`] lists its tracks
//!   and [`dash::fetch`] downloads one.
//! - [`holds`] and [`dash::holds`] tell whether a link from somewhere else
//!   leads to the stream whose pieces are in a folder.
//!
//! [`FetchOptions`] holds what can be changed: how many pieces at a time,
//! the retries, the [`Limits`], a [`ProgressFn`], a [`Cancel`], a
//! [`Throttle`] and a [`Decryptor`].
//!
//! A live stream, an encrypted stream and a stream under DRM each end in
//! their own [`StreamError`] before a piece is asked for.
//!
//! ```no_run
//! use std::path::Path;
//!
//! use allmedia_net::{Net, NetConfig};
//! use allmedia_stream::{FetchOptions, StreamRequest, Url, fetch};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let net = Net::new(&NetConfig::default())?;
//! let link = Url::parse("https://media.example/show/720p/index.m3u8")?;
//! let request = StreamRequest::new(link);
//! let fetched = fetch(&net, &request, Path::new("show-720p"), &FetchOptions::default()).await?;
//! println!("{} segments, {:?}", fetched.segments.len(), fetched.container);
//! # Ok(()) }
//! ```
//!
//! The crate needs a tokio runtime. It keeps no global state and installs
//! no logger.

pub mod aes;
mod answer;
mod aside;
mod connections;
mod container;
mod control;
mod crowd;
pub mod dash;
mod disk;
mod error;
mod estimate;
mod fetch;
mod folder;
mod limits;
mod packed;
mod parts;
mod pieces;
mod plan;
mod playlist;
mod queue;
mod request;
mod same;
mod sizes;
mod state;
mod work;

pub use connections::{Connections, Taken};
pub use container::Container;
pub use control::{
    BoxFuture, Cancel, Decryptor, EncryptedPiece, NoRoom, Progress, ProgressFn, Room, Throttle,
};
pub use error::{PieceError, PieceId, StreamError};
pub use fetch::{FetchOptions, Fetched, Kept, PeriodTimes, fetch, kept};
pub use limits::Limits;
pub use packed::{Holds, PackedFrame, PackedSegment, mp3_side};
pub use plan::{AudioTrack, MasterPlan, MediaPlan, Plan, Resolution, Variant, plan};
pub use request::StreamRequest;
pub use same::{Held, holds};
pub use sizes::{Estimate, Sizes};

pub use allmedia_hls::PackedAudio;

/// The URL type of this crate's API, from the `url` crate.
pub use url::Url;

/// The server of the tests in `tests/`, for those that need to see inside.
#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

/// The example in the README is compiled with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
