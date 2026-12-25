//! The details pane under the list (§5.11): everything there is to say of
//! the selected download, in tabs. It shows what it is given in
//! [`Details`], and tells its owner in [`DetailsEvent`] what the user wants;
//! it neither knows the downloads nor changes them.
//!
//! The owner puts [`DetailsPane`] under its list, tells it how large the
//! main column is ([`DetailsPane::set_room`]), and gives it new data with
//! [`DetailsPane::set`] or [`DetailsPane::edit`].

// Nothing opens the pane yet, only the example and the tests do. Remove this
// when the window does.
#![allow(dead_code)]

mod data;
mod graph;
mod log;
mod overview;
mod parts;
// The one of the settings, until there is one in `ui`.
#[allow(clippy::duplicate_mod)]
#[path = "../settings/scrollbar.rs"]
mod scrollbar;
mod tables;
#[cfg(test)]
mod tests;
mod view;
mod words;

#[allow(unused_imports)]
pub(crate) use {
    data::{
        Details, DiskRange, Download, File, LogLine, Peer, Sample, Several, Speeds, State, Torrent,
        Tracker, TrackerStatus,
    },
    view::{DetailsEvent, DetailsPane, Tab},
};
