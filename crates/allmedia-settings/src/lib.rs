//! The app's settings as plain data, and the rules that belong to them.

#![warn(missing_docs)]

mod categories;
mod check;
mod json;
mod schedule;
mod settings;
mod values;

pub use categories::{
    Category, FileKind, OTHER, category_of, matches_line, moved, read_name, read_sites, read_types,
    standard,
};
pub use check::Invalid;
pub use json::Problem;
pub use schedule::{DAY_NAMES, Days, Moment, Slot, Time, clash, next_change, slot_at};
pub use settings::Settings;
pub use values::{
    AskQuality, CONNECTIONS, Change, DOWNLOADS_AT_ONCE, Density, Field, LINES, Limit,
    MAX_CATEGORIES, MAX_TIMES, OnClose, Quality, SPEED, ThemeChoice, Values, WhenAllDone, WhenDone,
};
