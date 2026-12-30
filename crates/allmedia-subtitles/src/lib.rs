//! Subtitle text.

mod error;
mod model;
mod scan;
mod sink;

pub use error::{At, Error, ErrorKind, Place};
pub use model::{Cue, Span, Style, Text, Track};
pub use sink::Limits;

use sink::Sink;

/// What was read: the track, and how much of the file is not in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Subtitles {
    /// The cues.
    pub track: Track,
    /// How many cues could not be read and are missing: their times are
    /// unreadable or in the wrong order, or they are cut off.
    pub left_out: usize,
    /// Where the first of them is.
    pub first_left_out: Option<Place>,
    /// How many cues of a joined track are over before the first picture. They
    /// are not in the track, and nothing is wrong with them.
    pub before_start: usize,
}

fn read(
    limits: &Limits,
    reader: impl FnOnce(&mut Sink) -> Result<(), Error>,
) -> Result<Subtitles, Error> {
    let mut sink = Sink::new(limits);
    reader(&mut sink)?;
    Ok(sink.finish())
}

/// The examples in the README are compiled and run with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
