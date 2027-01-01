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
    bundle::About,
    running::Place,
    tools::{Step, Tools},
};
use crate::{Error, Version, folder::failed};

/// What is in the names beside an app: of the new one until it has the place,
/// and of the old one from then on. A name that ends like this is no app to
/// macOS, and the dot in front hides it.
const NEW: &str = "update-new";
const OLD: &str = "update-old";

/// How many of each there can be, should they all be impossible to delete.
const MOST: u32 = 99;

/// Where the new one is made: beside `path`, because only what is on the same
/// disk can be renamed. Nothing is there.
pub(super) fn new_beside(path: &Path) -> Result<PathBuf, Error> {
    free_beside(path, NEW)
}

/// All names beside `path` that end like this: `-2` and so on are for when
/// one before could not be deleted.
fn beside(path: &Path, end: &str) -> impl Iterator<Item = PathBuf> {
    let mut first = OsString::from(".");
    first.push(path.file_name().unwrap_or_default());
    first.push(".");
    first.push(end);
    (1..=MOST).map(move |number| {
        let mut name = first.clone();
        if number > 1 {
            name.push(format!("-{number}"));
        }
        path.with_file_name(name)
    })
}

/// The first of them under which nothing is.
fn free_beside(path: &Path, end: &str) -> Result<PathBuf, Error> {
    let is_free = |path: &PathBuf| {
        let about = path.symlink_metadata();
        about.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    };
    let free = beside(path, end).find(is_free);
    free.ok_or_else(|| failed(path)(io::ErrorKind::AlreadyExists.into()))
}

/// Removes what installs left beside a place: the version before, or a copy
/// that was never finished. What can't be removed keeps nothing else from it,
/// and is the error.
pub(super) fn tidy(tools: &dyn Tools, place: &Place) -> Result<(), Error> {
    let (path, is_there) = match place {
        Place::Bundle(path) => (path, holds_bundle(path)),
        Place::AppImage(path) => {
            let about = path.symlink_metadata();
            (path, about.is_ok_and(|about| about.is_file()))
        }
        Place::Installer => return Ok(()),
    };
    if !is_there {
        // Cut off in the middle of `swap_in_two`: what is beside it is all
        // there is of the app.
        warn!(path = %path.display(), "the app is not at its place");
        return Ok(());
    }
    let all = [NEW, OLD].into_iter().flat_map(|end| beside(path, end));
    let removed: Vec<_> = all.map(|path| tools.remove(&path)).collect();
    removed.into_iter().collect()
}

/// The old apps under the hidden names beside the bundle at `path`. One of them
/// can be all there is of the app: see `swap_in_two`.
pub(super) fn olds_beside(path: &Path) -> impl Iterator<Item = (PathBuf, About)> {
    beside(path, OLD).filter_map(|old| bundle_at(&old).map(|about| (old, about)))
}

/// The one of them that runs, in version `running`. Any other is a leftover
/// that could not be deleted, and nobody is to get that one back. The numbers
/// in the names say nothing: a new one gets the first that is free.
pub(super) fn old_beside(path: &Path, running: &Version) -> Option<PathBuf> {
    let running = running.without_pre();
    olds_beside(path)
        .find(|(_, old)| old.version == running)
        .map(|(old, _)| old)
}

/// What the bundle at `path` says of itself. `None` if there is nothing or
/// something else, which includes a link to one.
pub(super) fn bundle_at(path: &Path) -> Option<About> {
    let about = path.symlink_metadata().ok()?;
    about.is_dir().then(|| About::read(path).ok())?
}

/// Whether the app is at `path`, in whatever version, and not nothing,
/// something else or the app of somebody else. What was moved aside from there
/// tells which one it is.
pub(super) fn holds_bundle(path: &Path) -> bool {
    bundle_at(path).is_some_and(|here| olds_beside(path).all(|(_, old)| old.id == here.id))
}

/// Deletes a file or a folder with all that is in it, if it is there. A link
/// is deleted, and what it leads to is not.
pub(super) fn remove(path: &Path) -> Result<(), Error> {
    let removed = match path.symlink_metadata() {
        Ok(about) if about.is_dir() => fs::remove_dir_all(path).or_else(|_| {
            // Nothing can be deleted out of a folder that may not be changed,
            // and an app can have such folders.
            allow_changes(path);
            fs::remove_dir_all(path)
        }),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(failed(path)(e)),
        _ => Ok(()),
    }
}

