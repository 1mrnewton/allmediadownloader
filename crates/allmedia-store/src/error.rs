use std::{error::Error, fmt, path::PathBuf};

#[derive(Debug)]
#[non_exhaustive]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Io(String),
    /// A row couldn't be read back (bad JSON, bad id). Usually a bug or a
    /// hand-edited database.
    Corrupt(String),
    /// The database was written by a newer version of the app.
    TooNew {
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
            Self::TooNew { found, supported } => write!(
                f,
                "the database is from a newer version of the app (schema {found}, this version supports {supported})"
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
