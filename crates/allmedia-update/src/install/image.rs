//! A disk image, attached for as long as it takes to copy the app out of it.

use std::{
    ffi::OsStr,
    fs::{self, DirBuilder},
    io,
    path::{Path, PathBuf},
};

use tracing::warn;

use super::{
    InstallError,
    tools::{HDIUTIL, Tools, run},
};
use crate::{Error, folder::failed};

/// The folder an image is attached at, in the one of the downloads.
const MOUNT: &str = "mount";

/// An attached image. It is detached when this is dropped, whatever happened.
#[derive(Debug)]
pub(super) struct Image<'a> {
    tools: &'a dyn Tools,
    folder: PathBuf,
}

impl<'a> Image<'a> {
    /// Attaches `file` below `folder`, read-only, and without the Finder
    /// showing it. The caller holds the lock on the downloads, so nobody else
    /// uses that place.
    pub(super) fn attach(
        tools: &'a dyn Tools,
        file: &Path,
        folder: &Path,
    ) -> Result<Self, InstallError> {
        let image = Self {
            tools,
            folder: folder.join(MOUNT),
        };
        let builder = &mut DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
        builder
            .create(&image.folder)
            .map_err(failed(&image.folder))?;
        let args = [
            OsStr::new("attach"),
            file.as_os_str(),
            OsStr::new("-readonly"),
            OsStr::new("-nobrowse"),
            OsStr::new("-noautoopen"),
            OsStr::new("-mountpoint"),
            image.folder.as_os_str(),
        ];
        run(tools, HDIUTIL, &args)?;
        Ok(image)
    }

    /// The one app at the top of the image.
    pub(super) fn app(&self) -> Result<PathBuf, InstallError> {
        let mut apps = Vec::new();
        for entry in fs::read_dir(&self.folder).map_err(failed(&self.folder))? {
            let entry = entry.map_err(failed(&self.folder))?;
            let path = entry.path();
            let is_app = path
                .extension()
                .is_some_and(|end| end.eq_ignore_ascii_case("app"));
            // Not a link, which may lead out of the image.
            if is_app && entry.file_type().map_err(failed(&path))?.is_dir() {
                apps.push(path);
            }
        }
        match apps.len() {
            0 => Err(InstallError::NoApp),
            1 => Ok(apps.remove(0)),
            _ => Err(InstallError::SeveralApps),
        }
    }
}

impl Drop for Image<'_> {
    fn drop(&mut self) {
        // The next start tries it again.
        if let Err(e) = remove(self.tools, &self.folder) {
            warn!(error = ?e, "the disk image of the update is still attached");
        }
    }
}

/// Detaches an image that an install left attached in `folder` when it was cut
/// off.
pub(crate) fn tidy(tools: &dyn Tools, folder: &Path) -> Result<(), Error> {
    remove(tools, &folder.join(MOUNT))
}

fn remove(tools: &dyn Tools, mount: &Path) -> Result<(), Error> {
    // This works if nothing is attached, and never if something is.
    let gone = || match fs::remove_dir(mount) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    };
    if gone().is_ok() {
        return Ok(());
    }
    // `hdiutil` compares the path with the real one.
    let real = mount.canonicalize().map_err(failed(mount))?;
    let detach = |force: &[&str]| {
        let mut args = vec![OsStr::new("detach"), real.as_os_str()];
        args.extend(force.iter().map(OsStr::new));
        run(tools, HDIUTIL, &args)
    };
    // Somebody may have a file in it open, such as the search of the system.
    // Nothing is lost by force: nobody can write to it.
    let detached = detach(&[]).or_else(|_| detach(&["-force"]));
    gone().map_err(|e| match detached {
        Ok(_) => failed(mount)(e),
        Err(why) => failed(mount)(io::Error::other(format!("{why:?}"))),
    })
}
