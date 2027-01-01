//! The small rules for an app's own files, each in one place:
//!
//! - [`private`]: folders and files that only their owner can read
//! - [`replace`]: a file written whole or not at all, and renames that wait for
//!   whoever holds a file on Windows
//! - [`small`]: a file read up to a limit
//! - [`same`]: whether two names, or an open file and a name, are one file
//! - [`places`]: where All Media Downloader keeps its data and saves downloads
//!
//! Everything here waits for the disk.

pub mod places;
pub mod private;
pub mod replace;
pub mod same;
pub mod small;

#[cfg(test)]
mod testing;

/// The example in the README is compiled with the tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
