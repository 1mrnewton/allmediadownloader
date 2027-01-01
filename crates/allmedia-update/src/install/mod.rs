//! Puts a checked update in the place of the app, and starts it.
//!
//! What can go wrong is looked for before anything is changed. What is changed
//! is one name, at the very end: until then the old app is at its place, and
//! from then on the new one. What a process that was cut off leaves over is
//! beside it, and [`Updates::clean_after`] removes it.

pub(crate) mod bundle;
mod error;
pub(crate) mod image;
mod place;
#[cfg(all(test, target_os = "macos"))]
mod real_tests;
mod running;
mod start;
#[cfg(all(test, unix))]
mod tests;
pub(crate) mod tools;

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use tracing::{info, warn};

pub use error::InstallError;
pub use running::{AppImage, Running};
pub use start::wait_for_old_version;

use self::{
    bundle::About,
    image::Image,
    running::Place,
    tools::{Real, Step, Tools},
};
use crate::{
    Error, Ready, Updates, Version,
    folder::{Folder, failed, for_owner_only, is_intact},
    updates::blocking,
};

/// An update that can be put in place. Nothing has been changed yet.
#[derive(Debug)]
#[must_use = "it does nothing before `carry_out`"]
pub struct Install {
    ready: Ready,
    running: Version,
    /// The program that runs, where it was when it was started.
    program: PathBuf,
    place: Place,
    tools: Arc<dyn Tools>,
}

/// An update that is in place. The process that did it is still the old
/// version.
#[derive(Debug)]
#[must_use = "the new version does not run before `start_again`"]
pub struct Installed {
    program: Option<PathBuf>,
    tools: Arc<dyn Tools>,
}

impl Install {
    /// Says whether `ready` can take the place of `running`, or why not. Reads
    /// a few facts about files, and changes nothing.
    ///
    /// `ready` is what [`Updates::ready`] gave out just now, not before the
    /// user was asked.
    pub fn plan(ready: &Ready, running: &Running) -> Result<Self, InstallError> {
        Self::plan_with(ready, running, Arc::new(Real))
    }

    fn plan_with(
        ready: &Ready,
        running: &Running,
        tools: Arc<dyn Tools>,
    ) -> Result<Self, InstallError> {
        let place = running.place()?;
        let ending = ready.path.extension().unwrap_or_default();
        if !ending.eq_ignore_ascii_case(place.ending()) {
            return Err(InstallError::WrongSystem(running.system));
        }
        if ready.version <= running.version {
            return Err(InstallError::NotNewer {
                found: ready.version.clone(),
                running: running.version.clone(),
            });
        }
        place.check(&running.version)?;
        Ok(Self {
            ready: ready.clone(),
            running: running.version.clone(),
            program: running.program.clone(),
            place,
            tools,
        })
    }

    /// The app that will be replaced. `None` on Windows, where that is up to
    /// the installer.
    pub fn replaces(&self) -> Option<&Path> {
        self.place.path()
    }

    /// Puts the update in place. Takes a few seconds.
    ///
    /// Before this, the caller has paused what is running and saved
    /// everything: on Windows it starts the installer, which wants the app to
    /// end. After an error the old app is still at its place, and may go on;
    /// only after [`InstallError::NotPutBack`] and
    /// [`InstallError::PlaceTaken`] it is somewhere else.
    ///
    /// If the future is dropped, the work is still brought to its end.
    /// [`Error::Busy`] while a download into the folder is going on.
    pub async fn carry_out(self) -> Result<Installed, InstallError> {
        let path = self.ready.path.clone();
        blocking(&path, move || self.work()).await
    }

    fn work(self) -> Result<Installed, InstallError> {
        // Relative paths and links go no further than here.
        let file = match self.ready.path.canonicalize() {
            Ok(file) => file,
            Err(_) => return Err(InstallError::Changed),
        };
        let folder = Folder::new(file.parent().unwrap_or(Path::new("/")).to_owned());
        // Nobody deletes the file meanwhile, or does the same.
        let _hold = folder.hold_downloads()?.ok_or(Error::Busy)?;
        if is_intact(&file, &self.ready.package)? != Some(true) {
            return Err(InstallError::Changed);
        }
        // Since the plan was made, and before anything beside it is deleted.
        self.place.check(&self.running)?;
        let program = match &self.place {
            Place::Bundle(app) => {
                self.make_room(folder.path())?;
                Some(self.replace_bundle(&file, folder.path(), app)?)
            }
            Place::AppImage(app) => {
                self.make_room(folder.path())?;
                self.replace_appimage(&file, app)?;
                Some(app.clone())
            }
            Place::Installer => {
                self.start_installer(&file)?;
                None
            }
        };
        info!(version = %self.ready.version, "the update is in place");
        Ok(Installed {
            program,
            tools: self.tools,
        })
    }

