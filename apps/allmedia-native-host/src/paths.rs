//! Where the app keeps its data, and so where it can be reached. The same
//! rule as the app's own, in `apps/allmedia-desktop/src/paths.rs`: change
//! both together.

use std::{
    env,
    path::{Path, PathBuf},
};

const APP_DIR: &str = "AllMediaDownloader";

/// The data folder. `ALLMEDIA_DATA_DIR` overrides the system's place.
pub(crate) fn data() -> PathBuf {
    var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| {
        let home = home().unwrap_or_else(|| PathBuf::from("."));
        data_dir(&home).join(APP_DIR)
    })
}

pub(crate) fn home() -> Option<PathBuf> {
    var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

/// What the user `home` keeps on this computer alone, if the environment does
/// not say where.
#[cfg(windows)]
pub(crate) fn local_data(home: &Path) -> PathBuf {
    home.join("AppData").join("Local")
}

/// A variable of the environment; an empty one counts as not set.
pub(crate) fn var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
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
