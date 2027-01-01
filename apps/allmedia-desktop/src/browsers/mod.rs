//! The browsers on this computer, and the extension in them: which are here,
//! which of them the extension was heard from, and the steps by which it gets
//! into one (§5.13, Browser).
//!
//! What a browser needs of the app is a manifest that names the native host.
//! The native host puts it in its place itself, with `install`: it is started
//! for that from here, as a browser would start it, and nothing here writes
//! for a browser. The rest is up to the user, for a browser takes an extension
//! from nobody else.
//!
//! No profile of a browser is opened, nor its list of extensions: that the
//! extension is there is known only when it has said something.

mod find;
mod folder;
mod heard;
mod host;
mod list;
mod panel;
// They stand scripts of a shell in for the native host.
#[cfg(test)]
#[cfg(unix)]
mod tests;
pub(crate) mod words;

use std::{path::Path, rc::Rc, time::SystemTime};

use allmedia_ipc::Browser as Named;
use gpui::App;

use folder::Extension;
pub(crate) use {
    find::{Found, Machine},
    folder::Folders,
    heard::{Browsers, Standing},
    host::{Failure, Host},
    list::{List, NotUndone},
    panel::Panel,
};

/// The browsers that the extension can be set up in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Browser {
    Chrome,
    Edge,
    Chromium,
    Firefox,
}

impl Browser {
    /// In the order they are listed.
    pub(crate) const ALL: [Self; 4] = [Self::Chrome, Self::Edge, Self::Chromium, Self::Firefox];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Chrome => "Chrome",
            Self::Edge => "Edge",
            Self::Chromium => "Chromium",
            Self::Firefox => "Firefox",
        }
    }

    /// What the native host calls it.
    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
        }
    }

    /// What the extension in it calls it.
    pub(crate) fn as_heard(self) -> Named {
        match self {
            Self::Chrome => Named::Chrome,
            Self::Edge => Named::Edge,
            Self::Chromium => Named::Chromium,
            Self::Firefox => Named::Firefox,
        }
    }
}

/// Does something with a folder, such as showing it.
pub(crate) type WithPath = Rc<dyn Fn(&Path, &mut App)>;

/// What the list of browsers works with.
#[derive(Clone)]
pub(crate) struct Setup {
    pub(crate) heard: Browsers,
    pub(crate) machine: Machine,
    pub(crate) host: Host,
    pub(crate) folders: Folders,
    /// The clock.
    pub(crate) now: Rc<dyn Fn() -> SystemTime>,
    /// Shows a folder in the system's file manager.
    pub(crate) show: WithPath,
}

impl Setup {
    /// For this computer, and the app as it was started.
    pub(crate) fn here(heard: Browsers) -> Self {
        let machine = Machine::here();
        let folders = Folders::here();
        Self {
            host: Host::beside(folders.programs(), machine.root()),
            heard,
            machine,
            folders,
            now: Rc::new(SystemTime::now),
            show: Rc::new(|folder, cx| cx.reveal_path(folder)),
        }
    }
}