    /// Removes what an install before this one left over. An image that is
    /// still attached is in the way of the next one. What can't be deleted
    /// beside the app is not: the new one gets another name.
    fn make_room(&self, folder: &Path) -> Result<(), Error> {
        image::tidy(&*self.tools, folder)?;
        if let Err(e) = place::tidy(&*self.tools, &self.place) {
            warn!(error = ?e, "what an update left over can't be deleted");
        }
        Ok(())
    }

    /// Returns the program of the new app.
    fn replace_bundle(
        &self,
        file: &Path,
        folder: &Path,
        app: &Path,
    ) -> Result<PathBuf, InstallError> {
        let tools = &*self.tools;
        // What is wrong with it is said later: it can be the app of somebody
        // else, and the update tells.
        let (there, id) = (About::read(app), bundle::id_of(app));
        let team = bundle::team_of(tools, app);
        let new = place::new_beside(app)?;
        let work = || {
            let image = Image::attach(tools, file, folder)?;
            tools.reached(Step::Attached);
            let theirs = image.app()?;
            let update = about_update(&theirs)?;
            let is_other = id.is_some_and(|id| id != update.id);
            if is_other && !there.as_ref().is_ok_and(|app| self.is_what_runs(app)) {
                return Err(gone(app));
            }
            let ours = there?;
            self.is_no_step_back(&ours)?;
            let team = team?;
            self.check(&theirs, &ours, team.as_deref())?;
            tools.reached(Step::Checked);
            tools::copy(tools, &theirs, &new)?;
            tools.reached(Step::Copied);
            drop(image);
            tools.reached(Step::Detached);

            // What was right in the image has to be right in the copy.
            let about = self.check(&new, &ours, team.as_deref())?;
            place::sync_all(&new).map_err(failed(&new))?;
            tools.reached(Step::CopyChecked);
            // All this took some seconds, in which the user can have moved
            // the app or put another one there.
            self.place.check(&self.running)?;
            let may_go = |path: &Path| match place::bundle_at(path) {
                Some(there) if there.id == ours.id => self.is_no_step_back(&there),
                // It belongs to somebody else, and ours is not there.
                _ => Err(gone(app)),
            };
            may_go(app)?;
            place::swap(tools, app, &new, &may_go)?;
            Ok(about.program(app))
        };
        work().inspect_err(|e| {
            // Without an app at its place, the copy is one of the two that are
            // left.
            if !matches!(e, InstallError::NotPutBack { .. }) {
                let _ = tools.remove(&new);
            }
        })
    }

    /// Whether the app at the place, `there`, is the one that runs, as far as
    /// that can be told: it has the version, and the program. The app that runs
    /// does not know its own identifier. If that of the update is another one,
    /// this tells which of the two is not ours.
    fn is_what_runs(&self, there: &About) -> bool {
        there.version == self.running.without_pre() && self.program.is_file()
    }

    /// Whether the app at the place, `ours`, is no newer than the update. It
    /// need not be the version that is running: the user can have put a newer
    /// one there and not started it yet.
    fn is_no_step_back(&self, ours: &About) -> Result<(), InstallError> {
        // As in `check`: one with the same number can be a test version of it.
        match ours.version > self.ready.version.without_pre() {
            true => Err(InstallError::NewerInstalled {
                found: self.ready.version.clone(),
                installed: ours.version.clone(),
            }),
            false => Ok(()),
        }
    }

    /// Whether the app at `path`, out of the update, is the one to take the place of `ours`.
    fn check(&self, path: &Path, ours: &About, team: Option<&str>) -> Result<About, InstallError> {
        let about = about_update(path)?;
        if about.id != ours.id {
            return Err(InstallError::OtherApp(about.id));
        }
        // An `Info.plist` has no `-beta.1`, so 1.0.0 is right for 1.0.0-beta.2.
        // That this is newer than what runs is known from the manifest.
        let expected = self.ready.version.without_pre();
        if about.version != expected {
            return Err(match about.version <= self.running {
                true => InstallError::NotNewer {
                    found: about.version,
                    running: self.running.clone(),
                },
                false => InstallError::OtherVersion {
                    found: about.version,
                    expected,
                },
            });
        }
        bundle::check_seal(&*self.tools, path, team)?;
        // The manifest may say nothing of this, or something wrong.
        about.starts_on(self.tools.os_version())?;
        Ok(about)
    }

