//! The files in the cache folder: the signed file as it came, a note of the
//! serial numbers seen, and the lock on both.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use allmedia_signed::{KeyId, Kind, MAX_LEN, PublicKey};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::Error;

/// Longer than any note written here.
const MAX_NOTE: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct Cache {
    folder: PathBuf,
    /// Its name is the first part of the names of the files.
    kind: Kind,
}

/// The right to change the files of one kind, across all processes. The
/// system gives it back when a process ends, however it ends.
///
/// The lock file is empty and stays: if it were deleted, two could hold two
/// different files of the same name.
#[derive(Debug)]
pub(crate) struct Hold(File);

impl Drop for Hold {
    fn drop(&mut self) {
        // Closing the file is not enough on Unix: a child process that is
        // being started has a copy of the handle for a moment.
        let _ = self.0.unlock();
    }
}

/// What is remembered beside the signed file.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    /// The highest serial number seen, for each key id. By key, so that a key
    /// that was taken out of the app takes its numbers with it: whoever stole
    /// it can't have used them all up.
    #[serde(default)]
    pub(crate) seen: BTreeMap<String, u64>,
    /// About the signed file in the cache.
    #[serde(default)]
    pub(crate) held: Option<Held>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Held {
    pub(crate) serial: u64,
    /// Where it came from, without the query. An ETag means nothing elsewhere.
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) etag: Option<String>,
}

impl Note {
    /// The highest serial number seen with any of `keys`.
    pub(crate) fn newest(&self, keys: &[PublicKey]) -> u64 {
        let seen = |key: &PublicKey| self.seen.get(&key.id().to_string());
        keys.iter().filter_map(seen).copied().max().unwrap_or(0)
    }

    /// Whether that is news.
    pub(crate) fn saw(&mut self, key: KeyId, serial: u64) -> bool {
        let seen = self.seen.entry(key.to_string()).or_default();
        let news = serial > *seen;
        *seen = serial.max(*seen);
        news
    }
}

impl Cache {
    pub(crate) fn new(folder: PathBuf, kind: Kind) -> Self {
        Self { folder, kind }
    }

    fn file(&self, end: &str) -> PathBuf {
        self.folder.join(format!("{}.{end}", self.kind))
    }

    fn signed(&self) -> PathBuf {
        self.file("signed")
    }

    fn note(&self) -> PathBuf {
        self.file("seen.json")
    }

    /// Waits for the right to change the files, and makes the folder if there
    /// is none. Nobody has it for longer than it takes to write them.
    ///
    /// Reading needs no lock: each file is put in place whole, and the signed
    /// one before the note about it.
    pub(crate) fn hold(&self) -> Result<Hold, Error> {
        fs::create_dir_all(&self.folder).map_err(failed(&self.folder))?;
        let path = self.file("lock");
        let mut options = File::options();
        options.create(true).truncate(false).write(true);
        let file = options.open(&path).map_err(failed(&path))?;
        loop {
            match file.lock() {
                Ok(()) => break,
                // A signal came while it waited.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Some network drives have no locks. Newer values there are
                // worth more than the protection.
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "no lock on the cache");
                    break;
                }
            }
        }
        Ok(Hold(file))
    }

    /// The signed file, not checked in any way. `None` if there is none.
    pub(crate) fn read_signed(&self) -> Result<Option<Vec<u8>>, Error> {
        // One byte more than allowed is enough to have it refused.
        read(&self.signed(), MAX_LEN + 1)
    }

    /// An empty one if there is none, or none that can be read. The signed
    /// file has a serial number of its own, so little is lost with the note.
    pub(crate) fn read_note(&self) -> Note {
        let path = self.note();
        match read(&path, MAX_NOTE) {
            Ok(None) => Note::default(),
            Ok(Some(json)) => serde_json::from_slice(&json).unwrap_or_else(|e| {
                warn!(path = %path.display(), error = %e, "the note on signed files is damaged");
                Note::default()
            }),
            Err(e) => {
                warn!(error = %e, "the note on signed files can't be read");
                Note::default()
            }
        }
    }

    pub(crate) fn write_signed(&self, bytes: &[u8]) -> Result<(), Error> {
        Self::write(&self.signed(), bytes)
    }

    pub(crate) fn write_note(&self, note: &Note) -> Result<(), Error> {
        let path = self.note();
        let json = serde_json::to_vec(note).map_err(|e| failed(&path)(e.into()))?;
        Self::write(&path, &json)
    }

    /// Puts a file in place whole or not at all. The caller holds the lock.
    fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        // A name of its own even where the system has no locks.
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let new = path.with_extension(format!("{}-{count}.new", process::id()));
        let write = || {
            let mut file = File::create(&new)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&new, path)
        };
        write().map_err(|e| {
            let _ = fs::remove_file(&new);
            failed(path)(e)
        })
    }
}

/// The first `limit` bytes of a file.
fn read(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, Error> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(path)(e)),
    };
    let mut bytes = Vec::new();
    match file.take(limit as u64).read_to_end(&mut bytes) {
        Ok(_) => Ok(Some(bytes)),
        Err(e) => Err(failed(path)(e)),
    }
}

fn failed(path: &Path) -> impl Fn(io::Error) -> Error {
    move |source| Error::Cache {
        path: path.to_owned(),
        source,
    }
}
