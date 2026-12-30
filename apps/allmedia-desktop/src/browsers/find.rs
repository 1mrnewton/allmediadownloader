//! Which browsers are on this computer: by the few places where each system
//! has them, and by nothing else.
//!
//! No place is a browser's profile, and nothing in here opens one: whether a
//! browser has the extension is known only from the extension itself.

use std::{
    env,
    path::{Path, PathBuf},
};

use super::Browser;

/// For tries of this part of the app: a folder that stands in for the whole
/// computer. The browsers are looked for in it, and the native host writes
/// there. Without it a try would change the browsers of whoever tries.
const ROOT: &str = "ALLMEDIA_BROWSER_ROOT";

/// The key of the Windows registry where programs say where they are:
/// <https://learn.microsoft.com/en-us/windows/win32/shell/app-registration>,
/// read on 2026-12-30. It is there for the user and for everybody.
const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";

/// A browser that is here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) browser: Browser,
    /// It came as a Snap or a Flatpak. Those are shut in, and may not be
    /// allowed to start the native host: that depends on the build of the
    /// browser and on what the user has allowed
    /// (<https://bugzilla.mozilla.org/show_bug.cgi?id=1955255>).
    pub(crate) is_shut_in: bool,
}

/// Where a browser would be.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    path: PathBuf,
    is_shut_in: bool,
}

impl Place {
    fn open(path: PathBuf) -> Self {
        Self {
            path,
            is_shut_in: false,
        }
    }

    fn shut_in(path: PathBuf) -> Self {
        Self {
            path,
            is_shut_in: true,
        }
    }
}

/// The computer, or the folder that stands in for it.
#[derive(Clone, Debug)]
pub(crate) struct Machine {
    root: Option<PathBuf>,
}

impl Machine {
    /// This computer, unless the environment names a folder.
    pub(crate) fn here() -> Self {
        match env::var_os(ROOT).filter(|root| !root.is_empty()) {
            Some(root) => Self::under(root),
            None => Self { root: None },
        }
    }

    /// A computer that is this folder.
    pub(crate) fn under(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
        }
    }

    /// The folder that stands in for the computer, if one does.
    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// The browsers that are here. Looks at the disk.
    pub(crate) fn browsers(&self) -> Vec<Found> {
        let found = Browser::ALL.into_iter().filter_map(|browser| {
            let mut there = self.places(browser);
            there.retain(|place| place.path.exists());
            // One that is on the `PATH` as well may only lead to the Snap.
            let is_shut_in = there.iter().any(|place| place.is_shut_in);
            (!there.is_empty()).then_some(Found {
                browser,
                is_shut_in,
            })
        });
        found.collect()
    }

    fn places(&self, browser: Browser) -> Vec<Place> {
        let home = self.home();
        if cfg!(target_os = "macos") {
            let root = self.root.clone().unwrap_or_else(|| "/".into());
            on_mac(browser, &root, &home)
        } else if cfg!(windows) {
            let folders = Folders {
                programs: ["ProgramFiles", "ProgramFiles(x86)"]
                    .into_iter()
                    .filter_map(|name| self.var(name))
                    .collect(),
                own: self.var("LOCALAPPDATA"),
            };
            on_windows(browser, &folders, &|program| self.app_paths(program))
        } else {
            let list = |name| self.var(name).map(|list| env::split_paths(&list).collect());
            let listed = Listed {
                programs: list("PATH").unwrap_or_default(),
                shared: list("XDG_DATA_DIRS"),
                own: self.var("XDG_DATA_HOME"),
            };
            let root = self.root.clone().unwrap_or_else(|| "/".into());
            on_linux(browser, &root, &home, &listed)
        }
    }

    /// The environment is about the real computer.
    fn var(&self, name: &str) -> Option<PathBuf> {
        if let Some(root) = &self.root {
            let folder = match name {
                "ProgramFiles" => "Program Files",
                "ProgramFiles(x86)" => "Program Files (x86)",
                "LOCALAPPDATA" => "AppData/Local",
                _ => return None,
            };
            return Some(root.join(folder));
        }
        let value = env::var_os(name).filter(|value| !value.is_empty());
        value.map(PathBuf::from)
    }

    fn home(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(crate::paths::home)
    }

    /// Where the registry has this program, for the user and for everybody.
    fn app_paths(&self, program: &str) -> Vec<String> {
        let key = format!(r"{APP_PATHS}\{program}");
        match &self.root {
            Some(root) => app_paths_in(root, &key),
            None => app_paths_here(&key),
        }
    }
}

