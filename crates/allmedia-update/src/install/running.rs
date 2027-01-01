//! What is running, and whether it is something that can be replaced.

use std::{
    env, io, iter,
    path::{Path, PathBuf},
};

use super::{InstallError, place};
use crate::{System, Version};

/// Where the packages of a Linux system, Flatpak, Snap and Nix put programs.
const PACKAGED: [&str; 7] = ["/usr", "/opt", "/app", "/snap", "/nix", "/gnu", "/var/lib"];

/// How many links are followed, one after the other.
const MOST_LINKS: usize = 16;

/// The app as it runs now: which version, and from where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub version: Version,
    /// Decides how an update is put in place. `None`: not at all.
    pub system: Option<System>,
    /// The program itself.
    pub program: PathBuf,
    /// The AppImage the program may be in. Only on Linux.
    pub appimage: Option<AppImage>,
    /// Where the installer puts the programs of this user. Only on Windows.
    pub programs: Option<PathBuf>,
}

/// What the start of an AppImage tells the program in it.
///
/// Other programs hand these on to what they start: in a terminal that is an
/// AppImage, both speak of the terminal. So the program counts as part of the
/// AppImage only if it is in `folder`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppImage {
    /// The AppImage, from `$APPIMAGE`.
    pub file: PathBuf,
    /// Where its content is while it runs, from `$APPDIR`.
    pub folder: PathBuf,
}

/// What an update takes the place of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Place {
    /// The folder of an app on a Mac.
    Bundle(PathBuf),
    AppImage(PathBuf),
    /// Windows: its installer knows.
    Installer,
}

impl Running {
    /// The program that asks. `version` is its own, with the `-beta.1` that an
    /// app on a Mac can't have in its `Info.plist`.
    pub fn this(version: Version) -> io::Result<Self> {
        let path = |name| env::var_os(name).map(PathBuf::from);
        let appimage = path("APPIMAGE").zip(path("APPDIR"));
        Ok(Self {
            version,
            system: System::current(),
            program: env::current_exe()?,
            appimage: appimage.map(|(file, folder)| AppImage { file, folder }),
            programs: path("LOCALAPPDATA").map(|data| data.join("Programs")),
        })
    }

    /// What an update would replace, whether that is allowed or not.
    pub(crate) fn place(&self) -> Result<Place, InstallError> {
        let program = real(&self.program);
        let not_installed = || InstallError::NotInstalled(self.program.clone());
        match self.system {
            None => Err(InstallError::WrongSystem(None)),
            Some(System::MacosAarch64 | System::MacosX86_64) => bundle_of(&program)
                .map(Place::Bundle)
                .ok_or_else(not_installed),
            Some(System::WindowsX86_64) => match &self.programs {
                Some(programs) if program.starts_with(real(programs)) => Ok(Place::Installer),
                _ => Err(not_installed()),
            },
            Some(System::LinuxX86_64 | System::LinuxAarch64) => match &self.appimage {
                Some(image) if program.starts_with(real(&image.folder)) => {
                    Ok(Place::AppImage(image.file.clone()))
                }
                _ if PACKAGED.iter().any(|above| program.starts_with(above)) => {
                    Err(InstallError::PackageManager)
                }
                _ => Err(not_installed()),
            },
        }
    }
}

impl Place {
    /// How the name of a file ends that can take this place.
    pub(crate) fn ending(&self) -> &'static str {
        match self {
            Self::Bundle(_) => "dmg",
            Self::AppImage(_) => "AppImage",
            Self::Installer => "msi",
        }
    }

    /// What is replaced, if it is this crate that does it.
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Bundle(path) | Self::AppImage(path) => Some(path),
            Self::Installer => None,
        }
    }

    /// Whether the app is still there, and whether this user may replace it.
    /// If an install was cut off between two renames, something else can be
    /// there by now. `running` is the version that asks.
    pub(crate) fn check(&self, running: &Version) -> Result<(), InstallError> {
        let Some(path) = self.path() else {
            return Ok(());
        };
        // The app on a Mac was looked for at the end of all links. The path of
        // an AppImage is what somebody wrote into a variable.
        if !path.is_absolute() {
            return Err(InstallError::NotOurs(path.to_owned()));
        }
        let gone = |app: PathBuf| InstallError::Gone {
            old: place::old_beside(&app, running),
            app,
        };
        let about = path.symlink_metadata().map_err(|e| match is_nothing(&e) {
            true => gone(path.to_owned()),
            false => InstallError::NotWritable(path.to_owned()),
        })?;
        if matches!(self, Self::Bundle(_)) {
            // Started through links, and moved since: links that lead to the
            // app were followed when its place was looked for.
            let mut end = path.to_owned();
            for app in with_links(path) {
                if app.symlink_metadata().is_err_and(|e| is_nothing(&e)) {
                    return Err(gone(app));
                }
                if !place::holds_bundle(&app)
                    && let Some(old) = place::old_beside(&app, running)
                {
                    let is_app = false;
                    return Err(InstallError::PlaceTaken { app, old, is_app });
                }
                end = app;
            }
            // They lead in a circle, or too far.
            if end.is_symlink() {
                return Err(gone(path.to_owned()));
            }
            // The leftovers beside it can tell that an app is not ours.
            let is_foreign =
                !place::holds_bundle(path) && place::olds_beside(path).next().is_some();
            if about.is_file() || (about.is_dir() && is_foreign) {
                return Err(gone(path.to_owned()));
            }
        }
        let is_right = match self {
            Self::AppImage(_) => about.is_file(),
            _ => about.is_dir(),
        };
        if !is_right || !place::is_ours(&about) {
            return Err(InstallError::NotOurs(path.to_owned()));
        }
        match path.parent() {
            Some(folder) if place::may_change(folder) => Ok(()),
            _ => Err(InstallError::NotWritable(path.to_owned())),
        }
    }
}

