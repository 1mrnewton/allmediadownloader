//! Where All Media Downloader keeps its data and saves downloads. The app, its
//! command line and the browser's helper ask here, so that all of them mean
//! the same folders.
//!
//! | | data | downloads |
//! |---|---|---|
//! | every system | `ALLMEDIA_DATA_DIR` | `ALLMEDIA_DOWNLOAD_DIR` |
//! | macOS | `~/Library/Application Support/AllMediaDownloader` | `~/Downloads` |
//! | Windows | `%APPDATA%\AllMediaDownloader` | the user's Downloads folder, also where it was moved |
//! | Linux and others | `$XDG_DATA_HOME/AllMediaDownloader`, or in `~/.local/share` | `XDG_DOWNLOAD_DIR` in `user-dirs.dirs`, or `~/Downloads` |
//!
//! Nothing is made here, and a folder that is named need not be there.

use std::{
    env,
    ffi::OsString,
    path::{self, Path, PathBuf},
};

use crate::small;

const APP_DIR: &str = "AllMediaDownloader";

/// Longer than any list of a user's folders.
const MAX_USER_DIRS: usize = 64 * 1024;

/// The folder for the app's data. `ALLMEDIA_DATA_DIR` names another one.
pub fn data() -> PathBuf {
    Asked::HERE.data()
}

/// The system's folder for downloads, which is the app's until the user picks
/// another one.
pub fn downloads() -> PathBuf {
    Asked::HERE.downloads()
}

/// The folder for downloads that `ALLMEDIA_DOWNLOAD_DIR` names, if it does. It
/// does not depend on the folder that the process is in later.
pub fn given_downloads() -> Option<PathBuf> {
    let given = Asked::HERE.given_downloads()?;
    Some(path::absolute(&given).unwrap_or(given))
}

/// The user's home folder, as the environment has it.
pub fn home() -> Option<PathBuf> {
    Asked::HERE.home()
}

/// A path in a variable of the environment. An empty one counts as not set.
pub fn var(name: &str) -> Option<PathBuf> {
    Asked::HERE.path(name)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum System {
    MacOs,
    Windows,
    /// Linux, and whatever else goes by the rules of freedesktop.org.
    Xdg,
}

/// Whom the rules ask. In a test that is not this computer.
struct Asked<'a> {
    system: System,
    var: &'a dyn Fn(&str) -> Option<OsString>,
    /// What is in a small file.
    file: &'a dyn Fn(&Path) -> Option<Vec<u8>>,
    /// Where Windows says that the Downloads folder is.
    windows_downloads: &'a dyn Fn() -> Option<PathBuf>,
}

impl Asked<'static> {
    const HERE: Self = Self {
        system: if cfg!(target_os = "macos") {
            System::MacOs
        } else if cfg!(windows) {
            System::Windows
        } else {
            System::Xdg
        },
        var: &|name| env::var_os(name),
        file: &|path| small::read(path, MAX_USER_DIRS).ok().flatten(),
        windows_downloads: &windows_downloads,
    };
}

#[cfg(windows)]
fn windows_downloads() -> Option<PathBuf> {
    dirs::download_dir()
}

#[cfg(not(windows))]
fn windows_downloads() -> Option<PathBuf> {
    None
}

impl Asked<'_> {
    fn path(&self, name: &str) -> Option<PathBuf> {
        let set = (self.var)(name).filter(|set| !set.is_empty());
        set.map(PathBuf::from)
    }

    fn home(&self) -> Option<PathBuf> {
        self.path(match self.system {
            System::Windows => "USERPROFILE",
            System::MacOs | System::Xdg => "HOME",
        })
    }

    /// Without a home folder, the one that the process is in.
    fn home_or_here(&self) -> PathBuf {
        self.home().unwrap_or_else(|| PathBuf::from("."))
    }

    fn data(&self) -> PathBuf {
        if let Some(given) = self.path("ALLMEDIA_DATA_DIR") {
            return given;
        }
        let home = self.home_or_here();
        let of_all_apps = match self.system {
            System::MacOs => home.join("Library").join("Application Support"),
            System::Windows => self
                .path("APPDATA")
                .unwrap_or_else(|| home.join("AppData").join("Roaming")),
            System::Xdg => self
                .path("XDG_DATA_HOME")
                .unwrap_or_else(|| home.join(".local").join("share")),
        };
        of_all_apps.join(APP_DIR)
    }

    fn given_downloads(&self) -> Option<PathBuf> {
        self.path("ALLMEDIA_DOWNLOAD_DIR")
    }

    fn downloads(&self) -> PathBuf {
        let home = self.home_or_here();
        let set = match self.system {
            System::MacOs => None,
            System::Windows => (self.windows_downloads)(),
            System::Xdg => self.xdg_downloads(&home),
        };
        set.unwrap_or_else(|| home.join("Downloads"))
    }

    fn xdg_downloads(&self, home: &Path) -> Option<PathBuf> {
        let config = self
            .path("XDG_CONFIG_HOME")
            // By the rules of freedesktop.org another one does not count.
            .filter(|set| set.has_root())
            .unwrap_or_else(|| home.join(".config"));
        let list = (self.file)(&config.join("user-dirs.dirs"))?;
        // A shell reads the file too, and there the last one counts.
        let mut lines = list.rsplit(|&b| b == b'\n');
        let folder = lines.find_map(|line| download_line(line, home))?;
        // That is how the list says that there is no such folder.
        (folder != home).then_some(folder)
    }
}

