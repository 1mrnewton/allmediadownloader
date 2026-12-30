//! Where the extension's folder is, which the user shows to the browser.
//!
//! A package has it beside the programs, once for the browsers made from
//! Chromium and once for Firefox, whose manifest differs. `packaging/` puts
//! both there. In a build from cargo it is the one in the repository.

use std::{
    env,
    path::{Path, PathBuf},
};

use super::Browser;

/// The folder in the package, beside the programs. In a bundle of macOS it
/// lies where such a bundle keeps its files.
const PACKAGED: [&str; 2] = ["browser-extension", "../Resources/browser-extension"];
const MANIFEST: &str = "manifest.json";

/// Whether the extension can be shown to a browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Extension {
    At(PathBuf),
    /// The app runs from a place that is gone when it ends, as an AppImage
    /// does and an app that macOS started from where it was downloaded. A
    /// browser that was shown it would look for it there the next day.
    Passing(Passing),
    /// In the repository: the one for Firefox has to be made first.
    NotMade,
    Missing,
}

/// Why the place of the app does not last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Passing {
    /// Its file is mounted for as long as it runs.
    AppImage,
    /// macOS runs a downloaded app from a copy until somebody has moved it.
    Translocated,
}

/// The folder with the programs of this app.
#[derive(Clone, Debug)]
pub(crate) struct Folders {
    programs: PathBuf,
    /// Where the AppImage is mounted that this runs from, if it does:
    /// <https://docs.appimage.org/packaging-guide/environment-variables.html>.
    mounted: Option<PathBuf>,
}

impl Folders {
    pub(crate) fn here() -> Self {
        // The app may have been started by a link to it, as from `/usr/bin`.
        let program = env::current_exe().and_then(|program| program.canonicalize());
        let program = program.ok();
        let programs = program.as_deref().and_then(Path::parent);
        let mounted = env::var_os("APPDIR").filter(|_| env::var_os("APPIMAGE").is_some());
        Self {
            programs: programs.map(Path::to_owned).unwrap_or_default(),
            mounted: mounted.map(PathBuf::from),
        }
    }

    /// The folder that the app itself and the native host are in.
    pub(crate) fn programs(&self) -> &Path {
        &self.programs
    }

    /// The folder to show to this browser. Looks at the disk.
    pub(crate) fn extension(&self, browser: Browser) -> Extension {
        if let Some(why) = self.passing() {
            return Extension::Passing(why);
        }
        let kind = match browser {
            Browser::Firefox => "firefox",
            Browser::Chrome | Browser::Edge | Browser::Chromium => "chromium",
        };
        let packaged = PACKAGED.iter().map(|folder| self.programs.join(folder));
        for folder in packaged {
            if let Ok(folder) = folder.join(kind).canonicalize()
                && folder.join(MANIFEST).is_file()
            {
                return Extension::At(plain(folder));
            }
        }
        let Some(repository) = self.repository() else {
            return Extension::Missing;
        };
        let folder = match browser {
            Browser::Firefox => repository.join("target").join("browser-firefox"),
            _ => repository.join("extensions").join("browser"),
        };
        if folder.join(MANIFEST).is_file() {
            Extension::At(plain(folder))
        } else {
            Extension::NotMade
        }
    }

    fn passing(&self) -> Option<Passing> {
        let mounted = self.mounted.as_deref();
        if mounted.is_some_and(|mounted| self.programs.starts_with(mounted)) {
            return Some(Passing::AppImage);
        }
        let mut parts = self.programs.iter();
        let is_copy = parts.any(|part| part == "AppTranslocation");
        is_copy.then_some(Passing::Translocated)
    }

    /// The repository, if cargo has built this program into its `target`:
    /// into `debug`, that of another system, or `deps` in one of those.
    fn repository(&self) -> Option<&Path> {
        let mut above = self.programs.ancestors().skip(1).take(3);
        let target = above.find(|folder| folder.ends_with("target"))?;
        let repository = target.parent()?;
        let extension = repository.join("extensions").join("browser");
        extension.join(MANIFEST).is_file().then_some(repository)
    }
}