/// `path`, and if that is a link, where it leads, and so on. The last one is a
/// link only if there are more than are followed, as in a circle.
fn with_links(path: &Path) -> impl Iterator<Item = PathBuf> {
    let next = |link: &PathBuf| {
        let to = link.read_link().ok()?;
        Some(link.parent().unwrap_or(link).join(to))
    };
    iter::successors(Some(path.to_owned()), next).take(1 + MOST_LINKS)
}

/// Whether an error says that nothing is at a path.
fn is_nothing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// `App.app` for `App.app/Contents/MacOS/program`.
fn bundle_of(program: &Path) -> Option<PathBuf> {
    let folder = program.parent().filter(|path| path.ends_with("MacOS"))?;
    let contents = folder.parent().filter(|path| path.ends_with("Contents"))?;
    let is_app = |path: &&Path| path.extension().is_some_and(|end| end == "app");
    contents.parent().filter(is_app).map(Path::to_owned)
}

/// The path without links. As it is, if there is nothing there.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(system: System, program: &str) -> Running {
        Running {
            version: "0.1.0".parse().unwrap(),
            system: Some(system),
            program: program.into(),
            appimage: None,
            programs: None,
        }
    }

    #[test]
    fn only_an_app_on_a_mac_is_one() {
        let place = |program| running(System::MacosAarch64, program).place();
        let app = "/Applications/No such: \"$(x)\".app";
        let program = format!("{app}/Contents/MacOS/allmedia");
        assert_eq!(place(&program).unwrap(), Place::Bundle(app.into()));
        for program in [
            "/dev/allmedia/target/debug/allmedia",
            "/x/A.app/Contents/Resources/allmedia",
            "/x/A.app/allmedia",
            "/x/A/Contents/MacOS/allmedia",
            "/Contents/MacOS/allmedia",
            "allmedia",
        ] {
            let refused = place(program).unwrap_err();
            assert!(
                matches!(&refused, InstallError::NotInstalled(path) if path == Path::new(program)),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn what_a_package_manager_brought_is_left_to_it() {
        for program in [
            "/usr/lib/allmediadownloader/allmedia",
            "/app/bin/allmedia",
            "/nix/store/x/bin/allmedia",
        ] {
            let mut deb = running(System::LinuxX86_64, program);
            let refused = deb.place().unwrap_err();
            assert!(matches!(refused, InstallError::PackageManager), "{program}");
            // Started from a terminal that is an AppImage.
            deb.appimage = Some(AppImage {
                file: "/home/x/Terminal.AppImage".into(),
                folder: "/tmp/.mount_Termin".into(),
            });
            let refused = deb.place().unwrap_err();
            assert!(matches!(refused, InstallError::PackageManager), "{program}");
        }
        let cargo = running(System::LinuxX86_64, "/home/x/target/debug/allmedia");
        assert!(matches!(cargo.place(), Err(InstallError::NotInstalled(_))));
    }

    #[test]
    fn a_program_in_an_appimage_is_replaced_with_all_of_it() {
        let mut app = running(
            System::LinuxAarch64,
            "/tmp/.mount_All/usr/lib/allmediadownloader/allmedia",
        );
        app.appimage = Some(AppImage {
            file: "/home/x/All.AppImage".into(),
            folder: "/tmp/.mount_All".into(),
        });
        let place = app.place().unwrap();
        assert_eq!(place, Place::AppImage("/home/x/All.AppImage".into()));
    }

    #[test]
    fn on_windows_only_what_was_installed_for_the_user() {
        let mut app = running(System::WindowsX86_64, "/data/Programs/App/allmedia.exe");
        assert!(matches!(app.place(), Err(InstallError::NotInstalled(_))));
        app.programs = Some("/data/Programs".into());
        assert_eq!(app.place().unwrap(), Place::Installer);
        app.program = "/dev/target/debug/allmedia.exe".into();
        assert!(matches!(app.place(), Err(InstallError::NotInstalled(_))));
    }

    #[test]
    fn a_system_without_updates_has_none() {
        let mut app = running(System::MacosAarch64, "/A.app/Contents/MacOS/a");
        app.system = None;
        assert!(matches!(app.place(), Err(InstallError::WrongSystem(None))));
    }
}
