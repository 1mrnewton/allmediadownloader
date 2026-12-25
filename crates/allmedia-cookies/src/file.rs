//! Reading a file without trusting its size, and writing one that is whole
//! and the user's alone.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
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
        let mut tries = 0;
        loop {
            // The process and the time, so that no name is used twice. If the
            // file is cleared away by another save, a new one with its name
            // would be put in place by the wrong one, before it is whole.
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let mut fresh = OsString::from(name);
            fresh.push(format!(".{}-{nanos}{ENDING}", std::process::id()));
            let path = path.with_file_name(fresh);
            match options.open(&path) {
                Ok(file) => {
                    let in_place = false;
                    return Ok((file, Self { path, in_place }));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && tries < 100 => {
                    tries += 1;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own, gone when the test is over.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("allmedia-cookies-file-{}-{name}", std::process::id());
            // Inside `target`: the test program is in a folder of it.
            let program = std::env::current_exe().unwrap();
            let path = program.with_file_name(name);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn files(&self) -> Vec<String> {
            let mut files: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_crash_before_the_rename_leaves_the_old_file() {
        let folder = Folder::new("crash");
        let path = folder.0.join("jar");
        write(&path, b"old").unwrap();

        // What is on the disk when the program ends right here.
        let fresh = Fresh::beside(&path, b"new").unwrap();
        let beside = fresh.path.clone();
        std::mem::forget(fresh);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read(&beside).unwrap(), b"new");

        // The next one takes no notice, and clears it away.
        write(&path, b"newer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        assert_eq!(folder.files(), ["jar"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_before_anything_is_in_it() {
        use std::os::unix::fs::PermissionsExt;

        let folder = Folder::new("private");
        let (file, fresh) = Fresh::create(&folder.0.join("jar")).unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.len(), 0);
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o600);
        // Given up, it is gone.
        drop(fresh);
        assert_eq!(folder.files(), [""; 0]);
    }

    /// Neither is a link followed, nor a file of another process written to.
    #[test]
    fn a_name_that_is_taken_is_left_alone() {
        let folder = Folder::new("taken");
        let path = folder.0.join("jar");
        let first = Fresh::beside(&path, b"first").unwrap();
        let second = Fresh::beside(&path, b"second").unwrap();
        assert_ne!(first.path, second.path);
        assert_eq!(fs::read(&first.path).unwrap(), b"first");
        second.put_in_place(&path).unwrap();
        first.put_in_place(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(folder.files(), ["jar"]);
    }

    /// Two threads that save at once: the second clears away the first one's
    /// file. If its own got the same name, the first would put it in place
    /// before it is whole.
    #[test]
    fn a_name_is_not_used_again() {
        let folder = Folder::new("again");
        let path = folder.0.join("jar");
        write(&path, b"old").unwrap();
        let (_, first) = Fresh::create(&path).unwrap();
        remove_leftovers(&path);
        let (_, second) = Fresh::create(&path).unwrap();
        assert!(first.put_in_place(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        drop(second);
        assert_eq!(folder.files(), ["jar"]);
    }

    #[test]
    fn only_our_own_leftovers_are_removed() {
        let leftover = |file: &str| is_leftover(OsStr::new(file), OsStr::new("jar"));
        assert!(leftover("jar.123-0.new"));
        for other in [
            "jar",
            "jar.new",
            "jar.1.new",
            "jar.a-0.new",
            "jar.1-.new",
            "jar.1-2-3.new",
            "jar.1-2.new.txt",
            "a-jar.1-2.new",
            "jar1-2.new",
        ] {
            assert!(!leftover(other), "{other}");
        }
    }

    /// Whoever loses gets an error. The file is always one of the whole ones.
    #[test]
    fn many_writers_at_once_leave_a_whole_file() {
        let folder = Folder::new("many");
        let path = folder.0.join("jar");
        write(&path, &[b'0'; 50_000]).unwrap();
        std::thread::scope(|scope| {
            for writer in b'a'..b'e' {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..10 {
                        let _ = write(path, &[writer; 50_000]);
                    }
                });
            }
            for _ in 0..200 {
                let bytes = fs::read(&path).unwrap();
                assert_eq!(bytes.len(), 50_000);
                assert!(bytes.iter().all(|byte| *byte == bytes[0]));
            }
        });
        write(&path, b"last").unwrap();
        assert_eq!(folder.files(), ["jar"]);
    }

    #[test]
    fn a_file_is_read_up_to_the_limit() {
        let folder = Folder::new("limit");
        let path = folder.0.join("jar");
        fs::write(&path, b"12345").unwrap();
        assert_eq!(read(&path, 5).unwrap(), b"12345");
        assert!(matches!(read(&path, 4), Err(Error::TooLarge { limit: 4 })));
    }
}
