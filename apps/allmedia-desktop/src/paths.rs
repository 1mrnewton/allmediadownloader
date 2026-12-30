//! Where the app keeps its data and saves downloads, per OS, without a
//! directories crate.

use std::{
    env,
    path::{self, Path, PathBuf},
};

use allmedia_core::Settings;

const APP_DIR: &str = "AllMediaDownloader";

/// The file manager has a name of its own on each system.
pub(crate) const SHOW_IN_FOLDER: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else if cfg!(windows) {
    "Show in Explorer"
} else {
    "Show in folder"
};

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
    pub(crate) downloads: SaveFolder,
}

/// What there is beside the settings to say where files are saved.
#[derive(Clone, Debug)]
pub(crate) struct SaveFolder {
    /// The system's folder for downloads, which is the app's until the user
    /// sets another one.
    pub(crate) system: PathBuf,
    /// The folder that the environment names. It counts for this run, whatever
    /// the user has set, and is saved nowhere.
    pub(crate) given: Option<PathBuf>,
}

impl SaveFolder {
    /// The folder for new downloads.
    pub(crate) fn folder<'a>(&'a self, settings: &'a Settings) -> &'a Path {
        let set = || settings.download_folder(&self.system);
        self.given.as_deref().unwrap_or_else(set)
    }
}

impl Paths {
    /// The OS defaults. `ALLMEDIA_DATA_DIR` stands in for the one of the data,
    /// and `ALLMEDIA_DOWNLOAD_DIR` for the folder of new downloads
    /// (development, portable installs). For this run it also has the folders
    /// of all categories in it ([`allmedia_core::category_folder`]), and takes
    /// what is in the list from before and has not begun. Two kinds of file go
    /// elsewhere still: those that the user has named a folder for, and those
    /// that an earlier run has begun elsewhere.
    pub(crate) fn detect() -> Self {
        let home = home();
        Self {
            data: var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home).join(APP_DIR)),
            downloads: SaveFolder {
                // The core takes no path that depends on where the app was
                // started.
                given: var("ALLMEDIA_DOWNLOAD_DIR")
                    .map(|given| path::absolute(&given).unwrap_or(given)),
                system: home.join("Downloads"),
            },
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

pub(crate) fn home() -> PathBuf {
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

    use allmedia_core::settings::Change;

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

    const FOLDER: &str = "ALLMEDIA_TEST_DOWNLOAD_FOLDER";

    #[test]
    fn the_folder_of_the_environment_is_kept_apart_from_the_systems() {
        if env::var_os(FOLDER).is_some() {
            let SaveFolder { system, given } = Paths::detect().downloads;
            println!("found {system:?} {given:?}");
            return;
        }
        let here = env::current_dir().unwrap();
        let system = Path::new("/h/ama").join("Downloads");
        for (set, given) in [
            (None, None),
            (Some(""), None),
            (Some("target/dl"), Some(here.join("target/dl"))),
            (Some("/h/given"), Some(path::absolute("/h/given").unwrap())),
        ] {
            let mut test = Command::new(env::current_exe().unwrap());
            test.args(["--exact", "--nocapture"])
                .arg("paths::tests::the_folder_of_the_environment_is_kept_apart_from_the_systems")
                .envs([(FOLDER, "1"), ("HOME", "/h/ama"), ("USERPROFILE", "/h/ama")])
                .env_remove("ALLMEDIA_DOWNLOAD_DIR")
                .envs(set.map(|set| ("ALLMEDIA_DOWNLOAD_DIR", set)));
            let output = test.output().unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            let found = format!("found {system:?} {given:?}");
            assert!(said.contains(&found), "{found}: {said}");
        }
        let folder = SaveFolder {
            system: "/system".into(),
            given: Some("/given".into()),
        };
        let mut settings = Settings::default();
        assert_eq!(folder.folder(&settings), Path::new("/given"));
        settings.apply(Change::SaveTo(Some("/set".into()))).unwrap();
        assert_eq!(folder.folder(&settings), Path::new("/given"));
        let folder = SaveFolder {
            given: None,
            ..folder
        };
        assert_eq!(folder.folder(&settings), Path::new("/set"));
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
