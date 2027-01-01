//! The format sheet (section 5.10 of the design system): after a media link
//! has been read, the user says what to download from it.
//!
//! [`Offer`] is what there is to choose from, as plain data. [`FormatSheet`]
//! shows it and emits a [`SheetEvent`] with the answer. The sheet knows
//! nothing of the core beyond the types an offer is made from, and that of the
//! answer to where a choice goes: it runs no selector and starts no download.
//!
//! `cargo run -p allmedia-desktop --example format_sheet` shows it.

mod choice;
mod links;
mod names;
mod offer;
mod parts;
mod query;
#[cfg(test)]
mod tests;
mod view;
mod words;

#[allow(unused_imports)] // Some are for the example and the tests alone.
pub(crate) use {
    choice::Choice,
    links::{bare, bare_text},
    names::{cut, decoded},
    offer::{
        Answers, Contents, Fit, FormatOffer, Offer, Preset, PresetOffer, Reason, Size, SoundOffer,
        SubtitleOffer, Take, VideoOffer, one_line,
    },
    view::{FormatSheet, Message, Options, SheetEvent},
    words::{left_out, media_length},
};
