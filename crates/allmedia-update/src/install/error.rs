use std::{
    error, fmt, io,
    path::{Display, Path, PathBuf},
};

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
        /// Where it was started from. If that was a link, where it led in the
        /// end, or the link itself if it leads in a circle.
        app: PathBuf,
        /// The version that runs, if it is under a hidden name beside that, as
        /// after [`InstallError::NotPutBack`]. A leftover of another version is
        /// not named: the app is somewhere else then.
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
    /// The app at the place does not say what it is, in the way every app does.
    Unreadable(PathBuf),
    /// The app in the disk image does not say what it is or which macOS it
    /// needs, in the way every app does. Holds what can't be read.
    UpdateUnreadable(String),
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
    ///
    /// Or, on any other disk: something else came to the place at the last
    /// moment and was moved aside, and could not be put back. It is at `old`
    /// then, and the new app at `app`, which is also `new`.
    NotPutBack {
        app: PathBuf,
        old: PathBuf,
        new: PathBuf,
        source: io::Error,
    },
    /// The old app was moved aside, and before the new one could be put in its
    /// place, somebody else put something there. That was left alone. The old
    /// app is whole at `old`, under a hidden name. Only on a disk that can't
    /// exchange two names. Every later try of the version at `old` says the
    /// same as long as it is so.
    PlaceTaken {
        app: PathBuf,
        /// Nothing deletes it if `is_app` is false. Otherwise the next install
        /// or [`clean_after`](crate::Updates::clean_after) does.
        old: PathBuf,
        /// Whether it is this app that is at `app` now, in whatever version.
        /// An app of somebody else is not, nor is a link or a file.
        is_app: bool,
    },
    /// [`Error::Busy`], or a file that could not be read or written.
    Files(Error),
}

/// Sentences for people, to be shown as they are: what happened, and what to
/// do if there is something. What a program or the system said is not in them.
/// It is in the fields, and `{:?}` has it for a log.
///
/// They have at most 100 characters with the app's own name, but for four that
/// are longer on purpose, because the user can do nothing without a whole path.
/// The window has to give these room for about 150:
///
/// - [`InstallError::NotPutBack`], [`InstallError::Gone`] with an `old`, and
///   [`InstallError::PlaceTaken`] if it is not `is_app`: where the hidden copy
///   is, and what name it needs.
/// - [`InstallError::Files`] with an [`Error::Folder`]: what could not be read
///   or written, if its path is a long one.
impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PackageManager => {
                f.write_str("A package manager installed this app. Update it there.")
            }
            Self::NotInstalled(_) => write!(
                f,
                "This copy of the app isn’t installed, so it can’t replace itself. {BY_HAND}"
            ),
            Self::WrongSystem(Some(system)) => {
                write!(f, "The update isn’t for this system ({system}). {BY_HAND}")
            }
            Self::WrongSystem(None) => f.write_str("There are no updates for this system."),
            Self::NotWritable(path) => write!(
                f,
                "Can’t replace {} here. Move it to a folder you can change, then open it there.",
                name_of(path)
            ),
            Self::NotOurs(path) => write!(
                f,
                "{} is a link or belongs to another user. {BY_HAND}",
                name_of(path)
            ),
            Self::Gone { app, old: None } => write!(
                f,
                "{} is no longer at its place. Open it from where it is now, then try again.",
                name_of(app)
            ),
            Self::Gone {
                app,
                old: Some(old),
            } => write!(
                f,
                "The app is no longer at its place. Rename {} to {}, then try again.",
                old.display(),
                name_of(app)
            ),
            Self::Changed => f.write_str(
                "The downloaded update has changed or is gone. Check for updates to get it again.",
            ),
            Self::NotNewer { found, running } => write!(
                f,
                "The update is version {found}, and version {running} is running already."
            ),
            Self::NewerInstalled { found, installed } => write!(
                f,
                "Version {installed} is installed already, newer than the update ({found}). \
                 Restart to use it."
            ),
            Self::OtherVersion { found, expected } => write!(
                f,
                "The update is version {found}, not {expected}, so it wasn’t installed. {LATER}"
            ),
            Self::NoApp => write!(f, "There is no app in the update. {LATER}"),
            Self::SeveralApps => write!(f, "There is more than one app in the update. {LATER}"),
            Self::OtherApp(id) => write!(f, "The update is for another app ({id}). {LATER}"),
            Self::Unreadable(path) => write!(
                f,
                "Can’t tell which version {} is. {BY_HAND}",
                name_of(path)
            ),
            Self::UpdateUnreadable(_) => write!(
                f,
                "The update can’t be read, so it wasn’t installed. {LATER}"
            ),
            Self::BrokenSeal(_) => write!(
                f,
                "The update doesn’t fit its signature, so it wasn’t installed. {LATER}"
            ),
            Self::OtherTeam => write!(
                f,
                "The update isn’t signed by the app’s makers, so it wasn’t installed. {LATER}"
            ),
            Self::NeedsOs {
                min,
                this: Some(this),
            } => write!(
                f,
                "The update needs macOS {min}, and this Mac has macOS {this}. Update macOS first."
            ),
            Self::NeedsOs { min, this: None } => write!(
                f,
                "The update needs macOS {min}, and this Mac’s version isn’t known. {BY_HAND}"
            ),
            Self::Tool { program, .. } => write!(
                f,
                "The update couldn’t be installed, because {} failed. Try again.",
                name_of(program)
            ),
            Self::NotPutBack { app, old, .. } => write!(
                f,
                "The update failed, and the app couldn’t be put back. Rename {} to {}.",
                old.display(),
                name_of(app)
            ),
            Self::PlaceTaken {
                app, is_app: true, ..
            } => write!(
                f,
                "Another copy of {} took its place. Quit this one, then open that one.",
                name_of(app)
            ),
            Self::PlaceTaken { app, old, .. } => write!(
                f,
                "Something else is at the app’s place. Move it away, then rename {} to {}.",
                old.display(),
                name_of(app)
            ),
            Self::Files(e) => e.fmt(f),
        }
    }
}

