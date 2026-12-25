//! The settings window (section 5.13 of the design system).
//!
//! [`SettingsValues`] is everything that can be set, as plain data with its
//! defaults and limits. [`SettingsView`] is the root view of the window: it
//! shows them, and with each change the user makes it emits one
//! [`SettingsEvent`]. The owner can take a change back with
//! [`SettingsView::refuse`]. The window knows nothing of the core.
//!
//! `cargo run -p allmedia-desktop --example settings` shows it.

// Nothing opens the window yet, only the example and the tests do. Remove
// this when the app does.
#![allow(dead_code)]

mod categories;
mod category_table;
mod dialog;
mod field;
mod fitted;
mod licences;
mod overlay;
mod parts;
mod pick;
mod reveal;
mod rows;
mod schedule;
mod scrollbar;
#[cfg(test)]
mod tests;
mod times;
mod values;
mod view;
mod words;

#[allow(unused_imports)] // As above.
pub(crate) use {
    categories::{Category, category_of, standard},
    times::{Days, Slot, Time, slot_at},
    values::{
        AskQuality, Change, ChangeId, Density, Limit, OnClose, Row, SettingsValues, WhenAllDone,
        WhenDone,
    },
    view::{
        Facts, Ffmpeg, Options, PathKind, PickPath, SettingsEvent, SettingsView, Update,
        system_picker, window_options,
    },
};
