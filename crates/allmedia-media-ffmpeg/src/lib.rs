//! A media backend that runs an installed ffmpeg as a separate process.

#![allow(dead_code)] // while the parts are put together

mod check;
mod encoders;
mod kind;
mod language;
mod log;
mod look;
mod plan;
mod process;
mod scratch;
mod support;
mod version;

pub use version::Version;
