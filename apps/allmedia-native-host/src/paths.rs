//! Where the app keeps its data, and so where it can be reached:
//! [`allmedia_files::places`] says it for all programs.
//!
//! The tests of the app compile this file too, to see that it finds the folder
//! that the app uses.

use std::path::PathBuf;

use allmedia_files::places;

/// The data folder. `ALLMEDIA_DATA_DIR` overrides the system's place.
pub(crate) fn data() -> PathBuf {
    places::data()
}

pub(crate) fn home() -> Option<PathBuf> {
    places::home()
}

/// What the user `home` keeps on this computer alone, if the environment does
/// not say where.
#[cfg(windows)]
pub(crate) fn local_data(home: &std::path::Path) -> PathBuf {
    home.join("AppData").join("Local")
}

/// A variable of the environment; an empty one counts as not set.
pub(crate) fn var(name: &str) -> Option<PathBuf> {
    places::var(name)
}
