//! Taking the place of an app: the names beside it, the swap, and the rights
//! to do so.

use std::{
    ffi::OsString,
    fs::{self, File, Metadata},
    io,
    path::{Path, PathBuf},
};

use tracing::warn;

use super::{
    InstallError,
    tools::{Step, Tools},
};
use crate::{Error, folder::failed};

/// How the names of what is beside an app end: the new one until it has the
/// place, and the old one from then on. A name that ends like this is no app
/// to macOS, and the dot in front hides it.
const NEW: &str = "update-new";
const OLD: &str = "update-old";

/// Where the new one is made: beside `path`, because only what is on the same
/// disk can be renamed.
pub(super) fn new_beside(path: &Path) -> PathBuf {
    beside(path, NEW)
}

fn beside(path: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".");
    name.push(end);
    path.with_file_name(name)
}

/// Removes what an install left beside `path`: the version before, or a copy
/// that was never finished.
pub(super) fn tidy(path: &Path) -> Result<(), Error> {
    if !path.exists() {
        // Cut off in the middle of `swap_in_two`: what is beside it is all
        // there is of the app.
        warn!(path = %path.display(), "the app is not at its place");
        return Ok(());
    }
    remove(&beside(path, NEW))?;
    remove(&beside(path, OLD))
}

/// Deletes a file or a folder with all that is in it, if it is there. A link
/// is deleted, and what it leads to is not.
pub(super) fn remove(path: &Path) -> Result<(), Error> {
    let removed = match path.symlink_metadata() {
        Ok(about) if about.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(failed(path)(e)),
        _ => Ok(()),
    }
}

/// Puts the folder `new_beside(path)` at `path`, and what was there aside.
///
/// If it fails, the old app is at its place, but for one case:
/// [`InstallError::NotPutBack`].
pub(super) fn swap(tools: &dyn Tools, path: &Path) -> Result<(), InstallError> {
    let (new, old) = (beside(path, NEW), beside(path, OLD));
    match tools.exchange(&new, path) {
        // Never a moment without an app at its place.
        Ok(()) => {
            tools.reached(Step::Swapped);
            if let Err(e) = fs::rename(&new, &old) {
                // It is deleted under this name, too.
                warn!(path = %new.display(), error = %e, "the old version keeps this name");
            }
        }
        Err(e) if is_unknown(&e) => {
            swap_in_two(tools, path, &new, &old)?;
            tools.reached(Step::Swapped);
        }
        Err(e) => return Err(failed(path)(e).into()),
    }
    tools.reached(Step::PutAside);
    if let Some(folder) = path.parent() {
        // The names are right already. This is for a power cut.
        let _ = sync(folder);
    }
    Ok(())
}

/// For disks that can't exchange two names, such as those of a Mac before
/// APFS. If the process ends between the two renames, the app is not at its
/// place. Both versions are complete beside it then, and nothing deletes them.
fn swap_in_two(tools: &dyn Tools, path: &Path, new: &Path, old: &Path) -> Result<(), InstallError> {
    fs::rename(path, old).map_err(failed(path))?;
    tools.reached(Step::Between);
    let Err(why) = fs::rename(new, path) else {
        return Ok(());
    };
    match fs::rename(old, path) {
        Ok(()) => Err(failed(path)(why).into()),
        Err(source) => {
            warn!(path = %path.display(), error = %why, "the new app could not be put in place");
            Err(InstallError::NotPutBack {
                app: path.to_owned(),
                old: old.to_owned(),
                new: new.to_owned(),
                source,
            })
        }
    }
}

/// Whether the system or the disk does not know how to exchange two names.
fn is_unknown(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
    )
}

/// Has everything in a folder written to the disk. A rename can reach the disk
/// before the content of what is renamed, and then a power cut leaves an app
/// of empty files.
pub(super) fn sync_all(path: &Path) -> io::Result<()> {
    let about = path.symlink_metadata()?;
    if about.is_dir() {
        for entry in fs::read_dir(path)? {
            sync_all(&entry?.path())?;
        }
    }
    match about.is_symlink() {
        true => Ok(()),
        false => sync(path),
    }
}

fn sync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn exchange(one: &Path, other: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    renameat_with(CWD, one, CWD, other, RenameFlags::EXCHANGE).map_err(io::Error::from)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(super) fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether what `about` is about belongs to this user.
#[cfg(unix)]
pub(super) fn is_ours(about: &Metadata) -> bool {
    std::os::unix::fs::MetadataExt::uid(about) == rustix::process::geteuid().as_raw()
}

/// Windows has its installer for this.
#[cfg(not(unix))]
pub(super) fn is_ours(_: &Metadata) -> bool {
    false
}

/// Whether files can be made and renamed in a folder. Asks, and tries nothing.
#[cfg(unix)]
pub(super) fn may_change(folder: &Path) -> bool {
    use rustix::fs::{Access, access};

    access(folder, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

#[cfg(not(unix))]
pub(super) fn may_change(_: &Path) -> bool {
    false
}
