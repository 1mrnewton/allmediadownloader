//! Where the CLI keeps its data, by the same rules as the desktop app
//! (`apps/allmedia-desktop/src/paths.rs`), so both use one folder.

use std::{
    env,
    path::{Path, PathBuf},
};

const APP_DIR: &str = "AllMediaDownloader";

/// The folder for app state: `ALLMEDIA_DATA_DIR`, else the OS default.
pub(crate) fn data() -> PathBuf {
    var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home()).join(APP_DIR))
}

/// The folder in it for the records of unfinished downloads.
pub(crate) fn records() -> PathBuf {
    data().join("cli")
}

/// The download folder the user set with `ALLMEDIA_DOWNLOAD_DIR`, if any.
pub(crate) fn downloads() -> Option<PathBuf> {
    var("ALLMEDIA_DOWNLOAD_DIR")
}

fn var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> PathBuf {
    let found = if cfg!(windows) {
        var("USERPROFILE")
    } else {
        var("HOME")
    };
    found.unwrap_or_else(|| PathBuf::from("."))
}

fn data_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        var("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
    } else {
        var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"))
    }
}
