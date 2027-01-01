//! The files in the folder of the caller's choice.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use allmedia_signed::{KeyId, MAX_LEN, PublicKey};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::{Error, Package, Sha256, Version};

/// Longer than any note written here.
const MAX_NOTE: usize = 64 * 1024;

/// How the names of all downloads begin.
const DOWNLOAD: &str = "update-";
/// How the names of files end that are being written.
const NEW: &str = ".new";

#[derive(Debug, Clone)]
pub(crate) struct Folder(PathBuf);

/// The highest serial number seen, for each key id. By key, so that a key
/// that was taken out of the app takes its numbers with it: whoever stole it
/// can't have used them all up.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Note {
    #[serde(default)]
    seen: BTreeMap<String, u64>,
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

/// The right to change a part of the folder, across all processes. The system
/// gives it back when a process ends, however it ends.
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

impl Folder {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// Makes the folder if there is none, for its owner only.
    pub(crate) fn create(&self) -> Result<(), Error> {
        make_folder(&self.0).map_err(failed(&self.0))
    }

    /// Waits for the right to change the manifest and the note. Nobody has
    /// it for longer than it takes to write two small files.
    pub(crate) fn hold_manifest(&self) -> Result<Hold, Error> {
        let (path, file) = self.lock_file("manifest.lock")?;
        loop {
            match file.lock() {
                Ok(()) => break,
                // A signal came while it waited.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    no_locks(&path, &e);
                    break;
                }
            }
        }
        Ok(Hold(file))
    }

    /// The right to change the downloads. `None` if another has it.
    pub(crate) fn hold_downloads(&self) -> Result<Option<Hold>, Error> {
        let (path, file) = self.lock_file("download.lock")?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => no_locks(&path, &e),
        }
        Ok(Some(Hold(file)))
    }

    fn lock_file(&self, name: &str) -> Result<(PathBuf, File), Error> {
        let path = self.0.join(name);
        let mut options = File::options();
        options.create(true).truncate(false).write(true);
        match for_owner_only(&mut options).open(&path) {
            Ok(file) => Ok((path, file)),
            Err(e) => Err(failed(&path)(e)),
        }
    }

    fn manifest(&self) -> PathBuf {
        self.0.join("manifest.signed")
    }

    fn note(&self) -> PathBuf {
        self.0.join("seen.json")
    }

    /// The signed manifest, not checked in any way. `None` if there is none.
    pub(crate) fn read_manifest(&self) -> Result<Option<Vec<u8>>, Error> {
        // One byte more than allowed is enough to have it refused.
        read(&self.manifest(), MAX_LEN + 1)
    }

    pub(crate) fn write_manifest(&self, bytes: &[u8]) -> Result<(), Error> {
        self.write(&self.manifest(), bytes)
    }

    /// An empty one if there is none, or none that can be read. The signed
    /// manifest has a serial number of its own, so little is lost with it.
    pub(crate) fn read_note(&self) -> Note {
        let path = self.note();
        match read(&path, MAX_NOTE) {
            Ok(None) => Note::default(),
            Ok(Some(json)) => serde_json::from_slice(&json).unwrap_or_else(|e| {
                warn!(path = %path.display(), error = %e, "the note on updates is damaged");
                Note::default()
            }),
            Err(e) => {
                warn!(error = %e, "the note on updates can't be read");
                Note::default()
            }
        }
    }

    pub(crate) fn write_note(&self, note: &Note) -> Result<(), Error> {
        let path = self.note();
        let json = serde_json::to_vec(note).map_err(|e| failed(&path)(e.into()))?;
        self.write(&path, &json)
    }

    /// Puts a file in place whole or not at all.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        // A name of its own even where the system has no locks.
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let new = with_end(path, &format!(".{}-{count}{NEW}", process::id()));
        let write = || {
            let mut options = File::options();
            options.write(true).create(true).truncate(true);
            let mut file = for_owner_only(&mut options).open(&new)?;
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

    /// Where the whole file goes.
    ///
    /// The name says which content it is, not only which version. So a file
    /// that was exchanged under the same version is never taken for the one
    /// before, nor continued from it. It ends as the published one does,
    /// because systems go by that when they open it.
    pub(crate) fn download(&self, version: &Version, package: &Package) -> PathBuf {
        let sum = package.sha256.to_string();
        let end = package
            .url
            .path()
            .rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, end)| end)
            .filter(|end| (1..=12).contains(&end.len()))
            .filter(|end| end.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map_or(String::new(), |end| format!(".{end}"));
        self.0
            .join(format!("{DOWNLOAD}{version}-{}{end}", &sum[..16]))
    }

    /// Where it is until it is whole.
    pub(crate) fn part(download: &Path) -> PathBuf {
        with_end(download, ".part")
    }

    /// Deletes the downloads that are not in `keep`, and what was left behind
    /// by a process that ended while it wrote. The caller holds both locks.
    pub(crate) fn clean(&self, keep: &[PathBuf]) -> Result<(), Error> {
        for entry in fs::read_dir(&self.0).map_err(failed(&self.0))? {
            let path = entry.map_err(failed(&self.0))?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let ours = name.starts_with(DOWNLOAD) || name.ends_with(NEW);
            if ours && !keep.contains(&path) {
                remove(&path)?;
            }
        }
        Ok(())
    }
}

