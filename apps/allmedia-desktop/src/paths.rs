//! Where the app keeps its data and saves downloads, per OS, without a
//! directories crate.

use std::{
    env,
    path::{Path, PathBuf},
};

const APP_DIR: &str = "AllMediaDownloader";

#[derive(Debug)]
pub(crate) struct Paths {
    /// Database and other app state.
    pub(crate) data: PathBuf,
    /// Default folder for downloads.
    pub(crate) downloads: PathBuf,
    /// That folder is from the environment, so it counts for this run
    /// whatever the settings say.
    pub(crate) is_given: bool,
}

impl Paths {
    /// The OS defaults. `ALLMEDIA_DATA_DIR` and `ALLMEDIA_DOWNLOAD_DIR`
    /// override them (development, portable installs).
    pub(crate) fn detect() -> Self {
        let home = home();
        let given = var("ALLMEDIA_DOWNLOAD_DIR");
        Self {
            data: var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home).join(APP_DIR)),
            is_given: given.is_some(),
            downloads: given.unwrap_or_else(|| home.join("Downloads")),
        }
    }
}

/// A folder as it is shown to the user: under the home folder it starts
/// with "~" where the system writes it that way.
pub(crate) fn shown(path: &Path) -> String {
    let home = home();
    shown_from(path, (!cfg!(windows)).then_some(home.as_path()))
}

fn shown_from(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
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

fn data_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        var("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
    } else {
        var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_under_home_is_shown_with_a_tilde() {
        let home = Path::new("/home/ama");
        let shown = |path: &str| shown_from(Path::new(path), Some(home));
        assert_eq!(shown("/home/ama/Downloads"), "~/Downloads");
        assert_eq!(shown("/home/ama"), "~");
        // Only whole path parts count, and other places are shown in full.
        assert_eq!(shown("/home/amanda/Downloads"), "/home/amanda/Downloads");
        assert_eq!(shown("/mnt/disk/Downloads"), "/mnt/disk/Downloads");
    }

    #[test]
    fn without_a_home_the_folder_is_shown_in_full() {
        assert_eq!(
            shown_from(Path::new("/home/ama/Downloads"), None),
            "/home/ama/Downloads"
        );
    }
}
