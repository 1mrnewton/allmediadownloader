//! The app's settings as plain data, and the rules that belong to them.

#![warn(missing_docs)]

mod categories;
mod schedule;

pub use categories::{
    Category, FileKind, OTHER, category_of, matches_line, moved, read_name, read_sites, read_types,
    standard,
};
pub use schedule::{DAY_NAMES, Days, Moment, Slot, Time, clash, next_change, slot_at};
