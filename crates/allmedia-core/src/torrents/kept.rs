//! What is saved about torrents beside the database: it is too large for a
//! row that is written every few seconds.
//!
//! In the folder `torrents` next to the database are, for each job, its
//! torrent file (`<job>.torrent`) and what the session had to say about the
//! pieces on the disk when it was last asked (`<job>.resume`). There is also a
//! list of the files that it has made, with what tells each from any other
//! that has its place later (`<job>.made`). It grows line by line while the
//! torrent runs: after a crash nothing else tells those files from the user's.
//! `dht.nodes` is for all of them.
//!
//! A core without a database keeps it in memory.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_store::JobId;
use allmedia_torrent::Metainfo;
use tracing::warn;

use super::record::{Proof, Proofs};

const FOLDER: &str = "torrents";
const METAINFO: &str = "torrent";
const RESUME: &str = "resume";
const MADE: &str = "made";
const DHT: &str = "dht.nodes";

/// Clones share it.
#[derive(Debug, Clone)]
pub(crate) struct Kept(Arc<Place>);

#[derive(Debug)]
enum Place {
    Folder(PathBuf),
    Memory(Mutex<HashMap<String, Vec<u8>>>),
}

impl Kept {
    /// Beside this database.
    pub(crate) fn new(database: Option<&Path>) -> Self {
        Self(Arc::new(match database {
            Some(path) => Place::Folder(path.with_file_name(FOLDER)),
            None => Place::Memory(Mutex::default()),
        }))
    }

    pub(crate) async fn metainfo(&self, id: JobId) -> Option<Metainfo> {
        let bytes = self.read(file(id, METAINFO)).await?;
        Metainfo::from_bytes(&bytes)
            .inspect_err(|e| warn!(%id, "the torrent file that was kept is damaged: {e}"))
            .ok()
    }

    pub(crate) async fn keep_metainfo(&self, id: JobId, metainfo: &Metainfo) {
        self.write(file(id, METAINFO), metainfo.to_bytes()).await;
    }

    /// Empty if there is none: then everything is checked.
    pub(crate) async fn resume(&self, id: JobId) -> Vec<u8> {
        self.read(file(id, RESUME)).await.unwrap_or_default()
    }

    pub(crate) async fn keep_resume(&self, id: JobId, state: Vec<u8>) {
        self.write(file(id, RESUME), state).await;
    }

    /// Adds what was noted about a file that the torrent has made. Waits for
    /// the disk, and if the file is complete until even a power failure takes
    /// nothing back: without the note, what somebody writes to it later would
    /// pass for the torrent's own. One that was only begun and has no note is
    /// left alone, so that need not wait.
    pub(crate) fn note(&self, id: JobId, at: usize, proof: Proof) {
        let is_whole = matches!(proof, Proof::Whole(_));
        if let Err(e) = self
            .0
            .append(&file(id, MADE), line(at, proof).as_bytes(), is_whole)
        {
            warn!(%id, "couldn't save that file {at} of the torrent is its own: {e}");
        }
    }

    pub(crate) async fn proofs(&self, id: JobId) -> Proofs {
        let bytes = self.read(file(id, MADE)).await.unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        // The last one about a file counts, and one that was cut off is none.
        let proofs = text.lines().map(serde_json::from_str::<(usize, Proof)>);
        proofs.filter_map(Result::ok).collect()
    }

    /// In place of all that were noted until now.
    pub(crate) async fn keep_proofs(&self, id: JobId, proofs: &Proofs) {
        let lines: String = proofs.iter().map(|(at, proof)| line(*at, *proof)).collect();
        self.write(file(id, MADE), lines.into()).await;
    }

    pub(crate) async fn dht(&self) -> Option<Vec<u8>> {
        self.read(DHT.to_owned()).await
    }

    pub(crate) async fn keep_dht(&self, state: Vec<u8>) {
        self.write(DHT.to_owned(), state).await;
    }

    pub(crate) async fn forget(&self, id: JobId) {
        self.with(move |place| {
            for kind in [METAINFO, RESUME, MADE] {
                place.remove(&file(id, kind));
            }
        })
        .await;
    }

    /// Deletes what belongs to none of `jobs`: the app was cut off while it
    /// removed one, or before it had saved a new one.
    pub(crate) async fn tidy(&self, jobs: HashSet<JobId>) {
        self.with(move |place| place.tidy(&jobs)).await;
    }

    async fn read(&self, name: String) -> Option<Vec<u8>> {
        self.with(move |place| place.read(&name)).await?
    }

    async fn write(&self, name: String, bytes: Vec<u8>) {
        self.with(move |place| {
            if let Err(e) = place.write(&name, bytes) {
                warn!("couldn't save {name} of the torrents: {e}");
            }
        })
        .await;
    }

    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Place) -> T + Send + 'static,
    ) -> Option<T> {
        let place = self.0.clone();
        let worked = tokio::task::spawn_blocking(move || work(&place)).await;
        worked.ok()
    }
}

fn file(id: JobId, kind: &str) -> String {
    format!("{id}.{kind}")
}

/// Begins with an end, for the one before may have been cut off.
fn line(at: usize, proof: Proof) -> String {
    // Numbers and names of its own can always be written.
    let proof = serde_json::to_string(&(at, proof)).unwrap_or_default();
    format!("\n{proof}\n")
}

