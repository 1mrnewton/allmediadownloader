//! What the design has and the window does not show yet. A row comes with what
//! it does: until then it would be a switch that switches nothing.

use super::{values::Row, view::Update};

/// Each row that is not shown, with what it waits for. Whoever brings that
/// takes the row off this list.
pub(crate) const WAITING: &[(Row, &str)] = &[
    (Row::Density, "compact rows in the download list"),
    (Row::Subtitles, "the core downloading subtitles"),
    (Row::CheckUpdates, "updates of the app"),
];

/// The rows that are not built yet, by their section and their words, with
/// what they wait for. No setting is behind them so far. Whoever brings one
/// takes it off this list.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "a list to go by, held to by a test")
)]
pub(crate) const NOT_BUILT: &[(&str, &str, &str)] = &[];

/// Nobody looks for a newer version yet, and nothing is said of one.
pub(crate) const NO_UPDATES: Update = Update::BySystem;
