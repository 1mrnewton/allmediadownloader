//! Where the app keeps its data and saves downloads, per OS, without a
//! directories crate.

use std::{
    env,
    path::{Path, PathBuf},
};

const APP_DIR: &str = "AllMediaDownloader";

/// The browser's helper program, which looks for the app where this says that
/// it is.
#[cfg(test)]
#[allow(dead_code, reason = "only its data folder is compared")]
#[path = "../../allmedia-native-host/src/paths.rs"]
mod native_host;

#[derive(Debug)]
pub(crate) struct Paths {
    /// Database and other app state.
    pub(crate) data: PathBuf,
    /// The system's folder for downloads, which is the app's until the user
    /// sets another one.
    pub(crate) downloads: PathBuf,
}

impl Paths {
    /// The OS defaults. `ALLMEDIA_DATA_DIR` and `ALLMEDIA_DOWNLOAD_DIR`
    /// stand in for them (development, portable installs).
    pub(crate) fn detect() -> Self {
        let home = home();
        Self {
            data: var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home).join(APP_DIR)),
            downloads: var("ALLMEDIA_DOWNLOAD_DIR").unwrap_or_else(|| home.join("Downloads")),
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
    use std::process::Command;

    use super::*;

    const PASS_ON: &str = "ALLMEDIA_TEST_DATA_FOLDER";

    /// A process reads its environment, so each one has a process.
    #[test]
    fn the_native_host_finds_the_same_data_folder() {
        if env::var_os(PASS_ON).is_some() {
            let found = Paths::detect().data;
            assert_eq!(found, native_host::data());
            println!("found {}", found.display());
            return;
        }
        let vars = [
            "ALLMEDIA_DATA_DIR",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "XDG_DATA_HOME",
        ];
        let mut found = Vec::new();
        let of_home: &[(&str, &str)] = &[("HOME", "/h/ama"), ("USERPROFILE", "/h/ama")];
        let elsewhere = [("APPDATA", "/h/roaming"), ("XDG_DATA_HOME", "/h/share")];
        for set in [
            &[][..],
            of_home,
            &[of_home, &elsewhere].concat(),
            &[of_home, &[("ALLMEDIA_DATA_DIR", "")]].concat(),
            &[of_home, &[("ALLMEDIA_DATA_DIR", "/h/given")]].concat(),
        ] {
            let mut test = Command::new(env::current_exe().unwrap());
            test.args(["--exact", "--nocapture"])
                .arg("paths::tests::the_native_host_finds_the_same_data_folder")
                .env(PASS_ON, "1");
            for var in vars {
                test.env_remove(var);
            }
            let output = test.envs(set.iter().copied()).output().unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{set:?}: {said}");
            let line = said.lines().find_map(|line| line.split_once("found "));
            found.push(line.expect("it says what it found").1.to_owned());
        }
        assert_eq!(found[4], "/h/given");
        assert_eq!(found[3], found[1], "an empty one is as none");
    }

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
