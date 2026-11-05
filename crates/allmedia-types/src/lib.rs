//! Plain data types for media downloaders and extractors.
//!
//! Used by All Media Downloader, but usable on their own: any extractor or
//! downloader can produce and consume these types.
//!
//! This crate does no I/O and has no async code. It only defines the shapes
//! that move between the engine, the extractors, the store and the UIs, so
//! everything here is `Clone + Serialize + Deserialize`.

mod ids;
mod job;
mod media;

pub use ids::JobId;
pub use job::{JobKind, JobState, Progress, Segment};
pub use media::{
    Author, Format, FormatKind, MediaInfo, Playlist, PlaylistEntry, Protocol, Subtitle, Thumbnail,
};

/// HTTP headers as plain strings, ordered so serialized output is stable.
pub type Headers = std::collections::BTreeMap<String, String>;
