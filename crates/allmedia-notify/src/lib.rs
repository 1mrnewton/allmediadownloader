//! Notifications of the system for downloads that finished or failed, and
//! keeping the computer awake while there is work.

mod awake;
mod batch;
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
mod latest;
mod note;
mod notifier;
mod system;
mod text;

pub use awake::{Awake, Guard};
pub use batch::{Batches, Event, LONGEST, QUIET};
pub use note::Note;
pub use notifier::{Notifier, Shows, Unavailable, WAITING};
pub use system::System;

/// The program, as the system knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    /// `All Media Downloader`.
    pub name: &'static str,
    /// The bundle identifier on macOS, the `AppUserModelID` on Windows, and on
    /// Linux the name of the desktop file and of the icon.
    pub id: &'static str,
}
