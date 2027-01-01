//! Files that are there whole or not at all, and patience with whoever holds
//! one.
//!
//! On Windows a virus scanner, an indexer or a player can have a file open in
//! a way that keeps others from renaming or removing it, mostly for a moment
//! only. So [`rename`] and [`remove`] try again there for about a second and
//! then give the error. The thread waits for that long: async code calls them
//! where it may wait for the disk. Elsewhere the first error is the answer.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

use crate::private::for_owner_only;

/// How the names of files end that [`write()`] has not put in place yet. What
/// begins with the name of the file and ends like this was left by a process
/// that ended in the middle of it, and can go once nobody is writing.
pub const UNFINISHED: &str = ".new";

/// Puts `bytes` in the place of the file at `path`, whole or not at all: they
/// are written to a file beside it, which gets the name once the disk has all
/// of them. If that fails, the old file stays as it is. Only its owner can
/// read the new one.
///
/// Two that write at once each have a file of their own, and the later one
/// stays. A link at `path` is replaced, not what it leads to.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_and(path, bytes, rename)
}

fn write_and(
    path: &Path,
    bytes: &[u8],
    put_in_place: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let (new, mut file) = make_beside(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    // Not every system renames or removes an open file.
    drop(file);
    written
        .and_then(|()| put_in_place(&new, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })
}

/// A new file beside `path`, which nobody else has open.
fn make_beside(path: &Path) -> io::Result<(PathBuf, File)> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(path);
        name.push(format!(".{}-{count}{UNFINISHED}", process::id()));
        let new = PathBuf::from(name);
        let mut options = File::options();
        options.write(true).create_new(true);
        match for_owner_only(&mut options).open(&new) {
            Ok(file) => return Ok((new, file)),
            // Left by a process that had this number before, or put there by
            // somebody: not ours to write to.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// Renames a file, in place of one that has the name already.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    patiently(|| fs::rename(from, to))
}

/// Removes a file. It is fine if it is gone already.
///
/// For one that has to go now. Whoever clears a folder of many files and comes
/// by again should not wait a second for each of them.
pub fn remove(path: &Path) -> io::Result<()> {
    match patiently(|| fs::remove_file(path)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn patiently<T>(work: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let is_held = |e: &io::Error| cfg!(windows) && says_held(e);
    retry(work, is_held, thread::sleep)
}

/// The waits between two tries, in milliseconds. A second in all.
const WAITS: [u64; 7] = [10, 20, 50, 100, 200, 300, 320];

fn retry<T>(
    mut work: impl FnMut() -> io::Result<T>,
    is_held: impl Fn(&io::Error) -> bool,
    mut wait: impl FnMut(Duration),
) -> io::Result<T> {
    for millis in WAITS {
        match work() {
            Err(e) if is_held(&e) => wait(Duration::from_millis(millis)),
            done => return done,
        }
    }
    work()
}

/// Whether Windows says by this that another program has the file open. It
/// says "access denied" for that too, and there it can't be told from rights
/// that are missing.
fn says_held(error: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    matches!(
        error.raw_os_error(),
        Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION)
    )
}

#[cfg(test)]
mod tests {
    use std::panic::{self, AssertUnwindSafe};

    use super::*;
    use crate::testing::Folder;

    #[test]
    fn a_file_is_replaced_and_nothing_else_is_left() {
        let temp = Folder::new("replaced");
        let path = temp.join("note.json");
        write(&path, b"one, and longer").unwrap();
        write(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(temp.names(), ["note.json"]);
        assert!(write(&temp.join("none").join("note.json"), b"x").is_err());
    }

    #[test]
    fn a_replace_that_is_cut_off_leaves_the_old_file_whole() {
        let temp = Folder::new("cut-off");
        let path = temp.join("note.json");
        write(&path, b"old").unwrap();
        // Nothing after this point runs, as when the process is killed.
        let cut_off = panic::catch_unwind(AssertUnwindSafe(|| {
            write_and(&path, b"new", |_, _| panic!("the end, which is meant"))
        }));
        assert!(cut_off.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let names = temp.names();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names[1].starts_with("note.json.") && names[1].ends_with(UNFINISHED));

        // What was left is in nobody's way.
        write(&path, b"newer").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        assert_eq!(temp.names().len(), 2);
    }

    #[test]
    fn a_replace_that_fails_leaves_the_old_file_and_no_other() {
        let temp = Folder::new("fails");
        let path = temp.join("note.json");
        write(&path, b"old").unwrap();
        let held = |_: &Path, _: &Path| Err(io::ErrorKind::PermissionDenied.into());
        assert!(write_and(&path, b"new", held).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(temp.names(), ["note.json"]);
    }

    #[cfg(unix)]
    #[test]
    fn the_new_file_is_for_its_owner_only_and_takes_the_place_of_a_link() {
        use crate::testing::{mode, set_mode};

        let temp = Folder::new("owner");
        let (path, theirs) = (temp.join("note.json"), temp.join("theirs"));
        write(&path, b"one").unwrap();
        assert_eq!(mode(&path), 0o600);
        set_mode(&path, 0o644);
        write(&path, b"two").unwrap();
        assert_eq!(mode(&path), 0o600);

        fs::remove_file(&path).unwrap();
        fs::write(&theirs, "theirs").unwrap();
        std::os::unix::fs::symlink(&theirs, &path).unwrap();
        write(&path, b"ours").unwrap();
        assert!(!path.is_symlink());
        assert_eq!(fs::read(&theirs).unwrap(), b"theirs");
    }

    #[test]
    fn what_is_gone_needs_no_removing() {
        let temp = Folder::new("remove");
        let path = temp.join("file");
        fs::write(&path, "x").unwrap();
        remove(&path).unwrap();
        remove(&path).unwrap();
        assert_eq!(temp.names().len(), 0);
        // A folder is no file.
        assert!(remove(temp.as_ref()).is_err());
    }

    /// Tries something that is held for `held` tries. How often it was tried,
    /// how long that took, and how it ended.
    fn tried(held: usize, code: i32) -> (usize, Duration, io::Result<()>) {
        let (mut tries, mut waited) = (0, Duration::ZERO);
        let work = || {
            tries += 1;
            match tries > held {
                true => Ok(()),
                false => Err(io::Error::from_raw_os_error(code)),
            }
        };
        let ended = retry(work, says_held, |wait| waited += wait);
        (tries, waited, ended)
    }

    #[test]
    fn a_file_that_is_held_is_tried_again_for_a_second() {
        let second = Duration::from_secs(1);
        for code in [5, 32, 33] {
            assert!(matches!(tried(0, code), (1, Duration::ZERO, Ok(()))));
            let (tries, waited, ended) = tried(3, code);
            assert!(ended.is_ok() && tries == 4 && waited < second);
            let (tries, waited, ended) = tried(usize::MAX, code);
            assert_eq!((tries, waited), (WAITS.len() + 1, second));
            assert_eq!(ended.unwrap_err().raw_os_error(), Some(code));
        }
        // No such file: waiting brings nothing.
        assert!(matches!(tried(9, 2), (1, Duration::ZERO, Err(_))));
    }
}
