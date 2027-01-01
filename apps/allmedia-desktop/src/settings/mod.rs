//! The settings window (section 5.13 of the design system).
//!
//! [`allmedia_core::settings`] is everything that can be set, as plain data
//! with its defaults and limits. [`SettingsView`] is the root view of the
//! window: it shows them, and with each change the user wants it emits one
//! [`SettingsEvent`]. The owner answers each with [`SettingsView::confirm`] or
//! [`SettingsView::refuse`], and only then something else is shown.
//!
//! `cargo run -p allmedia-desktop --example settings` shows it.

mod category_table;
mod cookie_table;
mod dialog;
mod extension;
pub(crate) mod ffmpeg;
mod licences;
pub(crate) mod overlay;
pub(crate) mod parts;
mod pick;
mod reveal;
mod rows;
mod schedule;
#[cfg(test)]
mod tests;
mod values;
pub(crate) mod view;
mod waiting;
mod words;

pub(crate) use {
    category_table::glyph_of,
    ffmpeg::Ffmpeg,
    parts::note,
    values::{ChangeId, Numbers, RATIO, Row, SEED_MINUTES, SPEED},
    view::{
        Facts, Options, PathKind, PickPath, SettingsEvent, SettingsView, save_to, system_picker,
        window_options,
    },
    waiting::{NO_UPDATES, WAITING},
    words::{place_of_icon, quit_label},
};
#[cfg(test)]
pub(crate) use {waiting::NOT_BUILT, words::when_all_done_offers};
