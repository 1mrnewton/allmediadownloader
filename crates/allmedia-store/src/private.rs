//! Who may read what an app keeps, first of all the files of a database: on
//! Unix its owner and nobody else. Links hold logins and tokens, and headers
//! hold cookies. For what is kept beside a database too.
//!
//! On Windows a file has the rights of its folder, and the folders of a
//! user's profile are closed to other users.

#[cfg(unix)]
use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
};

// For the callers that have these from here.
pub use allmedia_files::private::{
    close_folder_to_others, close_to_others, for_owner_only, make_folder,
};

/// Closes the database at `db` to others before SQLite opens it, along with
/// what is beside it. If there is none, an empty file is made, which is a new
/// database to SQLite. The files that SQLite makes later get the rights of
/// this one.
///
/// Only for whoever holds the lock of the database.
#[cfg(unix)]
pub(crate) fn close_files(db: &Path) -> io::Result<()> {
    // One that is there is never opened here: closing it again would take
    // away the locks that a connection of this process has on it.
    if fs::metadata(db).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        for_owner_only(&mut options).open(db)?;
    }
    // Where `db` is a link, the other files are beside what it leads to.
    let real = db.canonicalize().unwrap_or_else(|_| db.to_owned());
    let mut failed = None;
    for end in ["", "-wal", "-shm", "-journal", ".lock"] {
        let mut path = real.clone().into_os_string();
        path.push(end);
        if let Err(e) = close_to_others(Path::new(&path)) {
            failed.get_or_insert(e);
        }
    }
    // A disk that knows no rights, or files that are somebody else's. That
    // is no reason to go without the download list.
    if let Some(e) = failed {
        tracing::warn!(
            path = %db.display(),
            error = %e,
            "other users of this computer may be able to read the database"
        );
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{os::unix::fs::PermissionsExt, path::PathBuf};

    use super::*;

    /// An empty folder, removed when dropped.
    struct TempFolder(PathBuf);

    impl TempFolder {
        fn new(name: &str) -> Self {
            let name = format!("allmedia-store-private-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_new_database_is_there_before_sqlite_opens_it() {
        let folder = TempFolder::new("before");
        let db = folder.0.join("amd.sqlite3");
        close_files(&db).unwrap();
        assert_eq!((mode(&db), fs::read(&db).unwrap().len()), (0o600, 0));
        // What is in the way of another file is no file of ours.
        let log = folder.0.join("amd.sqlite3-wal");
        fs::create_dir(&log).unwrap();
        let before = mode(&log);
        close_files(&db).unwrap();
        assert_eq!(mode(&log), before);
    }

    #[test]
    fn a_database_that_others_could_read_is_closed_to_them() {
        let folder = TempFolder::new("older");
        let db = folder.0.join("amd.sqlite3");
        let log = folder.0.join("amd.sqlite3-wal");
        for file in [&db, &log] {
            fs::write(file, "kept").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
        }
        close_files(&db).unwrap();
        assert_eq!((mode(&db), mode(&log)), (0o600, 0o600));
        assert_eq!(fs::read(&db).unwrap(), b"kept");
    }

    #[test]
    fn a_database_that_cannot_be_made_is_an_error() {
        let folder = TempFolder::new("no-folder");
        assert!(close_files(&folder.0.join("not there").join("amd.sqlite3")).is_err());
    }
}