/// What to do if this copy of the app can't replace itself.
const BY_HAND: &str = "Install the new version by hand.";

/// What to do if the update is not as it should be. Only its makers can put
/// that right.
const LATER: &str = "Check for updates again later.";

/// The last part of a path.
fn name_of(path: &Path) -> Display<'_> {
    Path::new(path.file_name().unwrap_or(path.as_os_str())).display()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules for messages in the design of the app.
    #[test]
    fn what_people_read_is_in_whole_sentences() {
        // Where it is, with the name it has.
        let path = || PathBuf::from("/Applications/All Media Downloader.app");
        let old = || PathBuf::from("/Applications/.All Media Downloader.app.update-old");
        let version = |text: &str| text.parse::<Version>().unwrap();
        let os = |text: &str| text.parse::<OsVersion>().unwrap();
        let raw = || "errno 42".to_owned();
        let files = |kind| {
            InstallError::Files(Error::Folder {
                path: path(),
                source: io::Error::new(kind, raw()),
            })
        };
        let all = [
            InstallError::PackageManager,
            InstallError::NotInstalled(path()),
            InstallError::WrongSystem(Some(System::MacosAarch64)),
            InstallError::WrongSystem(None),
            InstallError::NotWritable(path()),
            InstallError::NotOurs(path()),
            InstallError::Gone {
                app: path(),
                old: None,
            },
            InstallError::Gone {
                app: path(),
                old: Some(old()),
            },
            InstallError::Changed,
            InstallError::NotNewer {
                found: version("0.1.0"),
                running: version("0.2.0"),
            },
            InstallError::NewerInstalled {
                found: version("0.10.0-beta.2"),
                installed: version("0.11.0"),
            },
            InstallError::OtherVersion {
                found: version("0.11.0"),
                expected: version("0.10.0"),
            },
            InstallError::NoApp,
            InstallError::SeveralApps,
            InstallError::OtherApp("com.example.another-app".into()),
            InstallError::Unreadable(path()),
            InstallError::UpdateUnreadable(raw()),
            InstallError::BrokenSeal(raw()),
            InstallError::OtherTeam,
            InstallError::NeedsOs {
                min: os("27.10.1"),
                this: Some(os("27.0.1")),
            },
            InstallError::NeedsOs {
                min: os("27.10.1"),
                this: None,
            },
            InstallError::Tool {
                program: "/usr/bin/hdiutil".into(),
                said: raw(),
            },
            InstallError::NotPutBack {
                app: path(),
                old: old(),
                new: "/Applications/.All Media Downloader.app.update-new".into(),
                source: io::Error::other(raw()),
            },
            InstallError::PlaceTaken {
                app: path(),
                old: old(),
                is_app: true,
            },
            InstallError::PlaceTaken {
                app: path(),
                old: old(),
                is_app: false,
            },
            InstallError::Files(Error::Busy),
            files(io::ErrorKind::StorageFull),
            files(io::ErrorKind::PermissionDenied),
        ];
        for error in all {
            let said = error.to_string();
            assert!(said.starts_with(|c: char| c.is_uppercase() || c == '/'));
            assert!(said.ends_with('.') && !said.contains("  "), "{said}");
            // One that says what happened, and one that says what to do.
            assert!(said.matches(". ").count() <= 1, "{said}");
            // So that it fits where the app shows it.
            let is_long = matches!(
                error,
                InstallError::NotPutBack { .. }
                    | InstallError::Gone { old: Some(_), .. }
                    | InstallError::PlaceTaken { is_app: false, .. }
            );
            let most = if is_long { 150 } else { 100 };
            assert!(said.chars().count() <= most, "{said}");
            assert_eq!(said.contains(old().to_str().unwrap()), is_long, "{said}");
            for word in ["valid", "unexpected", "wrong", "errno", "'"] {
                assert!(!said.to_lowercase().contains(word), "{said}");
            }
            // For the log nothing of it is lost.
            let all = format!("{error:?}");
            let has_raw = matches!(
                error,
                InstallError::UpdateUnreadable(_)
                    | InstallError::BrokenSeal(_)
                    | InstallError::Tool { .. }
                    | InstallError::NotPutBack { .. }
                    | InstallError::Files(Error::Folder { .. })
            );
            assert_eq!(all.contains("errno 42"), has_raw, "{all}");
        }
    }
}
