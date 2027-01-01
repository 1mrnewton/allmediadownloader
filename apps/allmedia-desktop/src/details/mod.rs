//! The details pane under the list (§5.11): everything there is to say of
//! the selected download, in tabs. It shows what it is given in
//! [`Details`], and tells its owner in [`DetailsEvent`] what the user wants;
//! it neither knows the downloads nor changes them.
//!
//! The owner puts [`DetailsPane`] under its list, tells it how large the
//! main column is ([`DetailsPane::set_room`]), and gives it new data with
//! [`DetailsPane::set`] or [`DetailsPane::edit`].

mod data;
mod graph;
mod log;
mod overview;
mod parts;
mod tables;
#[cfg(test)]
mod tests;
mod view;
mod words;

pub(crate) use {
    data::{
        Details, DiskRange, Download, File, LogLine, Peer, Several, Speeds, State, Told, Torrent,
        Tracker, TrackerStatus,
    },
    view::{DetailsEvent, DetailsPane, Tab},
};
