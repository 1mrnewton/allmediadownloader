//! Reading a file without trusting its size, and writing one that is whole
//! and the user's alone.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::Error;

/// The content of an ordinary file, if it is no longer than `limit`.
pub(crate) fn read(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    // Before it is opened: that alone waits, for a named pipe, until somebody
    // writes to it. And after it, for it can be another one by then.
    is_ordinary(&fs::metadata(path)?)?;
    let file = File::open(path)?;
    is_ordinary(&file.metadata()?)?;
    let mut bytes = Vec::new();
    // What is read counts, not the size the file system gives: that can
    // change, and some files have none.
    let one_more = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    file.take(one_more).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::TooLarge { limit });
    }
    Ok(bytes)
}

fn is_ordinary(about: &fs::Metadata) -> Result<(), Error> {
    about.is_file().then_some(()).ok_or(Error::NotAFile)
}

/// Puts `bytes` at `path`, whole or not at all. Any number of threads and
/// processes may do so at once: each writes a file of its own, and the one
/// that is put in place last stays.
pub(crate) fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let now = since_1970();
    remove_leftovers(path, |created| is_left_behind(created, now));
    Fresh::beside(path, bytes)?.put_in_place(path)
}

/// How old a new file has to be to count as left behind by a crash. A younger
/// one may be somebody's who is still writing it, which takes seconds even on
/// a slow disk. A save that is stopped for longer, because the computer sleeps,
/// can lose its file to another one. It fails then, and the jar stays whole.
const LEFT_BEHIND: Duration = Duration::from_secs(10 * 60);

const ENDING: &str = ".new";