/// Without the `\\?\` that Windows puts in front of a path that was looked up,
/// and that the windows in which a folder is chosen don't take.
fn plain(path: PathBuf) -> PathBuf {
    let text = path.to_str().and_then(|path| path.strip_prefix(r"\\?\"));
    match text {
        Some(plain) if plain.as_bytes().get(1) == Some(&b':') => plain.into(),
        _ => path,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use crate::testing;

    impl Folders {
        /// An app whose programs are in this folder.
        pub(crate) fn of(programs: &Path) -> Self {
            Self {
                programs: programs.to_owned(),
                mounted: None,
            }
        }
    }

    /// A folder with a manifest in it.
    pub(crate) fn put_extension(folder: &Path) {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join(MANIFEST), "{}").unwrap();
    }

    #[test]
    fn a_package_has_the_folder_beside_the_programs() {
        for (programs, extension) in [
            ("lib", "lib/browser-extension"),
            (
                "App.app/Contents/MacOS",
                "App.app/Contents/Resources/browser-extension",
            ),
        ] {
            let folders = testing::Folders::new("ext-package");
            // As it is looked up.
            let room = folders.0.data.canonicalize().unwrap();
            let programs = room.join(programs);
            fs::create_dir_all(&programs).unwrap();
            let app = Folders::of(&programs);
            assert_eq!(app.extension(Browser::Chrome), Extension::Missing);
            put_extension(&room.join(extension).join("chromium"));
            assert_eq!(app.extension(Browser::Firefox), Extension::Missing);
            put_extension(&room.join(extension).join("firefox"));
            for browser in Browser::ALL {
                let kind = match browser {
                    Browser::Firefox => "firefox",
                    _ => "chromium",
                };
                let at = Extension::At(room.join(extension).join(kind));
                assert_eq!(app.extension(browser), at);
            }
        }
    }

    #[test]
    fn a_build_from_cargo_has_that_of_the_repository() {
        let folders = testing::Folders::new("ext-cargo");
        let room = &folders.0.data;
        let programs = room.join("target/debug");
        fs::create_dir_all(&programs).unwrap();
        let app = Folders::of(&programs);
        assert_eq!(app.extension(Browser::Edge), Extension::Missing);
        put_extension(&room.join("extensions/browser"));
        let at = |folder: &str| Extension::At(room.join(folder));
        assert_eq!(app.extension(Browser::Edge), at("extensions/browser"));
        assert_eq!(app.extension(Browser::Firefox), Extension::NotMade);
        put_extension(&room.join("target/browser-firefox"));
        assert_eq!(
            app.extension(Browser::Firefox),
            at("target/browser-firefox")
        );
        // Somewhere else such a folder is nobody's.
        let app = Folders::of(&room.join("programs"));
        assert_eq!(app.extension(Browser::Edge), Extension::Missing);
    }

    #[test]
    fn a_build_of_this_repository_has_the_real_one() {
        let programs = testing::room().parent().unwrap().join("debug");
        let extension = Folders::of(&programs).extension(Browser::Chrome);
        let Extension::At(folder) = extension else {
            panic!("{extension:?}");
        };
        assert!(folder.ends_with("extensions/browser"));
        assert!(folder.join("background.js").is_file());
    }

    #[test]
    fn a_place_that_does_not_last_is_told() {
        let folders = testing::Folders::new("ext-passing");
        let mounted = folders.0.data.join("mount");
        let programs = mounted.join("usr/lib/allmediadownloader");
        put_extension(&programs.join("browser-extension/chromium"));
        let app = |mounted: Option<&Path>| Folders {
            mounted: mounted.map(Path::to_owned),
            ..Folders::of(&programs)
        };
        let passing = Extension::Passing(Passing::AppImage);
        assert_eq!(app(Some(&mounted)).extension(Browser::Chrome), passing);
        // That of another app, which has started this one.
        for other in [None, Some(Path::new("/tmp/.mount_other"))] {
            let extension = app(other).extension(Browser::Chrome);
            assert!(matches!(extension, Extension::At(_)), "{extension:?}");
        }
        let copy = "/private/var/folders/x/T/AppTranslocation/1-2/d/App.app/Contents/MacOS";
        let app = Folders::of(Path::new(copy));
        let passing = Extension::Passing(Passing::Translocated);
        assert_eq!(app.extension(Browser::Firefox), passing);
    }
}