    fn replace_appimage(&self, file: &Path, app: &Path) -> Result<(), InstallError> {
        let tools = &*self.tools;
        let new = place::new_beside(app)?;
        let copy = || -> io::Result<()> {
            let mut options = File::options();
            options.write(true).create_new(true);
            let mut to = for_owner_only(&mut options).open(&new)?;
            io::copy(&mut File::open(file)?, &mut to)?;
            to.sync_all()
        };
        let work = || {
            copy().map_err(failed(&new))?;
            tools.reached(Step::Copied);
            // The copy, because it is the copy that will run.
            if is_intact(&new, &self.ready.package)? != Some(true) {
                return Err(InstallError::Changed);
            }
            // Not where the user has taken it away from meanwhile.
            self.place.check(&self.running)?;
            make_program(&new, app).map_err(failed(&new))?;
            tools.reached(Step::CopyChecked);
            fs::rename(&new, app).map_err(failed(app))?;
            tools.reached(Step::Swapped);
            Ok(())
        };
        work().inspect_err(|_| {
            let _ = tools.remove(&new);
        })
    }

    fn start_installer(&self, file: &Path) -> Result<(), InstallError> {
        let system = env::var_os("SystemRoot").map(PathBuf::from);
        let system = system.filter(|path| path.is_absolute());
        let system = system.unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let program = system.join("System32").join("msiexec.exe");
        // The path as it was given: the installer does not read the long form
        // that a path without links has on Windows.
        let file = std::path::absolute(&self.ready.path).unwrap_or_else(|_| file.to_owned());
        let args = [OsStr::new("/i"), file.as_os_str()];
        let started = self.tools.start(&program, &args, Stdio::null());
        started.map_err(|e| tools::failed(program, e.to_string()))
    }
}

impl Installed {
    /// Has the new version start with `args` once this process has ended, and
    /// not before. The caller ends right after this.
    ///
    /// It counts on [`wait_for_old_version`] in the new version. On Windows it
    /// does nothing: the installer is at work there, and a program that waits
    /// would be in its way.
    pub fn start_again<A: Into<OsString>>(
        self,
        args: impl IntoIterator<Item = A>,
    ) -> Result<(), InstallError> {
        let args: Vec<_> = args.into_iter().map(Into::into).collect();
        match &self.program {
            Some(program) => start::start(&*self.tools, program, &args),
            None => Ok(()),
        }
    }
}

impl Updates {
    /// Like [`Updates::clean`], and also removes what an install left beside
    /// the app: the version before, or what is left of one that was cut off.
    ///
    /// For once after the start, when it is certain that the app works. Until
    /// then the version before is still there.
    pub async fn clean_after(&self, running: &Running) -> Result<(), Error> {
        self.clean().await?;
        let Ok(place) = running.place() else {
            // Nothing was ever installed from here.
            return Ok(());
        };
        self.on_disk(move |inner| {
            let folder = &inner.folder;
            // Without the folder there is no update that somebody could be
            // putting in place just now.
            let _hold = match folder.path().exists() {
                true => Some(folder.hold_downloads()?.ok_or(Error::Busy)?),
                false => None,
            };
            tidy(&Real, folder.path(), &place)
        })
        .await
    }
}

/// What the app at `path`, out of the update, says of itself.
fn about_update(path: &Path) -> Result<About, InstallError> {
    About::read(path).map_err(|_| {
        // Nobody can look there: the image is detached by then.
        InstallError::UpdateUnreadable("no Info.plist that can be read".to_owned())
    })
}

/// The app is not at its place `app`, and no copy of it is known.
fn gone(app: &Path) -> InstallError {
    InstallError::Gone {
        app: app.to_owned(),
        old: None,
    }
}

/// Removes what an install that was cut off left in the folder of the
/// downloads and beside the app. The caller holds the lock on the downloads.
fn tidy(tools: &dyn Tools, folder: &Path, place: &Place) -> Result<(), Error> {
    image::tidy(tools, folder)?;
    place::tidy(tools, place)
}

/// Gives `new` the rights that `old` has, and that of its user to run it.
#[cfg(unix)]
fn make_program(new: &Path, old: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(old)?.permissions().mode() & 0o777;
    fs::set_permissions(new, fs::Permissions::from_mode(mode | 0o700))
}

#[cfg(not(unix))]
fn make_program(_: &Path, _: &Path) -> io::Result<()> {
    Ok(())
}