/// The folder in a line such as `XDG_DOWNLOAD_DIR="$HOME/Downloads"`. It is in
/// the home folder or begins with a slash, and `None` if the line has no such
/// folder.
fn download_line(line: &[u8], home: &Path) -> Option<PathBuf> {
    let value = line.trim_ascii().strip_prefix(b"XDG_DOWNLOAD_DIR")?;
    let value = value.trim_ascii_start().strip_prefix(b"=")?;
    let value = value.trim_ascii_start().strip_prefix(b"\"")?;
    let (in_home, value) = match value.strip_prefix(b"$HOME") {
        Some(rest) => (true, rest),
        None => (false, value),
    };
    let path = unquoted(value)?;
    match (in_home, path.strip_prefix(b"/")) {
        (true, Some(rest)) => Some(home.join(os_string(rest))),
        (true, None) => path.is_empty().then(|| home.to_owned()),
        (false, rest) => rest.map(|_| os_string(&path).into()),
    }
}

/// The text up to the quote that ends it. A backslash stands before a sign
/// that means something to a shell.
fn unquoted(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut bytes = text.iter();
    loop {
        match bytes.next()? {
            b'"' => return Some(out),
            b'\\' => out.push(*bytes.next()?),
            &other => out.push(other),
        }
    }
}

