//! What the design has and the window does not show yet. A row comes with what
//! it does: until then it would be a switch that switches nothing.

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
    (Row::LimitUpload, "torrents: nothing else is uploaded"),
    (Row::Subtitles, "the core downloading subtitles"),
    (Row::TorrentPort, TORRENTS),
    (Row::SeedRatio, TORRENTS),
    (Row::SeedTime, TORRENTS),
    (Row::UploadSlots, TORRENTS),
    (Row::FindPeers, TORRENTS),
    (Row::CheckUpdates, "updates of the app"),
];

/// The rows of a section that is not built yet, by the section and the words of
/// the row, with what they wait for. No setting is behind them so far.
/// Whoever brings one takes it off this list.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "a list to go by, held to by a test")
)]
pub(crate) const NOT_BUILT: &[(&str, &str, &str)] = &[
    ("Browser", "Extension", EXTENSION),
    ("Browser", "Take over downloads from the browser", EXTENSION),
    ("Browser", "Show “Download this video” on pages", EXTENSION),
    ("Browser", "Sites switched off", EXTENSION),
    ("Browser", "Cookies", "the core keeping cookies"),
];

const EXTENSION: &str = "the browser's extension telling the app of itself, and asking it";
const TORRENTS: &str = "the section for torrents: the core goes by it already";

/// Nobody looks for a newer version yet, and nothing is said of one.
pub(crate) const NO_UPDATES: Update = Update::BySystem;
