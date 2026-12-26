//! What the sheet is given.

use std::path::PathBuf;

use gpui::SharedString;

/// A torrent whose files are known, and nothing of it downloaded yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Torrent {
    /// As the torrent gives it. It is also the folder the files go to, when
    /// there are several.
    pub(crate) name: String,
    /// 0 for a magnet link without them.
    pub(crate) trackers: usize,
    /// In the torrent's order. The answer names them by their place here, so
    /// whoever leaves out padding files keeps the numbers of the others.
    pub(crate) files: Vec<TorrentFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TorrentFile {
    /// Folder names, then the file's, as the torrent gives them and without
    /// the torrent's own name.
    pub(crate) path: Vec<String>,
    pub(crate) size: u64,
}

/// The disk of the folder to save to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiskSpace {
    /// "Macintosh HD".
    pub(crate) disk: SharedString,
    pub(crate) free: u64,
}

pub(crate) struct Options {
    pub(crate) folder: PathBuf,
    /// Left out when it is not known. Then everything seems to fit.
    pub(crate) space: Option<DiskSpace>,
}
