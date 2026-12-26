//! The torrent sheet (section 5.20 of the design system): once the files of a
//! torrent are known, the user says which of them to download.
//!
//! [`Torrent`] is what there is to choose from, as plain data. [`TorrentSheet`]
//! shows it and emits a [`TorrentEvent`] with the answer. The sheet knows
//! nothing of the core or of the torrent crate, and opens no file: the paths
//! in a torrent are a stranger's, and are only shown.
//!
//! `cargo run -p allmedia-desktop --example torrent_sheet` shows it.

mod names;
mod offer;
mod parts;
#[cfg(test)]
mod tests;
mod tree;
mod view;
mod words;

#[allow(unused_imports)] // Until the window opens the sheet: only the example does.
pub(crate) use {
    offer::{DiskSpace, Options, Torrent, TorrentFile},
    view::{Message, TorrentEvent, TorrentSheet},
};
