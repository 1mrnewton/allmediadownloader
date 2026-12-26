//! What one `amd get` leaves on the disk for the next run of the same
//! command: the core's database, and small notes of this tool's own beside it.
//! All of it goes when the download is complete.

use std::{
    ffi::OsStr,
    fs::{File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use allmedia_core::CoreError;

use crate::{Result, failure, paths, stop::Stop, ui};

/// How long to wait for the core to close its database.
pub(crate) const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// What SQLite says about a file that is no database, or one that is broken,
/// and about a database that isn't one of the core's. The last two: the number
/// of its version is too low, so the core makes again what is there. Of a file
/// that is in use, that may not be read or that is on a full disk it says
/// something else.
const DAMAGED: [&str; 7] = [
    "file is not a database",
    "unsupported file format",
    "malformed",
    "no such table: ",
    "no such column: ",
    " already exists",
    "duplicate column name: ",
];

/// What the core says about a database whose version it doesn't know. A newer
/// `amd` wrote that, or the number is damaged, and nothing tells which.
const TOO_NEW: &str = "from a newer version of the app";

/// Whether the core failed because its database is damaged. That one fails
/// every time, so it would be in the way of its download for good.
pub(crate) fn is_damaged(e: &CoreError) -> bool {
    let words = e.to_string();
    matches!(e, CoreError::Store(_)) && DAMAGED.iter().any(|why| words.contains(why))
}

/// The files of one command, all named after its key.
#[derive(Debug)]
pub(crate) struct Record {
    /// The core's database, `<key>.sqlite3`. The other names start with this
    /// one.
    database: PathBuf,
}

impl Record {
    pub(crate) fn new(key: &str) -> Result<Self> {
        let folder = std::path::absolute(paths::records())
            .map_err(|e| Stop::failed(format!("the data folder can't be used: {e}")))?;
        Ok(Self {
            database: folder.join(format!("{key}.sqlite3")),
        })
    }

    pub(crate) fn database(&self) -> &Path {
        &self.database
    }

    pub(crate) fn exists(&self) -> bool {
        self.database.exists()
    }

    /// The place of a note of this name.
    pub(crate) fn note(&self, name: &str) -> PathBuf {
        with_end(&self.database, &format!(".{name}"))
    }

    /// Writes a note.
    pub(crate) fn save_note(&self, name: &str, text: &str) -> Result<()> {
        let path = self.note(name);
        std::fs::write(&path, text)
            .map_err(|e| Stop::failed(format!("couldn't write {}: {e}", path.display())))
    }

    /// Why the core couldn't start with this database.
    pub(crate) fn trouble(&self, e: CoreError) -> Stop {
        if matches!(e, CoreError::Store(_))
            && let Err(why) = File::open(&self.database)
            && why.kind() == ErrorKind::PermissionDenied
        {
            let shown = self.database.display();
            return Stop::failed(format!(
                "no permission to read the record of this download ({shown})"
            ));
        }
        if matches!(e, CoreError::Store(_)) && e.to_string().contains(TOO_NEW) {
            let shown = self.database.display();
            return Stop::failed(format!(
                "the record of this download was made by a newer version of amd, or is damaged \
                 ({shown})"
            ))
            .with_next("A newer amd can go on with it. To start over instead, delete the file.");
        }
        e.into()
    }

    /// Waits until SQLite has removed its write-ahead log, the last step of
    /// closing the database. A process that ends before that leaves the log.
    pub(crate) async fn is_closed(&self) {
        let deadline = Instant::now() + CLOSE_WAIT;
        let wal = with_end(&self.database, "-wal");
        while wal.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Deletes the closed database and everything SQLite, the store and this
    /// tool keep beside it (`-wal`, `-shm`, the lock file, the notes).
    pub(crate) async fn delete(&self) {
        let deadline = Instant::now() + CLOSE_WAIT;
        for path in self.files() {
            // Windows refuses while another program (a virus scanner, mostly)
            // has the file open.
            while let Err(e) = std::fs::remove_file(&path) {
                if e.kind() == ErrorKind::NotFound {
                    break;
                }
                if Instant::now() >= deadline {
                    ui::message(format_args!(
                        "Note: couldn't delete {}: {}",
                        path.display(),
                        failure::plain(&e.to_string())
                    ));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    fn files(&self) -> Vec<PathBuf> {
        let name = self.database.file_name().and_then(OsStr::to_str);
        let folder = self.database.parent().map(std::fs::read_dir);
        let (Some(name), Some(Ok(entries))) = (name, folder) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(name))
            .map(|e| e.path())
            .collect()
    }

    /// Gives a damaged database another name, so that a new one can take its
    /// place, and returns that name. Nothing is deleted: a record can be all
    /// there is to find out what happened.
    pub(crate) fn set_aside(&self) -> Result<PathBuf> {
        let shown = self.database.display();
        let failed = |e: std::io::Error| {
            Stop::failed(format!(
                "the record of this download is damaged and couldn't be set aside ({shown}): {e}"
            ))
        };
        // The core has let go of the lock it had on this file. In the
        // meantime another run may have found the same damage, have dealt
        // with it and be downloading, with a good record of this name.
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(with_end(&self.database, ".lock"))
            .map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Stop::in_use()),
            Err(TryLockError::Error(e)) => return Err(failed(e)),
        }
        let aside = self.free_name();
        // The database last: with its log still there, SQLite would take that
        // for the one of the next database.
        for end in ["-wal", "-shm", ".options", ".items", ""] {
            let from = with_end(&self.database, end);
            match std::fs::rename(&from, with_end(&aside, end)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(failed(e)),
                _ => {}
            }
        }
        Ok(aside)
    }

    /// `<key>.damaged.sqlite3`, or with a number if there is one of those.
    /// Not a name that starts like the database, or [`Self::delete`] would
    /// take it along.
    fn free_name(&self) -> PathBuf {
        let name = |n: u32| {
            let end = match n {
                1 => "damaged.sqlite3".to_owned(),
                n => format!("damaged-{n}.sqlite3"),
            };
            self.database.with_extension(end)
        };
        (1..)
            .map(name)
            .find(|path| !path.exists())
            .unwrap_or(name(1))
    }
}

/// `path` with more at the end of its name.
fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(end);
    path.into()
}