fn since_1970() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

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
        let (mut file, fresh) = Self::create(path, since_1970)?;
        file.write_all(bytes)?;
        // Without this, a power failure can leave the new name with nothing
        // behind it.
        file.sync_all()?;
        Ok(fresh)
    }

    /// The file is empty and has the time of `clock` in its name, or a later
    /// one if that name is taken.
    fn create(path: &Path, mut clock: impl FnMut() -> Duration) -> io::Result<(File, Self)> {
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
            let mut fresh = OsString::from(name);
            let (process, nanos) = (std::process::id(), clock().as_nanos());
            fresh.push(format!(".{process}-{nanos}{ENDING}"));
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

/// Removes every new file beside `path`, also one that somebody writes at
/// this moment.
pub(crate) fn remove_all_leftovers(path: &Path) {
    remove_leftovers(path, |_| true);
}

/// Removes what a crash left of earlier files beside `path`: those for whose
/// time `is_old` is true. There are cookies in it, maybe of a site the user
/// has removed since.
fn remove_leftovers(path: &Path, is_old: impl Fn(Duration) -> bool) {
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
        if created(&entry.file_name(), name).is_some_and(&is_old) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether nobody writes a new file of this time any more.
fn is_left_behind(created: Duration, now: Duration) -> bool {
    // One from the future was written before the clock was set back.
    now.abs_diff(created) > LEFT_BEHIND
}

/// The time in the name [`Fresh::create`] gave to a file for `name`. `None`
/// for every other name.
fn created(file: &OsStr, name: &OsStr) -> Option<Duration> {
    let numbers = file
        .as_encoded_bytes()
        .strip_prefix(name.as_encoded_bytes())?
        .strip_prefix(b".")?
        .strip_suffix(ENDING.as_bytes())?;
    let (process, nanos) = std::str::from_utf8(numbers).ok()?.split_once('-')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(process) || !is_number(nanos) {
        return None;
    }
    nanos.parse().ok().map(Duration::from_nanos)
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

        // The next one takes no notice. Somebody may still be writing it.
        write(&path, b"newer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        assert_eq!(fs::read(&beside).unwrap(), b"new");

        // Later, nobody is.
        let created = created(beside.file_name().unwrap(), OsStr::new("jar")).unwrap();
        remove_leftovers(&path, |time| is_left_behind(time, created + LEFT_BEHIND));
        assert!(beside.exists());
        let later = created + LEFT_BEHIND + Duration::from_nanos(1);
        remove_leftovers(&path, |time| is_left_behind(time, later));
        assert_eq!(folder.files(), ["jar"]);
        assert_eq!(fs::read(&path).unwrap(), b"newer");

        // Whoever is alone there need not wait.
        std::mem::forget(Fresh::beside(&path, b"newest").unwrap());
        fs::write(folder.0.join("jar.new"), b"of another").unwrap();
        remove_all_leftovers(&path);
        assert_eq!(folder.files(), ["jar", "jar.new"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_before_anything_is_in_it() {
        use std::os::unix::fs::PermissionsExt;

        let folder = Folder::new("private");
        let (file, fresh) = Fresh::create(&folder.0.join("jar"), since_1970).unwrap();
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
        let at = |nanos: u64| {
            let name = format!("jar.{}-{nanos}{ENDING}", std::process::id());
            folder.0.join(name)
        };
        // The clock of the test counts from 1, so the names are known.
        fs::write(at(1), b"of another").unwrap();
        fs::write(folder.0.join("elsewhere"), b"elsewhere").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(folder.0.join("elsewhere"), at(2)).unwrap();
            symlink(folder.0.join("nowhere"), at(3)).unwrap();
        }
        let free = if cfg!(unix) { 4 } else { 2 };

        let mut nanos = 0;
        let clock = || {
            nanos += 1;
            Duration::from_nanos(nanos)
        };
        let (mut file, fresh) = Fresh::create(&path, clock).unwrap();
        file.write_all(b"new").unwrap();
        assert_eq!(fresh.path, at(free));
        assert_eq!(fs::read(at(1)).unwrap(), b"of another");
        assert_eq!(fs::read(folder.0.join("elsewhere")).unwrap(), b"elsewhere");
        assert!(!folder.0.join("nowhere").exists());
        fresh.put_in_place(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");

        // It does not go on for ever.
        let Err(error) = Fresh::create(&path, || Duration::from_nanos(1)) else {
            panic!("the name is taken");
        };
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(at(1)).unwrap(), b"of another");
    }

    /// Two that save at once, and one sleeps for so long that the other clears
    /// away its file. If that one's own got the same name, the first would put
    /// it in place before it is whole.
    #[test]
    fn a_name_is_not_used_again() {
        let folder = Folder::new("again");
        let path = folder.0.join("jar");
        write(&path, b"old").unwrap();
        let (_, first) = Fresh::create(&path, since_1970).unwrap();
        let later = since_1970() + 2 * LEFT_BEHIND;
        remove_leftovers(&path, |time| is_left_behind(time, later));
        assert_eq!(folder.files(), ["jar"]);
        let (_, second) = Fresh::create(&path, since_1970).unwrap();
        assert!(first.put_in_place(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        drop(second);
        assert_eq!(folder.files(), ["jar"]);
    }

    #[test]
    fn only_our_own_leftovers_are_removed() {
        let now = since_1970();
        let leftover = |file: &str| {
            created(OsStr::new(file), OsStr::new("jar"))
                .is_some_and(|created| is_left_behind(created, now))
        };
        let from = |time: Duration| format!("jar.123-{}.new", time.as_nanos());
        let minute = Duration::from_secs(60);
        assert!(leftover("jar.123-0.new"));
        assert!(leftover(&from(now - LEFT_BEHIND - minute)));
        // The clock was set back.
        assert!(leftover(&from(now + LEFT_BEHIND + minute)));
        for time in [now, now - LEFT_BEHIND + minute, now + minute] {
            assert!(!leftover(&from(time)), "{time:?}");
        }
        for other in [
            "jar",
            "jar.new",
            "jar.1.new",
            "jar.a-0.new",
            "jar.1-.new",
            "jar.-1.new",
            "jar.1-+2.new",
            "jar.1-99999999999999999999999999.new",
            "jar.1-2-3.new",
            "jar.1-2.new.txt",
            "a-jar.1-2.new",
            "jar1-2.new",
        ] {
            assert!(!leftover(other), "{other}");
        }
    }

    /// All of them succeed, and what is there is always one of the whole
    /// files.
    #[test]
    fn many_writers_at_once_leave_a_whole_file() {
        let folder = Folder::new("many");
        let path = folder.0.join("jar");
        std::thread::scope(|scope| {
            for writer in b'a'..b'e' {
                let path = &path;
                scope.spawn(move || {
                    for _ in 0..50 {
                        write(path, &[writer; 50_000]).unwrap();
                        let bytes = fs::read(path).unwrap();
                        assert_eq!(bytes.len(), 50_000);
                        assert!(bytes.iter().all(|byte| *byte == bytes[0]));
                    }
                });
            }
        });
        write(&path, b"last").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"last");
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

    /// The pipe has no writer, so a test that opens it does not end.
    #[test]
    fn only_an_ordinary_file_is_read() {
        let folder = Folder::new("ordinary");
        assert!(matches!(read(&folder.0, 5), Err(Error::NotAFile)));
        #[cfg(unix)]
        {
            let pipe = folder.0.join("pipe");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            assert!(made.unwrap().success());
            let link = folder.0.join("link");
            std::os::unix::fs::symlink(&pipe, &link).unwrap();
            assert!(matches!(read(&pipe, 5), Err(Error::NotAFile)));
            assert!(matches!(read(&link, 5), Err(Error::NotAFile)));
        }
    }
}
