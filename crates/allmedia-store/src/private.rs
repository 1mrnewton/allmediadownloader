//! Who may read the files of a database: on Unix its owner and nobody else.
//! Links hold logins and tokens, and headers hold cookies.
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
pub(crate) fn make_folder(folder: &Path) -> io::Result<()> {
    if let Some(above) = folder.parent() {
        fs::create_dir_all(above)?;
    }
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(folder) {
        Err(_) if folder.is_dir() => Ok(()),
        made => made,
    }
}

/// Whatever these options make, only its owner can read.
pub(crate) fn for_owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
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

/// Takes from others what an older version of the app left them.
#[cfg(unix)]
fn close_to_others(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    const OTHERS: u32 = 0o077;

    let about = match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        about => about?,
    };
    let mode = about.permissions().mode();
    if mode & OTHERS == 0 || !about.is_file() {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700))?;
    // Some file systems take the new rights and keep none.
    if fs::metadata(path)?.permissions().mode() & OTHERS != 0 {
        return Err(io::Error::other("this disk keeps no rights of files"));
    }
    Ok(())
}