/// Gives this user all rights to a folder and to those in it, as far as that
/// is possible. Goes after no link.
#[cfg(unix)]
fn allow_changes(folder: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let Ok(about) = folder.symlink_metadata() else {
        return;
    };
    if !about.is_dir() {
        return;
    }
    let mode = about.permissions().mode();
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(folder, PermissionsExt::from_mode(mode | 0o700));
    }
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        allow_changes(&entry.path());
    }
}

/// Windows has its installer for this.
#[cfg(not(unix))]
fn allow_changes(_: &Path) {}

/// Whether the app in a folder may be replaced by the new one.
pub(super) type MayGo<'a> = &'a dyn Fn(&Path) -> Result<(), InstallError>;

/// Puts the folder `new`, which is beside `path`, at `path`, and what was there
/// aside.
///
/// Somebody can put something else there until the very last moment. So `may_go`
/// is asked about what was moved aside, and if it says no, that is put back.
///
/// If it fails, what was at `path` is there again, but for two cases:
/// [`InstallError::NotPutBack`] and [`InstallError::PlaceTaken`].
pub(super) fn swap(
    tools: &dyn Tools,
    path: &Path,
    new: &Path,
    may_go: MayGo<'_>,
) -> Result<(), InstallError> {
    let old = free_beside(path, OLD)?;
    match tools.exchange(new, path) {
        // Never a moment without an app at its place.
        Ok(()) => {
            tools.reached(Step::Swapped);
            let mut aside = &*old;
            if let Err(e) = fs::rename(new, &old) {
                // It is deleted under this name, too.
                warn!(path = %new.display(), error = %e, "the old version keeps this name");
                aside = new;
            }
            if let Err(why) = may_go(aside) {
                return Err(swap_back(tools, path, aside, may_go, why));
            }
        }
        Err(e) if is_unknown(&e) => {
            swap_in_two(tools, path, new, &old, may_go)?;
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

/// Exchanges the new app at `path` and what is at `aside` once more, because of
/// `why`, and deletes the new one. Returns what to tell.
fn swap_back(
    tools: &dyn Tools,
    path: &Path,
    aside: &Path,
    may_go: MayGo<'_>,
    why: InstallError,
) -> InstallError {
    if let Err(source) = tools.exchange(aside, path) {
        warn!(path = %path.display(), ?why, "what was at the place could not be put back");
        return InstallError::NotPutBack {
            app: path.to_owned(),
            old: aside.to_owned(),
            new: path.to_owned(),
            source,
        };
    }
    // Should it be something else by now, it is not ours to delete.
    if may_go(aside).is_ok()
        && let Err(e) = tools.remove(aside)
    {
        warn!(error = ?e, "the new app can't be deleted");
    }
    why
}

/// For disks that can't exchange two names, such as those of a Mac before
/// APFS. If the process ends between the two renames, the app is not at its
/// place. Both versions are complete beside it then, and nothing deletes them.
fn swap_in_two(
    tools: &dyn Tools,
    path: &Path,
    new: &Path,
    old: &Path,
    may_go: MayGo<'_>,
) -> Result<(), InstallError> {
    fs::rename(path, old).map_err(failed(path))?;
    tools.reached(Step::Between);
    let put = || rename_to_free(new, path).map_err(|e| failed(path)(e).into());
    let Err(why) = may_go(old).and_then(|()| put()) else {
        return Ok(());
    };
    let Err(source) = rename_to_free(old, path) else {
        return Err(why);
    };
    warn!(path = %path.display(), error = ?why, "the new app could not be put in place");
    if is_there(path) {
        // Somebody was faster, and it is theirs.
        return Err(InstallError::PlaceTaken {
            app: path.to_owned(),
            old: old.to_owned(),
            is_app: holds_bundle(path),
        });
    }
    Err(InstallError::NotPutBack {
        app: path.to_owned(),
        old: old.to_owned(),
        new: new.to_owned(),
        source,
    })
}

/// Renames a folder to a name that nothing has. A rename alone would also take
/// the place of an empty folder.
fn rename_to_free(from: &Path, to: &Path) -> io::Result<()> {
    match is_there(to) {
        true => Err(io::ErrorKind::AlreadyExists.into()),
        false => fs::rename(from, to),
    }
}

/// Whether anything is at `path`, if only a link that leads nowhere.
fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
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