/// Makes `folder` if there is none. On Unix nobody but its owner can look into
/// it, as with the rest of the app's data; on Windows it has the rights of the
/// user's profile. The folders above it are made as the system makes them.
fn make_folder(folder: &Path) -> io::Result<()> {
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

/// Whatever these options make, only its owner can read and write.
pub(crate) fn for_owner_only(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// Whether the file at `path` is the one `package` describes. `None` if there
/// is no file.
pub(crate) fn is_intact(path: &Path, package: &Package) -> Result<Option<bool>, Error> {
    let check = || -> io::Result<bool> {
        let about = fs::metadata(path)?;
        // The size alone tells most of the bad ones, without reading them.
        if !about.is_file() || about.len() != package.size {
            return Ok(false);
        }
        Ok(Sha256::of_file(path)? == (package.size, package.sha256))
    };
    match check() {
        Ok(good) => Ok(Some(good)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failed(path)(e)),
    }
}

/// Deletes a file, if it is there.
pub(crate) fn remove(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(failed(path)(e)),
        _ => Ok(()),
    }
}

pub(crate) fn failed(path: &Path) -> impl Fn(io::Error) -> Error {
    move |source| Error::Folder {
        path: path.to_owned(),
        source,
    }
}

/// Some network drives have no locks. An update there is worth more than the
/// protection, and a mix-up is found by its hash.
fn no_locks(path: &Path, e: &io::Error) {
    warn!(path = %path.display(), error = %e, "no lock on the folder of updates");
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(end);
    name.into()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_is_named_after_its_version_its_content_and_its_kind() {
        let folder = Folder::new("f".into());
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        for (link, end) in [
            ("https://a.example/v/App.dmg", ".dmg"),
            ("https://a.example/App.AppImage?x=.exe", ".AppImage"),
            ("https://a.example/app.tar.gz", ".gz"),
            ("https://a.example/v1.2/app", ""),
            ("https://a.example/app.", ""),
            ("https://a.example/app.d%2Fmg", ""),
            ("https://a.example/app.averyverylongend", ""),
            ("https://a.example/", ""),
        ] {
            let package = Package {
                url: link.parse().unwrap(),
                size: 3,
                sha256: sum.parse().unwrap(),
                min_os: None,
            };
            let version = "1.2.3-beta.1".parse().unwrap();
            let path = folder.download(&version, &package);
            let name = format!("update-1.2.3-beta.1-ba7816bf8f01cfea{end}");
            assert_eq!(path, Path::new("f").join(&name), "{link}");
            let part = Path::new("f").join(name + ".part");
            assert_eq!(Folder::part(&path), part);
        }
    }
}