impl Place {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        match self {
            Self::Folder(folder) => match fs::read(folder.join(name)) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => {
                    warn!("couldn't read {name} of the torrents: {e}");
                    None
                }
            },
            Self::Memory(files) => {
                let files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.get(name).cloned()
            }
        }
    }

    /// The old one is there until the new one is complete.
    fn write(&self, name: &str, bytes: Vec<u8>) -> io::Result<()> {
        match self {
            Self::Folder(folder) => {
                fs::create_dir_all(folder)?;
                let new = folder.join(format!("{name}.new"));
                fs::write(&new, bytes)?;
                fs::rename(&new, folder.join(name))
            }
            Self::Memory(files) => {
                let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.insert(name.to_owned(), bytes);
                Ok(())
            }
        }
    }

    fn append(&self, name: &str, bytes: &[u8], is_to_last: bool) -> io::Result<()> {
        match self {
            Self::Folder(folder) => {
                fs::create_dir_all(folder)?;
                let mut file = fs::File::options();
                let mut file = file.append(true).create(true).open(folder.join(name))?;
                file.write_all(bytes)?;
                match is_to_last {
                    true => file.sync_data(),
                    false => Ok(()),
                }
            }
            Self::Memory(files) => {
                let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.entry(name.to_owned()).or_default().extend(bytes);
                Ok(())
            }
        }
    }

    fn remove(&self, name: &str) {
        match self {
            Self::Folder(folder) => remove_quietly(&folder.join(name)),
            Self::Memory(files) => {
                let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.remove(name);
            }
        }
    }

    fn tidy(&self, jobs: &HashSet<JobId>) {
        let Self::Folder(folder) = self else {
            return;
        };
        // There is no folder before the first torrent.
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let kind = path.extension().and_then(OsStr::to_str);
            let of = path.file_stem().and_then(OsStr::to_str);
            let of = of.and_then(|stem| stem.parse::<JobId>().ok());
            let is_useless = match kind {
                Some(METAINFO | RESUME | MADE) => of.is_some_and(|id| !jobs.contains(&id)),
                Some("new") => true,
                _ => false,
            };
            if is_useless {
                remove_quietly(&path);
            }
        }
    }
}

fn remove_quietly(path: &Path) {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            warn!("couldn't delete {}: {e}", path.display());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_torrent::storage::Note;

    use super::*;
    use crate::torrents::test_dir::TestDir;

    #[tokio::test]
    async fn what_belongs_to_no_job_goes() {
        let dir = TestDir::new("kept");
        let kept = Kept::new(Some(&dir.join("jobs.sqlite3")));
        let (one, other) = (JobId::new(), JobId::new());
        // Nothing is made before there is something to keep.
        kept.tidy(HashSet::new()).await;
        assert!(kept.resume(one).await.is_empty() && !dir.join(FOLDER).exists());

        kept.keep_resume(one, b"one".to_vec()).await;
        kept.keep_resume(other, b"other".to_vec()).await;
        kept.keep_dht(b"nodes".to_vec()).await;
        kept.keep_resume(one, b"two".to_vec()).await;
        kept.tidy(HashSet::from([one])).await;
        assert_eq!(kept.resume(one).await, b"two");
        assert!(kept.resume(other).await.is_empty());
        assert_eq!(kept.dht().await.unwrap(), b"nodes");
        kept.forget(one).await;
        let left = fs::read_dir(dir.join(FOLDER)).unwrap().count();
        assert_eq!(left, 1);
    }

    #[tokio::test]
    async fn the_files_that_a_torrent_has_made_are_listed_one_by_one() {
        let dir = TestDir::new("made");
        let here = fs::metadata(&*dir).unwrap();
        let made = Proof::of(Note::Made(&here));
        let whole = Proof::of(Note::Whole(&here));
        let both = Proofs::from([(12, whole), (0, made)]);
        for kept in [Kept::new(Some(&dir.join("jobs.sqlite3"))), Kept::new(None)] {
            let id = JobId::new();
            assert!(kept.proofs(id).await.is_empty());
            kept.note(id, 12, made);
            kept.note(id, 0, made);
            kept.note(id, 12, whole);
            kept.tidy(HashSet::from([id])).await;
            assert_eq!(kept.proofs(id).await, both);
            // The app was cut off in the middle of a line.
            kept.0
                .append(&file(id, MADE), b"\n[34,{\"ma", false)
                .unwrap();
            assert_eq!(kept.proofs(id).await, both);
            kept.note(id, 3, made);
            assert_eq!(kept.proofs(id).await.len(), 3);
            kept.keep_proofs(id, &both).await;
            assert_eq!(kept.proofs(id).await, both);
            kept.forget(id).await;
            assert!(kept.proofs(id).await.is_empty());
        }
    }

    #[tokio::test]
    async fn without_a_database_it_is_in_memory() {
        let kept = Kept::new(None);
        let id = JobId::new();
        kept.keep_resume(id, vec![1]).await;
        assert_eq!(kept.clone().resume(id).await, [1]);
        kept.forget(id).await;
        assert!(kept.resume(id).await.is_empty());
    }
}
