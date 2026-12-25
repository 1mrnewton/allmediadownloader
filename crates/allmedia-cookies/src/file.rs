//! Reading a file without trusting its size, and writing one that is whole
//! and the user's alone.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use crate::Error;

/// The content of a file, if it is no longer than `limit`.
pub(crate) fn read(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    // What is read counts, not the size the file system gives: that can
    // change, and some files have none.
    let one_more = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    File::open(path)?.take(one_more).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::TooLarge { limit });
    }
    Ok(bytes)
}

/// Puts `bytes` at `path`, whole or not at all.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    remove_leftovers(path);
    Fresh::beside(path, bytes)?.put_in_place(path)
}

const ENDING: &str = ".new";

/// A file with the new content that has not taken its place yet. It is
/// removed if it never does.
struct Fresh {
    path: PathBuf,
    in_place: bool,
}

impl Fresh {
    /// Writes a file in the folder of `path`, under a name nobody else has,
    /// and waits until it is on the disk.
    fn beside(path: &Path, bytes: &[u8]) -> io::Result<Self> {
        let (mut file, fresh) = Self::create(path)?;
        file.write_all(bytes)?;
        // Without this, a power failure can leave the new name with nothing
        // behind it.
        file.sync_all()?;
        Ok(fresh)
    }

    fn create(path: &Path) -> io::Result<(File, Self)> {
        let mut options = OpenOptions::new();
        // Only where nothing is: neither a file of another process nor a link
        // that leads elsewhere.
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut number = 0;
        loop {
            let mut fresh = OsString::from(name);
            fresh.push(format!(".{}-{number}{ENDING}", std::process::id()));
            let fresh = path.with_file_name(fresh);
            match options.open(&fresh) {
                Ok(file) => {
                    let in_place = false;
                    return Ok((
                        file,
                        Self {
                            path: fresh,
                            in_place,
                        },
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < 1000 => {
                    number += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn put_in_place(mut self, path: &Path) -> io::Result<()> {
        fs::rename(&self.path, path)?;
        self.in_place = true;
        Ok(())
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        if !self.in_place {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Removes what a crash left of earlier files beside `path`. There are
/// cookies in it, maybe of a site the user has removed since.
///
/// Another process that writes the same file right now loses its own and gets
/// an error; the file itself stays whole.
fn remove_leftovers(path: &Path) {
    let (Some(name), Some(folder)) = (path.file_name(), path.parent()) else {
        return;
    };
    let folder = if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if is_leftover(&entry.file_name(), name) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether [`Fresh::create`] gives this name to a file for `name`.
fn is_leftover(file: &OsStr, name: &OsStr) -> bool {
    let numbers = file
        .as_encoded_bytes()
        .strip_prefix(name.as_encoded_bytes())
        .and_then(|rest| rest.strip_prefix(b"."))
        .and_then(|rest| rest.strip_suffix(ENDING.as_bytes()));
    let Some(numbers) = numbers else {
        return false;
    };
    let mut parts = numbers.split(|&byte| byte == b'-');
    let mut is_number = || {
        parts
            .next()
            .is_some_and(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit))
    };
    is_number() && is_number() && parts.next().is_none()
}
