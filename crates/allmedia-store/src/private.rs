//! Who may read what an app keeps, first of all the files of a database: on
//! Unix its owner and nobody else. Links hold logins and tokens, and headers
//! hold cookies. For what is kept beside a database too.
//!
//! On Windows a file has the rights of its folder, and the folders of a
//! user's profile are closed to other users.

use std::{
    fs::{self, DirBuilder, OpenOptions},
    io,
    path::Path,
};

/// Makes `folder` for its owner only, if there is none. The folders above it
/// are made as the system makes them. One that is there stays as it is: it
/// may be a folder of the user's, who shares it with somebody.
pub fn make_folder(folder: &Path) -> io::Result<()> {
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    let builder = &mut DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    match builder.create(folder) {
        Err(_) if folder.is_dir() => Ok(()),
        made => made,
    }
}

/// Whatever these options make, only its owner can read.
pub fn for_owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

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

/// Takes from others what an older version of the app left them of this file.
/// It is fine if there is none, or something else than a file.
pub fn close_to_others(path: &Path) -> io::Result<()> {
    close(path, fs::Metadata::is_file)
}

/// The same for a folder, but not for what is in it.
pub fn close_folder_to_others(path: &Path) -> io::Result<()> {
    close(path, fs::Metadata::is_dir)
}

#[cfg(not(unix))]
fn close(_: &Path, _: impl Fn(&fs::Metadata) -> bool) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn close(path: &Path, is_ours: impl Fn(&fs::Metadata) -> bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    const OTHERS: u32 = 0o077;

    let about = match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        about => about?,
    };
    let mode = about.permissions().mode();
    if mode & OTHERS == 0 || !is_ours(&about) {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700))?;
    // Some file systems take the new rights and keep none.
    if fs::metadata(path)?.permissions().mode() & OTHERS != 0 {
        return Err(io::Error::other("this disk keeps no rights of files"));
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

    /// There is no moment at which others could open it.
    #[test]
    fn a_file_is_made_with_its_rights() {
        let folder = TempFolder::new("made");
        let file = folder.0.join("file");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        for_owner_only(&mut options).open(&file).unwrap();
        assert_eq!(mode(&file), 0o600);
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
    fn what_was_open_to_others_is_closed_and_nothing_else() {
        let folder = TempFolder::new("older");
        let (inner, file) = (folder.0.join("inner"), folder.0.join("inner/file"));
        let give = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        fs::create_dir(&inner).unwrap();
        fs::write(&file, "kept").unwrap();
        give(&inner, 0o755);
        give(&file, 0o644);
        // Each for its own kind.
        close_folder_to_others(&file).unwrap();
        close_to_others(&inner).unwrap();
        assert_eq!((mode(&inner), mode(&file)), (0o755, 0o644));
        close_folder_to_others(&inner).unwrap();
        close_to_others(&file).unwrap();
        assert_eq!((mode(&inner), mode(&file)), (0o700, 0o600));
        assert_eq!(fs::read(&file).unwrap(), b"kept");
        close_folder_to_others(&folder.0.join("none")).unwrap();
        close_to_others(&folder.0.join("none")).unwrap();
    }

    #[test]
    fn a_database_that_cannot_be_made_is_an_error() {
        let folder = TempFolder::new("no-folder");
        assert!(close_files(&folder.0.join("not there").join("amd.sqlite3")).is_err());
    }
}
