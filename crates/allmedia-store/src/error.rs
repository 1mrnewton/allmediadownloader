use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

use rusqlite::ffi;

#[derive(Debug)]
#[non_exhaustive]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(String),
    /// A row couldn't be read back (bad JSON, bad id). Usually a bug or a
    /// hand-edited database.
    Corrupt(String),
    /// The file is no database: something else has its name, or its start is
    /// damaged.
    NotADatabase {
        path: PathBuf,
    },
    /// The file is a database, and a part of it is missing or makes no sense.
    Damaged {
        path: PathBuf,
        /// In SQLite's words.
        reason: String,
    },
    /// The database was written by a newer version of the app.
    TooNew {
        path: PathBuf,
        found: usize,
        supported: usize,
    },
    /// The database is open already, nearly always in another copy of the app.
    InUse {
        path: PathBuf,
    },
    /// The database thread is gone (the store was shut down).
    Closed,
}

impl StoreError {
    /// The database can't be used, and trying again won't help:
    /// [`StoreError::NotADatabase`] or [`StoreError::Damaged`]. Its file has
    /// to make room before there can be a new one.
    pub fn is_damaged(&self) -> bool {
        matches!(self, Self::NotADatabase { .. } | Self::Damaged { .. })
    }

    /// The same error, or one that names the database at `path` if its file
    /// is to blame.
    pub(crate) fn of_file(self, path: &Path) -> Self {
        let Self::Sqlite(e) = self else {
            return self;
        };
        match result_code(&e) {
            Some(ffi::SQLITE_NOTADB) => Self::NotADatabase { path: path.into() },
            Some(ffi::SQLITE_CORRUPT) => Self::damaged(&e, path),
            _ => Self::Sqlite(e),
        }
    }

    /// The same for an error from opening the database. All that is asked of
    /// it then is known to work, so a statement that is wrong for it means
    /// that it isn't what its version says, or that its format is unknown.
    pub(crate) fn of_opening(self, path: &Path) -> Self {
        match self {
            Self::Sqlite(e) if result_code(&e) == Some(ffi::SQLITE_ERROR) => {
                Self::damaged(&e, path)
            }
            other => other.of_file(path),
        }
    }

    fn damaged(e: &rusqlite::Error, path: &Path) -> Self {
        Self::Damaged {
            path: path.into(),
            reason: match e {
                // Without the statement, which its text ends with.
                rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
                e => e.to_string(),
            },
        }
    }

    /// Another program holds the database, which has been waited for in
    /// vain. The next write would wait as long.
    pub fn is_locked(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};

        let Self::Sqlite(e) = self else {
            return false;
        };
        matches!(e.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked))
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "database error: {e}"),
            Self::Io(e) => write!(f, "couldn't open the database: {e}"),
            Self::Corrupt(e) => write!(f, "unreadable database entry: {e}"),
            Self::NotADatabase { path } => {
                write!(f, "the file is not a database ({})", path.display())
            }
            Self::Damaged { path, reason } => {
                write!(f, "the database is damaged ({}): {reason}", path.display())
            }
            Self::TooNew {
                path,
                found,
                supported,
            } => write!(
                f,
                "the database is from a newer version of the app ({}, schema {found}, this version supports {supported})",
                path.display()
            ),
            Self::InUse { path } => write!(
                f,
                "another copy of the app is already using this download list ({})",
                path.display()
            ),
            Self::Closed => f.write_str("the database was closed"),
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Sqlite(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// SQLite's own code, without the details it can add to one.
fn result_code(e: &rusqlite::Error) -> Option<i32> {
    use rusqlite::Error::{SqlInputError, SqliteFailure};

    match e {
        SqliteFailure(error, _) | SqlInputError { error, .. } => Some(error.extended_code & 0xff),
        _ => None,
    }
}
