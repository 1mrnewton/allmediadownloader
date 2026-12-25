//! The format sheet (section 5.10 of the design system): after a media link
//! has been read, the user says what to download from it.
//!
//! [`Offer`] is what there is to choose from, as plain data. [`FormatSheet`]
//! shows it and emits a [`SheetEvent`] with the answer. The sheet knows
//! nothing of the core beyond the types an offer is made from: it runs no
//! selector and starts no download.
//!
//! `cargo run -p allmedia-desktop --example format_sheet` shows it.

// Nothing opens the sheet yet, only the example and the tests do. Remove this
// when the window does.
#![allow(dead_code)]

mod choice;
mod list;
mod offer;
mod parts;
mod scrollbar;
#[cfg(test)]
mod tests;
mod view;
mod words;

#[allow(unused_imports)] // As above.
pub(crate) use {
    choice::Choice,
    offer::{
        Answers, Contents, FormatOffer, Offer, Picture, Preset, PresetOffer, Reason, Size,
        SoundOffer, SubtitleOffer, Take, VideoOffer,
    },
    view::{FormatSheet, Message, Options, SheetEvent},
};
