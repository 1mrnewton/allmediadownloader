//! The download folder: finding and opening files in it without ever being
//! led out of it.

use std::collections::HashSet;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use super::Error;

/// The folder a torrent is saved in.
///
/// Every path given here is relative and comes from
/// [`Info::safe_path`](crate::Info::safe_path), so it has plain names only.
/// What stands at those names is another matter, and each of them is looked
/// at, without following a link, whenever a file is opened. The folder
/// itself is the user's choice and may be a link.
#[derive(Debug)]
pub(super) struct Root {
    path: PathBuf,
}

impl Root {
    pub(super) fn new(path: &Path) -> Result<Self, Error> {
        // Whoever changes the current folder later does not move the files.
        let path = std::path::absolute(path).map_err(|error| Error::io(path, error))?;
        match fs::metadata(&path) {
            Ok(found) if !found.is_dir() => return Err(Error::NotAFolder(path)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(Error::io(path, error));
            }
            _ => {}
        }
        Ok(Self { path })
    }

    /// Where `relative` is on the disk.
    pub(super) fn full(&self, relative: &Path) -> PathBuf {
        self.path.join(relative)
    }

    /// What is at `relative`: a file, or nothing. Anything else, there or on
    /// the way there, is an error.
    pub(super) fn look(&self, relative: &Path) -> Result<Option<Metadata>, Error> {
        self.look_remembering(relative, &mut HashSet::new())
    }

    /// As [`look`](Self::look), for many files in a row: `folders` are the
    /// folders that need no second look.
    pub(super) fn look_remembering(
        &self,
        relative: &Path,
        folders: &mut HashSet<PathBuf>,
    ) -> Result<Option<Metadata>, Error> {
        let mut path = self.path.clone();
        let mut names = relative.components().peekable();
        while let Some(name) = names.next() {
            path.push(name);
            let is_last = names.peek().is_none();
            if !is_last && folders.contains(&path) {
                continue;
            }
            let found = match fs::symlink_metadata(&path) {
                Ok(found) => found,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(Error::io(path, error)),
            };
            if found.is_symlink() {
                return Err(Error::Symlink(path));
            }
            match (is_last, found.is_dir(), found.is_file()) {
                (true, _, true) => return Ok(Some(found)),
                (true, _, false) => return Err(Error::NotAFile(path)),
                (false, false, _) => return Err(Error::NotAFolder(path)),
                (false, true, _) => {
                    folders.insert(path.clone());
                }
            }
        }
        Ok(None)
    }

    /// Opens a file for reading. `None` if it is not there.
    pub(super) fn open(&self, relative: &Path) -> Result<Option<File>, Error> {
        if self.look(relative)?.is_none() {
            return Ok(None);
        }
        let path = self.full(relative);
        match File::open(&path) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path, error)),
        }
    }

    /// Opens a file that is there for reading and writing. `None` if it is
    /// not there.
    pub(super) fn open_to_write(&self, relative: &Path) -> Result<Option<File>, Error> {
        if self.look(relative)?.is_none() {
            return Ok(None);
        }
        let path = self.full(relative);
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path, error)),
        }
    }

    /// Opens a file for reading and writing, and makes it, with its folders,
    /// if it is not there.
    pub(super) fn open_or_create(&self, relative: &Path) -> Result<File, Error> {
        if let Some(file) = self.open_to_write(relative)? {
            return Ok(file);
        }
        match self.create(relative)? {
            Some(file) => Ok(file),
            // It came into being since the first look.
            None => self
                .open_to_write(relative)?
                .ok_or_else(|| Error::Missing(self.full(relative))),
        }
    }

    /// Makes a file, with its folders, for reading and writing. `None` if
    /// something has the name already, whatever it is.
    pub(super) fn create(&self, relative: &Path) -> Result<Option<File>, Error> {
        self.create_folders(relative)?;
        let path = self.full(relative);
        // `create_new` takes nothing that is there, a link included.
        let created = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path);
        match created {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(Error::io(path, error)),
        }
    }

    /// Makes the folders a file is in, the download folder among them.
    fn create_folders(&self, relative: &Path) -> Result<(), Error> {
        fs::create_dir_all(&self.path).map_err(|error| Error::io(&self.path, error))?;
        let mut path = self.path.clone();
        for name in relative.parent().into_iter().flat_map(Path::components) {
            path.push(name);
            // One at a time, each looked at before the next is made in it.
            match fs::create_dir(&path) {
                Ok(()) => continue,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(Error::io(path, error)),
            }
            let found = fs::symlink_metadata(&path).map_err(|error| Error::io(&path, error))?;
            if found.is_symlink() {
                return Err(Error::Symlink(path));
            }
            if !found.is_dir() {
                return Err(Error::NotAFolder(path));
            }
        }
        Ok(())
    }

    /// Deletes a file.
    pub(super) fn remove(&self, relative: &Path) -> Result<(), Error> {
        if self.look(relative)?.is_none() {
            return Ok(());
        }
        let path = self.full(relative);
        fs::remove_file(&path).map_err(|error| Error::io(path, error))
    }
}
