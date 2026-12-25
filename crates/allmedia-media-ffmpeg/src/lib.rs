//! A media backend that runs an installed ffmpeg as a separate process.

#![allow(dead_code)] // while the parts are put together

mod encoders;
mod kind;
mod language;
mod log;
mod look;
mod support;
mod version;

pub use version::Version;
