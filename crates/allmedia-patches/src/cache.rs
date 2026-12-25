//! The two files in the cache folder: the signed file as it came, and a note
//! of the serial numbers seen.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use allmedia_signed::{KeyId, MAX_LEN, PublicKey};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::Error;

/// Longer than any note written here.
const MAX_NOTE: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct Cache {
    folder: PathBuf,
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

    pub(crate) fn saw(&mut self, key: KeyId, serial: u64) {
        let seen = self.seen.entry(key.to_string()).or_default();
        *seen = serial.max(*seen);
    }
}

impl Cache {
    pub(crate) fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    fn signed(&self) -> PathBuf {
        self.folder.join("patches.signed")
    }

    fn note(&self) -> PathBuf {
        self.folder.join("patches.seen.json")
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
                warn!(path = %path.display(), error = %e, "the note on patches is damaged");
                Note::default()
            }),
            Err(e) => {
                warn!(error = %e, "the note on patches can't be read");
                Note::default()
            }
        }
    }

    pub(crate) fn write_signed(&self, bytes: &[u8]) -> Result<(), Error> {
        self.write(&self.signed(), bytes)
    }

    pub(crate) fn write_note(&self, note: &Note) -> Result<(), Error> {
        let path = self.note();
        let json = serde_json::to_vec(note).map_err(|e| failed(&path)(e.into()))?;
        self.write(&path, &json)
    }

    /// Puts a file in place whole or not at all.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        fs::create_dir_all(&self.folder).map_err(failed(&self.folder))?;
        // With the process in its name: the app and the command-line tool may
        // both be at it.
        let new = path.with_extension(format!("{}.new", std::process::id()));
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
