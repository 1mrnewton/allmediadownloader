use std::{error, fmt, io, path::PathBuf};

use crate::{Error, OsVersion, System, Version};

/// Why an update was not put in place. The app that is installed is still
/// there and complete, but after [`InstallError::NotPutBack`] and
/// [`InstallError::PlaceTaken`] not at its place.
///
/// The first six say that this copy of the app never can or never may
/// replace itself, or not where it is now. The user has to update it another
/// way.
#[derive(Debug)]
#[non_exhaustive]
pub enum InstallError {
    /// The app came with a package manager (`.deb`, Flatpak), which updates it.
    PackageManager,
    /// The program runs from no place where an installed app is, such as the
    /// folder that cargo builds in.
    NotInstalled(PathBuf),
    /// The file is not one that installs on this system.
    WrongSystem(Option<System>),
    /// The user has no right to change the folder the app is in.
    NotWritable(PathBuf),
    /// What would be replaced is a link, or belongs to somebody else.
    NotOurs(PathBuf),
    /// The app was moved, renamed or deleted since it was started.
    Gone {
        /// Where it was started from.
        app: PathBuf,
        /// An old version of it under a hidden name beside that, if there is
        /// one. After [`InstallError::NotPutBack`] it is the one that runs.
        old: Option<PathBuf>,
    },
    /// The file has changed since [`Updates::ready`](crate::Updates::ready)
    /// gave it out, or is gone.
    Changed,
    /// It is not newer than what is running.
    NotNewer { found: Version, running: Version },
    /// The app at its place is newer than the update: the user put it there
    /// while an older one is running. It only has to be started.
    NewerInstalled { found: Version, installed: Version },
    /// It is newer, and not the version the manifest spoke of.
    OtherVersion { found: Version, expected: Version },
    /// There is no app in the disk image.
    NoApp,
    /// There is more than one app in the disk image.
    SeveralApps,
    /// It is another app. Holds its bundle identifier.
    OtherApp(String),
    /// An app that does not say what it is, in the way every app does.
    Unreadable(PathBuf),
    /// The system's own signature of the app is missing, or does not fit what
    /// is in it. Holds what `codesign` said.
    BrokenSeal(String),
    /// The new app is not signed by the team that signed the running one.
    OtherTeam,
    /// The new app does not start on this version of macOS, whatever the
    /// manifest said.
    NeedsOs {
        min: OsVersion,
        /// The version there is. `None` if it can't be told.
        this: Option<OsVersion>,
    },
    /// A program of the system could not do its part.
    Tool { program: PathBuf, said: String },
    /// The old app was moved aside, and then neither the new one could be put
    /// in its place nor the old one back. There is no app at `app` now; both
    /// are whole at `old` and `new`, under hidden names, and nothing deletes
    /// them as long as that is so. The user has to rename one of them by hand,
    /// so show this. Only on a disk that can't exchange two names.
    NotPutBack {
        app: PathBuf,
        old: PathBuf,
        new: PathBuf,
        source: io::Error,
    },
    /// The old app was moved aside, and before the new one could be put in its
    /// place, somebody else put something there. That was left alone. The old
    /// app is whole at `old`, under a hidden name. Only on a disk that can't
    /// exchange two names.
    PlaceTaken {
        app: PathBuf,
        /// As long as no app is at `app`, nothing deletes it. Otherwise the
        /// next install or [`clean_after`](crate::Updates::clean_after) does.
        old: PathBuf,
        /// Whether it is an app that is at `app` now.
        is_app: bool,
    },
    /// [`Error::Busy`], or a file that could not be read or written.
    Files(Error),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PackageManager => {
                f.write_str("the package manager that installed this app updates it")
            }
            Self::NotInstalled(path) => write!(f, "{} is not an installed app", path.display()),
            Self::WrongSystem(Some(system)) => {
                write!(f, "the update is not a file that installs on {system}")
            }
            Self::WrongSystem(None) => f.write_str("there are no updates for this system"),
            Self::NotWritable(path) => write!(f, "no right to change {}", path.display()),
            Self::NotOurs(path) => write!(
                f,
                "{} is a link or belongs to another user, and is not replaced",
                path.display()
            ),
            Self::Gone { app, old: None } => write!(
                f,
                "the app is no longer at {}. Open it from where it is now",
                app.display()
            ),
            Self::Gone {
                app,
                old: Some(old),
            } => write!(
                f,
                "the app is no longer at {}. There is a copy at {}",
                app.display(),
                old.display()
            ),
            Self::Changed => f.write_str("the downloaded update has changed or is gone"),
            Self::NotNewer { found, running } => {
                write!(f, "the update is version {found}, and {running} is running")
            }
            Self::NewerInstalled { found, installed } => write!(
                f,
                "the update is version {found}, and the newer {installed} is installed already"
            ),
            Self::OtherVersion { found, expected } => {
                write!(f, "the update is version {found} and should be {expected}")
            }
            Self::NoApp => f.write_str("there is no app in the update"),
            Self::SeveralApps => f.write_str("there is more than one app in the update"),
            Self::OtherApp(id) => write!(f, "the update is another app, {id}"),
            Self::Unreadable(path) => {
                write!(f, "{} does not say which app it is", path.display())
            }
            Self::BrokenSeal(said) => write!(f, "the signature of the app is not valid: {said}"),
            Self::OtherTeam => f.write_str("the update is not signed by the makers of this app"),
            Self::NeedsOs {
                min,
                this: Some(this),
            } => write!(f, "the update needs macOS {min}, and this is macOS {this}"),
            Self::NeedsOs { min, this: None } => write!(
                f,
                "the update needs macOS {min}, and which version this is can't be told"
            ),
            Self::Tool { program, said } => write!(f, "{} failed: {said}", program.display()),
            Self::NotPutBack {
                app, old, source, ..
            } => write!(
                f,
                "the app is no longer at {}. It is whole at {}, and could not be put back: {source}",
                app.display(),
                old.display()
            ),
            Self::PlaceTaken {
                app, is_app: true, ..
            } => write!(
                f,
                "another app was put at {} during the update, and is left there",
                app.display()
            ),
            Self::PlaceTaken { app, old, .. } => write!(
                f,
                "something else was put at {} during the update, and is left there. \
                 The app is whole at {}",
                app.display(),
                old.display()
            ),
            Self::Files(e) => e.fmt(f),
        }
    }
}

impl error::Error for InstallError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::NotPutBack { source, .. } => Some(source),
            Self::Files(e) => e.source(),
            _ => None,
        }
    }
}

impl From<Error> for InstallError {
    fn from(e: Error) -> Self {
        Self::Files(e)
    }
}
