//! The format sheet (section 5.10 of the design system): after a media link
//! has been read, the user says what to download from it.
//!
//! [`Offer`] is what there is to choose from, as plain data.

// Nothing opens the sheet yet, only the example and the tests do. Remove this
// when the window does.
#![allow(dead_code)]

mod offer;
mod words;

#[allow(unused_imports)] // As above.
pub(crate) use offer::{
    Answers, Contents, FormatOffer, Offer, Picture, Preset, PresetOffer, Reason, Size, SoundOffer,
    SubtitleOffer, Take, VideoOffer,
};
