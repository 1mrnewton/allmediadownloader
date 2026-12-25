//! The settings window (section 5.13 of the design system).
//!
//! [`SettingsValues`] is everything that can be set, as plain data with its
//! defaults and limits.

// Nothing opens the window yet, only the example and the tests do. Remove
// this when the app does.
#![allow(dead_code)]

mod categories;
mod times;
mod values;

#[allow(unused_imports)] // As above.
pub(crate) use {
    categories::{Category, category_of, standard},
    times::{Days, Slot, Time, slot_at},
    values::{
        AskQuality, Change, ChangeId, Density, Limit, OnClose, Row, SettingsValues, WhenAllDone,
        WhenDone,
    },
};