/// As the native host has it with `--root`: a file in place of a key, which
/// says what the default value would be.
fn app_paths_in(root: &Path, key: &str) -> Vec<String> {
    let names = ["HKEY_CURRENT_USER", "HKEY_LOCAL_MACHINE"].into_iter();
    let files = names.map(|user| {
        let parts = key.split('\\');
        parts.fold(root.join(user), |path, part| path.join(part))
    });
    let texts = files.filter_map(|file| std::fs::read_to_string(file).ok());
    texts.collect()
}

#[cfg(windows)]
fn app_paths_here(key: &str) -> Vec<String> {
    let users = [
        windows_registry::CURRENT_USER,
        windows_registry::LOCAL_MACHINE,
    ];
    let values = users.iter().filter_map(|user| {
        let key = user.open(key).ok()?;
        key.get_string("").ok()
    });
    values.collect()
}

/// Other systems have no registry.
#[cfg(not(windows))]
fn app_paths_here(_: &str) -> Vec<String> {
    Vec::new()
}

/// On macOS an app is in the folder for apps, of the computer or of the user.
fn on_mac(browser: Browser, root: &Path, home: &Path) -> Vec<Place> {
    let app = match browser {
        Browser::Chrome => "Google Chrome.app",
        Browser::Edge => "Microsoft Edge.app",
        Browser::Chromium => "Chromium.app",
        Browser::Firefox => "Firefox.app",
    };
    let folders = [root, home].into_iter();
    let places = folders.map(|folder| folder.join("Applications").join(app));
    places.map(Place::open).collect()
}

/// What the environment lists on Linux.
#[derive(Debug, Default)]
struct Listed {
    /// `$PATH`.
    programs: Vec<PathBuf>,
    /// `$XDG_DATA_DIRS`, if it is set.
    shared: Option<Vec<PathBuf>>,
    /// `$XDG_DATA_HOME`, if it is set.
    own: Option<PathBuf>,
}

/// On Linux a browser is a program on the `PATH`, or an entry in the menu: a
/// `.desktop` file in the folder `applications` of the folders that
/// <https://specifications.freedesktop.org/basedir-spec/latest/> names. Snap
/// and Flatpak have such folders of their own.
fn on_linux(browser: Browser, root: &Path, home: &Path, listed: &Listed) -> Vec<Place> {
    let (programs, entries, snap, flatpak): (&[&str], &[&str], _, _) = match browser {
        Browser::Chrome => (
            &["google-chrome-stable", "google-chrome"],
            &["google-chrome"],
            None,
            "com.google.Chrome",
        ),
        Browser::Edge => (
            &["microsoft-edge-stable", "microsoft-edge"],
            &["microsoft-edge"],
            None,
            "com.microsoft.Edge",
        ),
        Browser::Chromium => (
            &["chromium", "chromium-browser"],
            &["chromium", "chromium-browser"],
            Some("chromium"),
            "org.chromium.Chromium",
        ),
        Browser::Firefox => (
            &["firefox", "firefox-esr"],
            &["firefox", "firefox-esr"],
            Some("firefox"),
            "org.mozilla.firefox",
        ),
    };
    let on_system = |folder: &str| root.join(folder);
    let mut places = Vec::new();
    // The usual folders as well: the app may have been started without the
    // `PATH` of a terminal.
    let usual = ["usr/local/bin", "usr/bin", "bin"].map(on_system);
    let snaps = on_system("snap/bin");
    for folder in listed.programs.iter().chain(&usual) {
        // It has one of its own below.
        if *folder != snaps {
            let programs = programs.iter().map(|program| folder.join(program));
            places.extend(programs.map(Place::open));
        }
    }
    let own = listed.own.clone();
    let own = own.unwrap_or_else(|| home.join(".local/share"));
    let shared = listed.shared.clone();
    let shared = shared.unwrap_or_else(|| {
        let usual = ["usr/local/share", "usr/share"];
        usual.map(on_system).to_vec()
    });
    let flatpaks = [
        home.join(".local/share/flatpak/exports/share"),
        on_system("var/lib/flatpak/exports/share"),
    ];
    let snap_entries = on_system("var/lib/snapd/desktop");
    let entry = |folder: &Path, name: &str| {
        let folder = folder.join("applications");
        folder.join(format!("{name}.desktop"))
    };
    for folder in shared.iter().chain([&own]) {
        // They are listed there where Snap and Flatpak are in use.
        if !flatpaks.contains(folder) && *folder != snap_entries {
            let entries = entries.iter().map(|name| entry(folder, name));
            places.extend(entries.map(Place::open));
        }
    }
    if let Some(snap) = snap {
        places.push(Place::shut_in(snaps.join(snap)));
        let name = format!("{snap}_{snap}");
        places.push(Place::shut_in(entry(&snap_entries, &name)));
    }
    let flatpaks = flatpaks.iter().map(|folder| entry(folder, flatpak));
    places.extend(flatpaks.map(Place::shut_in));
    places
}

