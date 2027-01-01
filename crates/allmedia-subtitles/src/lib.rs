//! Subtitle text: WebVTT, SRT and TTML in, one kind of [`Track`] out, and from
//! there WebVTT and SRT. And the pieces of a segmented track, as HLS and DASH
//! serve them, joined into one.
//!
//! This crate does no I/O and has no async code: the caller fetches the files
//! and hands over their text, or their bytes when they are MP4.
//!
//! ```
//! use allmedia_subtitles::read_srt;
//!
//! let text = "1\n00:00:01,000 --> 00:00:02,500\n{\\an8}Who's <i>there?</i>\n";
//! let subtitles = read_srt(text)?;
//! assert_eq!(subtitles.left_out, 0);
//! assert_eq!(
//!     subtitles.track.to_webvtt(),
//!     "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\nWho's <i>there?</i>\n"
//! );
//! # Ok::<(), allmedia_subtitles::Error>(())
//! ```
//!
//! - [`read_webvtt`], [`read_srt`] and [`read_ttml`] read a file.
//! - [`Joiner`] puts the pieces of a track together, [`Clock`] says what the
//!   times in them mean, and [`Mp4Track`] is needed for pieces in MP4.
//! - [`Track::to_webvtt`] and [`Track::to_srt`] write a file. Read again, it
//!   gives the same track, but for the speakers, which SRT has no place for,
//!   and as long as no cue is longer than [`Limits::max_cue_bytes`] in the way
//!   it is written.
//!
//! # Files you do not trust
//!
//! A cue that cannot be read is left out and counted in
//! [`Subtitles::left_out`]. A file is refused only when it is something else
//! or passes one of the [`Limits`], and the [`Error`] says where. Nothing
//! panics, whatever the file, nothing calls itself, and the work grows only
//! with the length of the file. One damaged mark never takes other cues with
//! it.
//!
//! The README lists the damage that is not undone, every refusal, and what is
//! not kept: above all where a cue is on the screen, and its colours.

mod error;
#[cfg(test)]
mod hostile;
mod join;
mod model;
mod mp4;
mod scan;
mod sink;
mod srt;
mod ttml;
mod webvtt;
mod write;
mod xml;

pub use error::{At, Error, ErrorKind, Place};
pub use join::{Clock, Joiner};
pub use model::{Cue, Span, Style, Text, Track};
pub use mp4::Mp4Track;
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

/// Reads a WebVTT file with the default [`Limits`].
///
/// An `X-TIMESTAMP-MAP` in it is passed over: it only means something for a
/// piece of a track, which goes to a [`Joiner`].
///
/// # Errors
///
/// When the text does not begin with `WEBVTT`, or a limit is passed.
pub fn read_webvtt(text: &str) -> Result<Subtitles, Error> {
    read_webvtt_with(text, &Limits::default())
}

/// [`read_webvtt`] with limits of the caller's choosing.
///
/// # Errors
///
/// As [`read_webvtt`].
pub fn read_webvtt_with(text: &str, limits: &Limits) -> Result<Subtitles, Error> {
    read(limits, |sink| webvtt::read(text, sink).map(|_| ()))
}

/// Reads an SRT file with the default [`Limits`].
///
/// # Errors
///
/// When the text has words but nowhere two times, or a limit is passed. An
/// empty text is an empty track.
pub fn read_srt(text: &str) -> Result<Subtitles, Error> {
    read_srt_with(text, &Limits::default())
}

/// [`read_srt`] with limits of the caller's choosing.
///
/// # Errors
///
/// As [`read_srt`].
pub fn read_srt_with(text: &str, limits: &Limits) -> Result<Subtitles, Error> {
    read(limits, |sink| srt::read(text, sink))
}

/// Reads a TTML file, also known as DFXP, with the default [`Limits`].
///
/// # Errors
///
/// When the text has no `tt` element, or a limit is passed.
pub fn read_ttml(text: &str) -> Result<Subtitles, Error> {
    read_ttml_with(text, &Limits::default())
}

/// [`read_ttml`] with limits of the caller's choosing.
///
/// # Errors
///
/// As [`read_ttml`].
pub fn read_ttml_with(text: &str, limits: &Limits) -> Result<Subtitles, Error> {
    read(limits, |sink| ttml::read(text, ttml::Within::File, sink))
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
