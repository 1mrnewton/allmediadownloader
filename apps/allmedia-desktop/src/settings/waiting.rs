//! What the design has and the window does not show yet. A row comes with what
//! it does: until then it would be a switch that switches nothing.
//!
//! Two sections have no rows here at all. Browser waits for the browser
//! extension to be in the project: until then there is nothing to connect, and
//! nothing that would say it is. Torrents waits for the torrent engine.

use super::{values::Row, view::Update};

/// Each row that is not shown, with what it waits for. Whoever brings that
/// takes the row off this list.
pub(crate) const WAITING: &[(Row, &str)] = &[
    (Row::Density, "compact rows in the download list"),
    (Row::OnClose, "the tray, for the app to stay in"),
    (Row::Notify, "the system's notifications"),
    (Row::WatchClipboard, "the clipboard monitor"),
    (Row::WhenDone, "the app acting on a finished file"),
    (Row::WhenAllDone, "the question before the computer sleeps"),
    (Row::ThenRun, "the command after a download"),
    (Row::LimitUpload, "torrents: nothing else is uploaded"),
    (Row::Subtitles, "the core downloading subtitles"),
    (Row::Scheduled, "the core keeping to the schedule"),
    (Row::Times, "the core keeping to the schedule"),
    (Row::Categories, "the core saving by category"),
    (Row::CheckUpdates, "updates of the app"),
];

/// Nobody looks for a newer version yet, and nothing is said of one.
pub(crate) const NO_UPDATES: Update = Update::BySystem;