/// The folders for programs on Windows.
#[derive(Debug, Default)]
struct Folders {
    /// For everybody.
    programs: Vec<PathBuf>,
    /// The user's own.
    own: Option<PathBuf>,
}

/// On Windows the registry says where a program is. Its usual folders are
/// looked at too, for one that did not say so there.
fn on_windows(
    browser: Browser,
    folders: &Folders,
    app_paths: &dyn Fn(&str) -> Vec<String>,
) -> Vec<Place> {
    let (vendor, program) = match browser {
        Browser::Chrome => ("Google/Chrome/Application", "chrome.exe"),
        Browser::Edge => ("Microsoft/Edge/Application", "msedge.exe"),
        Browser::Chromium => ("Chromium/Application", "chrome.exe"),
        Browser::Firefox => ("Mozilla Firefox", "firefox.exe"),
    };
    let known = app_paths(program).into_iter().filter(|path| {
        // Chrome and Chromium have the same name there.
        let is_chromium = path
            .split(['\\', '/'])
            .any(|part| part.eq_ignore_ascii_case("Chromium"));
        match browser {
            Browser::Chrome => !is_chromium,
            Browser::Chromium => is_chromium,
            Browser::Edge | Browser::Firefox => true,
        }
    });
    let known = known.map(|path| PathBuf::from(path.trim().trim_matches('"')));
    let usual = folders.programs.iter().chain(&folders.own);
    let usual = usual.map(|folder| folder.join(vendor).join(program));
    known.chain(usual).map(Place::open).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use crate::testing;

    impl Machine {
        /// Has this browser on it from now on, in the first place where it
        /// is looked for.
        pub(crate) fn add(&self, browser: Browser) {
            put(&self.places(browser)[0].path);
        }
    }

    fn put(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    /// The three systems, each as the places that it has for a browser under
    /// a root.
    type System = (&'static str, fn(Browser, &Path) -> Vec<Place>);
    const SYSTEMS: [System; 3] = [
        ("mac", |browser, root| {
            on_mac(browser, root, &root.join("home"))
        }),
        ("linux", |browser, root| {
            let listed = Listed {
                programs: vec![root.join("opt/bin"), root.join("snap/bin")],
                ..Listed::default()
            };
            on_linux(browser, root, &root.join("home"), &listed)
        }),
        ("windows", |browser, root| {
            let folders = Folders {
                programs: vec![root.join("Program Files"), root.join("Program Files (x86)")],
                own: Some(root.join("AppData/Local")),
            };
            on_windows(browser, &folders, &|program| {
                app_paths_in(root, &format!(r"{APP_PATHS}\{program}"))
            })
        }),
    ];

    /// The browsers of which something is there.
    fn found(system: System, root: &Path) -> Vec<Browser> {
        let is_there = |browser: &Browser| {
            let places = system.1(*browser, root);
            places.iter().any(|place| place.path.exists())
        };
        Browser::ALL.into_iter().filter(is_there).collect()
    }

    #[test]
    fn each_browser_is_found_in_each_of_its_places_and_no_other() {
        let folders = testing::Folders::new("find");
        for system in SYSTEMS {
            for browser in Browser::ALL {
                let places = system.1(browser, Path::new("")).len();
                assert!(places > 1, "{} {browser:?}", system.0);
                for ix in 0..places {
                    let root = folders.0.data.join(system.0);
                    let place = system.1(browser, &root).remove(ix);
                    assert_eq!(found(system, &root), []);
                    put(&place.path);
                    assert_eq!(found(system, &root), [browser], "{place:?}");
                    fs::remove_dir_all(&root).unwrap();
                }
            }
        }
    }

    #[test]
    fn the_registry_tells_where_a_browser_is_on_windows() {
        let folders = testing::Folders::new("find-registry");
        let root = &folders.0.data;
        let windows = SYSTEMS[2];
        let key = |user: &str, program: &str| {
            let key = format!(r"{user}\{APP_PATHS}\{program}");
            key.split('\\')
                .fold(root.clone(), |path, part| path.join(part))
        };
        for (program, folder, user, browser) in [
            (
                "chrome.exe",
                "D/Chrome",
                "HKEY_LOCAL_MACHINE",
                Browser::Chrome,
            ),
            (
                "chrome.exe",
                "D/chromium",
                "HKEY_CURRENT_USER",
                Browser::Chromium,
            ),
            ("msedge.exe", "D/Edge", "HKEY_LOCAL_MACHINE", Browser::Edge),
            (
                "firefox.exe",
                "D/Fox",
                "HKEY_CURRENT_USER",
                Browser::Firefox,
            ),
        ] {
            let (key, place) = (key(user, program), root.join(folder).join(program));
            put(&key);
            fs::write(&key, format!("\"{}\"", place.display())).unwrap();
            // What it names was deleted.
            assert_eq!(found(windows, root), []);
            put(&place);
            assert_eq!(found(windows, root), [browser]);
            fs::remove_file(&key).unwrap();
            assert_eq!(found(windows, root), []);
        }
    }

    #[test]
    fn no_place_is_a_profile() {
        // What the folders with profiles, cookies and extensions are called,
        // on all systems.
        const PROFILES: [&str; 12] = [
            "Library",
            "Application Support",
            ".config",
            ".mozilla",
            ".var",
            "common",
            "User Data",
            "Default",
            "Profiles",
            "Extensions",
            "Cookies",
            "History",
        ];
        for (name, places) in SYSTEMS {
            for browser in Browser::ALL {
                for Place { path, .. } in places(browser, Path::new("/")) {
                    for part in path.iter() {
                        let part = part.to_str().unwrap();
                        assert!(!PROFILES.contains(&part), "{name}: {path:?}");
                    }
                    let path = path.to_str().unwrap();
                    // Each is the browser itself or its entry in the menu.
                    let ends = [".app", ".exe", ".desktop"];
                    let is_whole = ends.iter().any(|end| path.ends_with(end));
                    assert!(is_whole || path.contains("/bin/"), "{name}: {path}");
                }
            }
        }
    }

    #[test]
    fn a_snap_or_a_flatpak_is_known_as_one() {
        let folders = testing::Folders::new("find-shut-in");
        let root = &folders.0.data;
        let is_shut_in = |browser| {
            let places = SYSTEMS[1].1(browser, root).into_iter();
            let mut there = places.filter(|place| place.path.exists());
            there.any(|place| place.is_shut_in)
        };
        for (browser, place) in [
            (Browser::Chromium, "snap/bin/chromium"),
            (
                Browser::Firefox,
                "var/lib/flatpak/exports/share/applications/org.mozilla.firefox.desktop",
            ),
        ] {
            // The one that is on the `PATH` may only lead to it.
            put(&root.join("usr/bin").join(browser.word()));
            assert!(!is_shut_in(browser));
            put(&root.join(place));
            assert!(is_shut_in(browser), "{place}");
        }
    }

    #[test]
    fn a_folder_stands_in_for_the_computer() {
        let folders = testing::Folders::new("find-root");
        let machine = Machine::under(&folders.0.data);
        assert_eq!(machine.browsers(), []);
        for browser in [Browser::Firefox, Browser::Chrome] {
            machine.add(browser);
        }
        let found = machine.browsers();
        let names: Vec<_> = found.iter().map(|found| found.browser).collect();
        assert_eq!(names, [Browser::Chrome, Browser::Firefox]);
        // Nothing outside of the folder is looked at.
        for browser in Browser::ALL {
            for place in machine.places(browser) {
                assert!(place.path.starts_with(&folders.0.data), "{place:?}");
            }
        }
    }
}
