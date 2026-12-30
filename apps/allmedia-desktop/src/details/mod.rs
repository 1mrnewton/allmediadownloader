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
    data::{Details, DiskRange, Download, LogLine, Several, Speeds, State},
    view::{DetailsEvent, DetailsPane},
};
// The window has no torrents yet. The tests and the example draw one.
#[allow(unused_imports)]
pub(crate) use {
    data::{File, Peer, Torrent, Tracker, TrackerStatus},
    view::Tab,
};