fn os_string(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec())
    }
    // No system that has this file, but the rules are tested there.
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use System::{MacOs, Windows, Xdg};

    /// What a program finds with these variables. `moved` is what Windows says,
    /// and the text of `/h/ama/.config/user-dirs.dirs` elsewhere.
    fn asked<T>(
        system: System,
        vars: &[(&str, &str)],
        moved: Option<&str>,
        ask: impl FnOnce(&Asked<'_>) -> T,
    ) -> T {
        let list = Path::new("/h/ama/.config/user-dirs.dirs");
        ask(&Asked {
            system,
            var: &|name| {
                let var = vars.iter().find(|(var, _)| *var == name);
                var.map(|(_, set)| set.into())
            },
            file: &|path| (path == list).then(|| moved.map(Into::into))?,
            windows_downloads: &|| moved.map(Into::into),
        })
    }

    /// The one table of both folders on each system. All three programs have
    /// them from here.
    #[test]
    fn every_program_finds_the_same_folders() {
        const HOMES: [(&str, &str); 2] = [("HOME", "/h/ama"), ("USERPROFILE", "/u/ama")];
        const OTHERS: [(&str, &str); 2] = [("APPDATA", "/roaming"), ("XDG_DATA_HOME", "/share")];
        const GIVEN: [(&str, &str); 2] = [
            ("ALLMEDIA_DATA_DIR", "/given/data"),
            ("ALLMEDIA_DOWNLOAD_DIR", "/given/downloads"),
        ];
        const EMPTY: [(&str, &str); 4] = [
            ("ALLMEDIA_DATA_DIR", ""),
            ("ALLMEDIA_DOWNLOAD_DIR", ""),
            ("APPDATA", ""),
            ("XDG_DATA_HOME", ""),
        ];
        const LIST: &str = "XDG_DOWNLOAD_DIR=\"/disk/new\"\n";

        let with = |more: &[(&'static str, &'static str)]| [&HOMES[..], more].concat();
        let mac = "/h/ama/Library/Application Support/AllMediaDownloader";
        let windows = "/u/ama/AppData/Roaming/AllMediaDownloader";
        let linux = "/h/ama/.local/share/AllMediaDownloader";
        let none = None::<&str>;
        for (system, vars, moved, data, given, downloads) in [
            (MacOs, with(&[]), none, mac, none, "/h/ama/Downloads"),
            (Windows, with(&[]), none, windows, none, "/u/ama/Downloads"),
            (Xdg, with(&[]), none, linux, none, "/h/ama/Downloads"),
            // The variables of other systems mean nothing.
            (
                MacOs,
                with(&OTHERS),
                Some(LIST),
                mac,
                none,
                "/h/ama/Downloads",
            ),
            (
                Windows,
                with(&OTHERS),
                Some("/disk/new"),
                "/roaming/AllMediaDownloader",
                none,
                "/disk/new",
            ),
            (
                Xdg,
                with(&OTHERS),
                Some(LIST),
                "/share/AllMediaDownloader",
                none,
                "/disk/new",
            ),
            // An empty one is as none.
            (MacOs, with(&EMPTY), none, mac, none, "/h/ama/Downloads"),
            (
                Windows,
                with(&EMPTY),
                none,
                windows,
                none,
                "/u/ama/Downloads",
            ),
            (Xdg, with(&EMPTY), none, linux, none, "/h/ama/Downloads"),
            (
                MacOs,
                with(&GIVEN),
                none,
                "/given/data",
                Some("/given/downloads"),
                "/h/ama/Downloads",
            ),
            (
                Windows,
                with(&[&GIVEN[..], &OTHERS].concat()),
                none,
                "/given/data",
                Some("/given/downloads"),
                "/u/ama/Downloads",
            ),
            (
                Xdg,
                with(&[&GIVEN[..], &OTHERS].concat()),
                Some(LIST),
                "/given/data",
                Some("/given/downloads"),
                "/disk/new",
            ),
            // Without a home, where the process is.
            (
                MacOs,
                vec![],
                none,
                "./Library/Application Support/AllMediaDownloader",
                none,
                "./Downloads",
            ),
            (
                Windows,
                vec![],
                none,
                "./AppData/Roaming/AllMediaDownloader",
                none,
                "./Downloads",
            ),
            (
                Xdg,
                vec![],
                none,
                "./.local/share/AllMediaDownloader",
                none,
                "./Downloads",
            ),
        ] {
            let found = asked(system, &vars, moved, |asked| {
                (asked.data(), asked.given_downloads(), asked.downloads())
            });
            let wanted = (data.into(), given.map(Into::into), downloads.into());
            assert_eq!(found, wanted, "{system:?} {vars:?}");
        }
    }

    #[test]
    fn the_list_of_the_users_folders_is_read_as_a_shell_reads_it() {
        let plain = "/h/ama/Downloads";
        for (list, folder) in [
            ("XDG_DOWNLOAD_DIR=\"$HOME/Herunter\"", "/h/ama/Herunter"),
            (
                "# XDG_DOWNLOAD_DIR=\"/no\"\nXDG_MUSIC_DIR=\"/m\"\n \tXDG_DOWNLOAD_DIR = \"/d\" \r\n",
                "/d",
            ),
            (r#"XDG_DOWNLOAD_DIR="/a \"b\" \$c \\d""#, r#"/a "b" $c \d"#),
            (
                "XDG_DOWNLOAD_DIR=\"/a\"\nXDG_DOWNLOAD_DIR=\"$HOME/b/\"\nXDG_DOWNLOAD_DIR=\"c\"",
                "/h/ama/b",
            ),
            ("XDG_DOWNLOAD_DIR=\"/d\" # mine", "/d"),
            // There is none.
            ("", plain),
            ("XDG_DOWNLOAD_DIR=\"$HOME/\"", plain),
            ("XDG_DOWNLOAD_DIR=\"$HOME\"", plain),
            ("XDG_DOWNLOAD_DIR=\"/h/ama/\"", plain),
            // Nothing that is allowed there.
            ("XDG_DOWNLOAD_DIR=\"Downloads\"", plain),
            ("XDG_DOWNLOAD_DIR=\"$HOMES/x\"", plain),
            ("XDG_DOWNLOAD_DIR=\"\"", plain),
            ("XDG_DOWNLOAD_DIR=\"/cut", plain),
            ("XDG_DOWNLOAD_DIR=/bare", plain),
            ("XDG_DOWNLOAD_DIRS=\"/other\"", plain),
        ] {
            let vars = [("HOME", "/h/ama")];
            let found = asked(Xdg, &vars, Some(list), |asked| asked.downloads());
            assert_eq!(found, Path::new(folder), "{list}");
        }
    }

    #[test]
    fn the_list_is_where_the_settings_of_all_programs_are() {
        let list = Some("XDG_DOWNLOAD_DIR=\"/d\"");
        for (config, folder) in [
            ("/h/ama/.config", "/d"),
            ("", "/d"),
            ("relative", "/d"),
            ("/elsewhere", "/h/ama/Downloads"),
        ] {
            let vars = [("HOME", "/h/ama"), ("XDG_CONFIG_HOME", config)];
            let found = asked(Xdg, &vars, list, |asked| asked.downloads());
            assert_eq!(found, Path::new(folder), "{config}");
        }
    }
}
