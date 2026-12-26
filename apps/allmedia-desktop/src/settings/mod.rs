//! The settings window (section 5.13 of the design system).
//!
//! [`allmedia_core::settings`] is everything that can be set, as plain data
//! with its defaults and limits. [`SettingsView`] is the root view of the
//! window: it shows them, and with each change the user wants it emits one
//! [`SettingsEvent`]. The owner answers each with [`SettingsView::confirm`] or
//! [`SettingsView::refuse`], and only then something else is shown.
//!
//! `cargo run -p allmedia-desktop --example settings` shows it.

// Nothing opens the window yet, only the example and the tests do. Remove
// this when the app does.
#![allow(dead_code)]

mod category_table;
mod dialog;
mod licences;
pub(crate) mod overlay;
mod parts;
mod pick;
mod reveal;
mod rows;
mod schedule;
#[cfg(test)]
mod tests;
mod values;
mod view;
mod words;

#[allow(unused_imports)] // As above.
pub(crate) use {
    values::{ChangeId, Row},
    view::{
        Facts, Ffmpeg, Options, PathKind, PickPath, SettingsEvent, SettingsView, Update, save_to,
        system_picker, window_options,
    },
};
