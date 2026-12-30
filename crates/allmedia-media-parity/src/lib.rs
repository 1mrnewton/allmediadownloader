//! One list of media jobs, run through every backend of `allmedia-media`, and
//! what comes out compared. Tests and their helpers only.
//!
//! - [`jobs`] has the list: what to do, what the output should be, and what a
//!   backend is known to get wrong.
//! - `webm` has those of WebM and Matroska files.
//! - [`sources`] lays out the files the jobs start from.
//! - [`suite`] runs the jobs and puts the table together.
//! - [`probe`] reads a media file with ffprobe.
//! - [`compare`] holds two files against each other.
//! - [`audio`] holds sound against each other that was encoded again.
//!
//! ```sh
//! cargo test -p allmedia-media-parity -- --nocapture
//! ```

pub mod audio;
pub mod compare;
pub mod jobs;
pub mod probe;
pub mod sources;
pub mod suite;
mod webm;
