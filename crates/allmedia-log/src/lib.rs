//! The apps' log file: a [`tracing`] subscriber that writes one line per
//! event, with a size cap.
//!
//! [`init`] installs it for the whole process. What goes in the log is up to
//! the callers: keep credentials and the queries of links out of events. See
//! the README for the format and the promises.

pub mod crash;
mod file;
mod line;
mod subscriber;
#[cfg(test)]
mod testing;

use std::{
    env,
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

pub use line::bare_link;
pub use tracing::Level;

use subscriber::FileLog;

/// The examples in the README are compiled with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}

/// Overrides [`Config::level`]: `error`, `warn`, `info` or `debug`.
pub const LEVEL_ENV: &str = "ALLMEDIA_LOG";

/// The default of [`Config::max_size`]: 1 MiB.
pub const DEFAULT_MAX_SIZE: u64 = 1024 * 1024;

/// What to log, and where.
#[derive(Debug, Clone)]
pub struct Config {
    /// The log file. Missing folders above it are made.
    pub file: PathBuf,
    /// The lowest level written. [`LEVEL_ENV`] overrides it.
    pub level: Level,
    /// At this many bytes the file becomes `<name>.1`, replacing an older
    /// one, and a new file starts.
    pub max_size: u64,
    /// Also copy every line to stderr.
    pub stderr: bool,
}

impl Config {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self {
            file: file.into(),
            level: Level::INFO,
            max_size: DEFAULT_MAX_SIZE,
            stderr: false,
        }
    }
}

/// The installed log.
#[derive(Debug, Clone)]
pub struct Log {
    path: Arc<Path>,
}

impl Log {
    /// The file being written to.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Why the log could not be installed.
#[derive(Debug)]
#[non_exhaustive]
pub enum InitError {
    /// The file, or a folder above it, could not be made or opened.
    File { path: PathBuf, source: io::Error },
    /// The process has a subscriber already, this one or another.
    AlreadyInstalled,
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { path, source } => {
                write!(f, "can't write the log {}: {source}", path.display())
            }
            Self::AlreadyInstalled => f.write_str("a log is installed already"),
        }
    }
}

impl Error for InitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::File { source, .. } => Some(source),
            Self::AlreadyInstalled => None,
        }
    }
}

/// The file of the installed log, for the end of a crash report.
static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Opens the file and installs the log for the whole process. This works
/// once; after an error nothing is installed.
pub fn init(config: Config) -> Result<Log, InitError> {
    let wanted = env::var(LEVEL_ENV).ok().filter(|v| !v.trim().is_empty());
    let named = wanted.as_deref().map(level_named);
    let log = FileLog::open(&Config {
        level: named.flatten().unwrap_or(config.level),
        ..config.clone()
    })
    .map_err(|source| InitError::File {
        path: config.file.clone(),
        source,
    })?;
    tracing::subscriber::set_global_default(log).map_err(|_| InitError::AlreadyInstalled)?;
    let _ = FILE.set(config.file.clone());
    if named == Some(None) {
        tracing::warn!(
            value = wanted,
            "{LEVEL_ENV} is not error, warn, info or debug; using {}",
            config.level
        );
    }
    Ok(Log {
        path: config.file.into(),
    })
}

fn level_named(name: &str) -> Option<Level> {
    match name.trim().to_ascii_lowercase().as_str() {
        "error" => Some(Level::ERROR),
        "warn" => Some(Level::WARN),
        "info" => Some(Level::INFO),
        "debug" => Some(Level::DEBUG),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_levels_have_names() {
        assert_eq!(level_named("debug"), Some(Level::DEBUG));
        assert_eq!(level_named(" WARN "), Some(Level::WARN));
        assert_eq!(level_named("info"), Some(Level::INFO));
        assert_eq!(level_named("error"), Some(Level::ERROR));
        assert_eq!(level_named("loud"), None);
    }
}
