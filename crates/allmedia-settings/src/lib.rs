//! The app's settings as plain data, and the rules that belong to them.

#![warn(missing_docs)]

mod schedule;

pub use schedule::{DAY_NAMES, Days, Moment, Slot, Time, clash, next_change, slot_at};
