//! The app's log: where the technical text of a failure goes, and how the
//! user gets to it.
//!
//! Not built yet. The action exists so that the menu bar and a failed row
//! can offer it; running it does nothing until the log file does.

use gpui::{App, actions};

actions!(allmedia, [OpenLog]);

/// Registers what the log needs on the app.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &OpenLog, _cx| {});
}
