//! Where the app keeps its data and saves downloads, per OS, without a
//! directories crate.

use std::{env, path::PathBuf};

const APP_DIR: &str = "AllMediaDownloader";

#[derive(Debug)]
pub(crate) struct Paths {
    /// Database and other app state.
    pub(crate) data: PathBuf,
    /// Default folder for downloads.
    pub(crate) downloads: PathBuf,
}

impl Paths {
    /// The OS defaults. `ALLMEDIA_DATA_DIR` and `ALLMEDIA_DOWNLOAD_DIR`
    /// override them (development, portable installs).
    pub(crate) fn detect() -> Self {
        let home = home();
        Self {
            data: var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home).join(APP_DIR)),
            downloads: var("ALLMEDIA_DOWNLOAD_DIR").unwrap_or_else(|| home.join("Downloads")),
        }
    }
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

fn data_dir(home: &std::path::Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        var("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
    } else {
        var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"))
    }
}
