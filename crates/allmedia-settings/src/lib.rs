//! The app's settings as plain data, and the rules that belong to them. There
//! is no I/O here, no clock and no state.
//!
//! - [`Settings`] holds every setting as a field of [`Values`]. It is changed
//!   by one [`Change`] at a time, which is checked, and it is written and read
//!   as JSON.
//! - [`Category`] says which files go to which folder, and [`category_of`]
//!   which one counts. [`read_name`], [`read_types`] and [`read_sites`] read
//!   what a user types.
//! - [`Slot`] is a time at which downloads run. [`slot_at`] says what counts at
//!   a [`Moment`], and [`next_change`] for how long.
//! - [`read_command`] takes the command apart that is to follow a download.
//!
//! The README has an example, the form of the JSON and what a caller of the
//! schedule has to do about summer time.

#![warn(missing_docs)]

mod categories;
mod check;
mod command;
mod json;
mod schedule;
mod settings;
mod values;

pub use categories::{
    Category, FileKind, OTHER, category_of, matches_line, moved, read_name, read_sites, read_types,
    standard,
};
pub use check::Invalid;
pub use command::read_command;
pub use json::Problem;
pub use schedule::{DAY_NAMES, Days, Moment, Slot, Time, clash, next_change, slot_at, slower};
pub use settings::Settings;
pub use values::{
    AskQuality, CONNECTIONS, Change, DOWNLOADS_AT_ONCE, Density, Field, LINES, Limit,
    MAX_CATEGORIES, MAX_TIMES, OnClose, PORTS, Quality, RATIO, RatioLimit, SEED_MINUTES, SPEED,
    ThemeChoice, TimeLimit, UPLOAD_SLOTS, Values, WhenAllDone, WhenDone,
};

/// The example in the README is compiled and run with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
