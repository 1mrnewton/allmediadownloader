//! What is saved about torrents beside the database: it is too large for a
//! row that is written every few seconds.
//!
//! In the folder `torrents` next to the database are, for each job, its
//! torrent file (`<job>.torrent`) and what the session had to say about the
//! pieces on the disk when it was last asked (`<job>.resume`). There is also a
//! list of the files that it has made, with what tells each from any other
//! that has its place later, and before that of each that it is about to make
//! (`<job>.made`). It grows line by line while the
//! torrent runs: after a crash nothing else tells those files from the user's.
//! `dht.nodes` is for all of them.
//!
//! Only the user can read them: the torrent file of a private tracker has the
//! key in it that the tracker knows them by.
//!
//! A core without a database keeps it in memory.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use allmedia_store::{JobId, private};
use allmedia_torrent::Metainfo;
use tokio::{
    sync::oneshot,
    time::{MissedTickBehavior, interval},
};
use tracing::warn;

use super::record::{Proof, Proofs};

const FOLDER: &str = "torrents";
const METAINFO: &str = "torrent";
const RESUME: &str = "resume";
const MADE: &str = "made";
const DHT: &str = "dht.nodes";

/// How long a note of a complete file may be in the hands of the system only.
/// A torrent can have thousands of files that are complete in a second, and
/// the disk takes some milliseconds for each time it is waited for.
const FLUSH: Duration = Duration::from_secs(1);

/// Clones share it.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    place: Arc<Place>,
    /// The jobs with notes that a power failure could still take back.
    unsafe_notes: Arc<Mutex<HashSet<JobId>>>,
    /// How often the disk was waited for.
    #[cfg(test)]
    pub(crate) flushes: Arc<std::sync::atomic::AtomicUsize>,
    /// How often the files of a torrent were flushed to save its state. Who
    /// holds the lock holds the next flush up.
    #[cfg(test)]
    pub(crate) file_flushes: Arc<tokio::sync::Mutex<usize>>,
    /// How often the files of a torrent were removed. Whoever holds this holds
    /// up the next removal.
    #[cfg(test)]
    pub(crate) removals: Arc<tokio::sync::Mutex<usize>>,
}

#[derive(Debug)]
enum Place {
    Folder(PathBuf),
    Memory(Mutex<HashMap<String, Vec<u8>>>),
}

impl Kept {
    /// Beside this database.
    pub(crate) fn new(database: Option<&Path>) -> Self {
        Self::within(database.map(|path| path.with_file_name(FOLDER)))
    }

    /// In this folder, or in memory.
    pub(crate) fn within(folder: Option<PathBuf>) -> Self {
        Self {
            place: Arc::new(match folder {
                Some(folder) => Place::Folder(folder),
                None => Place::Memory(Mutex::default()),
            }),
            unsafe_notes: Arc::default(),
            #[cfg(test)]
            flushes: Arc::default(),
            #[cfg(test)]
            file_flushes: Arc::default(),
            #[cfg(test)]
            removals: Arc::default(),
        }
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

    /// Adds what was noted about a file that the torrent makes. Waits until
    /// the system has it: from then on not even a crash of the app takes it
    /// back.
    ///
    /// A power failure can, until it is [flushed](Self::flush). Then a file
    /// that was complete passes for an unfinished one, and all of it is read
    /// to see whose it is. That of one that was only begun needs no flushing:
    /// a file without a note is left alone.
    pub(crate) fn note(&self, id: JobId, at: usize, proof: Proof) {
        if let Err(e) = (self.place).append(&file(id, MADE), line(at, proof).as_bytes()) {
            warn!(%id, "couldn't save that file {at} of the torrent is its own: {e}");
        } else if matches!(proof, Proof::Whole(_)) {
            self.unsafe_notes().insert(id);
        }
    }

    /// [Notes](Self::note) what is told, unless that is what was noted of the
    /// file last, and tells whether it was news. `known` is what was noted
    /// until now.
    ///
    /// What was noted before the last does not count. A file that has gone is
    /// made anew, and the system may give it the number of the old one: then
    /// it is the same as before, but by now there is a note that it was only
    /// about to be made.
    pub(crate) fn note_news(
        &self,
        id: JobId,
        known: Proofs,
    ) -> impl Fn(usize, Proof) -> bool + Send + Sync + use<> {
        let (kept, known) = (self.clone(), Mutex::new(known));
        move |at, proof| {
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            let is_news = known.insert(at, proof) != Some(proof);
            if is_news {
                kept.note(id, at, proof);
            }
            is_news
        }
    }

    fn unsafe_notes(&self) -> std::sync::MutexGuard<'_, HashSet<JobId>> {
        (self.unsafe_notes.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until a power failure takes back none of the notes of this job.
    pub(crate) async fn flush(&self, id: JobId) {
        // One that comes from here on is for the next time, even if the disk
        // gets it now.
        if !self.unsafe_notes().remove(&id) {
            return;
        }
        #[cfg(test)]
        (self.flushes).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.with(move |place| {
            if let Err(e) = place.sync(&file(id, MADE)) {
                warn!(%id, "couldn't make sure of the files of the torrent: {e}");
            }
        })
        .await;
    }

    /// Flushes what comes about this job for as long as the other end of
    /// `ended` is there, and then a last time.
    pub(crate) async fn keep_flushing(self, id: JobId, mut ended: oneshot::Receiver<()>) {
        let mut tick = interval(FLUSH);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let is_over = tokio::select! {
                _ = &mut ended => true,
                _ = tick.tick() => false,
            };
            self.flush(id).await;
            if is_over {
                return;
            }
        }
    }

    pub(crate) async fn proofs(&self, id: JobId) -> Proofs {
        let bytes = self.read(file(id, MADE)).await.unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        // The last one about a file counts, and one that was cut off is none.
        let proofs = text.lines().map(serde_json::from_str::<(usize, Proof)>);
        proofs.filter_map(Result::ok).collect()
    }

    /// In place of all that were noted until now. A power failure leaves
    /// either these or the others.
    pub(crate) async fn keep_proofs(&self, id: JobId, proofs: &Proofs) {
        let lines: String = proofs.iter().map(|(at, proof)| line(*at, *proof)).collect();
        #[cfg(test)]
        (self.flushes).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.save(file(id, MADE), lines.into(), true).await;
    }

    pub(crate) async fn dht(&self) -> Option<Vec<u8>> {
        self.read(DHT.to_owned()).await
    }

    pub(crate) async fn keep_dht(&self, state: Vec<u8>) {
        self.write(DHT.to_owned(), state).await;
    }

    pub(crate) async fn forget(&self, id: JobId) {
        self.unsafe_notes().remove(&id);
        self.with(move |place| {
            for kind in [METAINFO, RESUME, MADE] {
                place.remove(&file(id, kind));
            }
        })
        .await;
    }

    /// Deletes what belongs to none of `jobs`: the app was cut off while it
    /// removed one, or before it had saved a new one. And closes the rest to
    /// others: older versions of the app had left it open.
    pub(crate) async fn tidy(&self, jobs: HashSet<JobId>) {
        self.with(move |place| place.tidy(&jobs)).await;
    }

    async fn read(&self, name: String) -> Option<Vec<u8>> {
        self.with(move |place| place.read(&name)).await?
    }

    async fn write(&self, name: String, bytes: Vec<u8>) {
        self.save(name, bytes, false).await;
    }

    async fn save(&self, name: String, bytes: Vec<u8>, is_flushed: bool) {
        self.with(move |place| {
            if let Err(e) = place.write(&name, &bytes, is_flushed) {
                warn!("couldn't save {name} of the torrents: {e}");
            }
        })
        .await;
    }

    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Place) -> T + Send + 'static,
    ) -> Option<T> {
        let place = self.place.clone();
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

    /// The old one is there until the new one is complete. That holds after a
    /// power failure only if it is flushed.
    fn write(&self, name: &str, bytes: &[u8], is_flushed: bool) -> io::Result<()> {
        match self {
            Self::Folder(folder) => {
                private::make_folder(folder)?;
                let new = folder.join(format!("{name}.new"));
                let mut options = fs::File::options();
                options.write(true).create(true).truncate(true);
                let mut file = private::for_owner_only(&mut options).open(&new)?;
                file.write_all(bytes)?;
                if is_flushed {
                    file.sync_data()?;
                }
                drop(file);
                fs::rename(&new, folder.join(name))
            }
            Self::Memory(files) => {
                let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.insert(name.to_owned(), bytes.to_vec());
                Ok(())
            }
        }
    }

    fn append(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Folder(folder) => {
                private::make_folder(folder)?;
                let mut options = fs::File::options();
                options.append(true).create(true);
                let mut file = private::for_owner_only(&mut options).open(folder.join(name))?;
                file.write_all(bytes)
            }
            Self::Memory(files) => {
                let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
                files.entry(name.to_owned()).or_default().extend(bytes);
                Ok(())
            }
        }
    }

    /// Waits until the disk has all of a file. It is fine if there is none.
    fn sync(&self, name: &str) -> io::Result<()> {
        let Self::Folder(folder) = self else {
            return Ok(());
        };
        // Not every system flushes a file that is only open for reading.
        match fs::File::options().append(true).open(folder.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            file => file?.sync_data(),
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
        let mut closed = private::close_folder_to_others(folder);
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
            } else {
                closed = closed.and(private::close_to_others(&path));
            }
        }
        if let Err(e) = closed {
            // A disk that knows no rights, for one.
            warn!("other users of this computer may be able to read what is kept of torrents: {e}");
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

    /// The system gives the new file the number of the old one.
    #[tokio::test]
    async fn a_file_that_is_made_anew_at_once_is_still_known_as_the_torrents() {
        let dir = TestDir::new("made-anew");
        let here = fs::metadata(&*dir).unwrap();
        let [made, whole] = [Note::Made(&here), Note::Whole(&here)].map(Proof::of);
        let kept = Kept::new(Some(&dir.join("jobs.sqlite3")));
        for was in [made, whole] {
            let id = JobId::new();
            let known = Proofs::from([(0, was)]);
            kept.keep_proofs(id, &known).await;
            let is_news = kept.note_news(id, known);
            assert!(!is_news(0, was), "that is known");
            // Told right before the file is made, and then there already.
            assert!(is_news(0, Proof::Making));
            assert_eq!(kept.proofs(id).await, Proofs::from([(0, Proof::Making)]));
            assert!(is_news(0, was));
            assert_eq!(kept.proofs(id).await, Proofs::from([(0, was)]));
            assert!(!is_news(0, was));
        }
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
            (kept.place)
                .append(&file(id, MADE), b"\n[34,{\"ma")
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
    async fn the_disk_is_waited_for_once_for_many_files() {
        let dir = TestDir::new("flushes");
        let kept = Kept::new(Some(&dir.join("jobs.sqlite3")));
        let here = fs::metadata(&*dir).unwrap();
        let (made, whole) = (Proof::of(Note::Made(&here)), Proof::of(Note::Whole(&here)));
        let flushes = || kept.flushes.load(std::sync::atomic::Ordering::Relaxed);
        let (id, other) = (JobId::new(), JobId::new());
        (0..50).for_each(|at| kept.note(id, at, made));
        kept.flush(id).await;
        assert_eq!(flushes(), 0, "nothing would be lost");
        for round in 1..=2 {
            for at in 0..50 {
                kept.note(id, at, whole);
                kept.note(other, at, whole);
            }
            // They are there at once.
            assert_eq!(kept.proofs(id).await.len(), 50);
            kept.flush(id).await;
            kept.flush(id).await;
            assert_eq!(flushes(), round);
        }

        // By itself, and at the end however soon that comes.
        let (ending, ended) = oneshot::channel();
        let flushing = tokio::spawn(kept.clone().keep_flushing(id, ended));
        kept.note(id, 50, whole);
        while flushes() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        kept.note(id, 51, whole);
        drop(ending);
        flushing.await.unwrap();
        assert_eq!(flushes(), 4);

        // One that has gone has nothing to be flushed.
        kept.forget(other).await;
        kept.flush(other).await;
        assert_eq!(flushes(), 4);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nobody_else_can_read_it_nor_what_an_older_version_has_left() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDir::new("kept-private");
        let folder = dir.join(FOLDER);
        let kept = Kept::new(Some(&dir.join("jobs.sqlite3")));
        let here = fs::metadata(&*dir).unwrap();
        let id = JobId::new();
        let modes = || {
            let entries = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path());
            let all = entries.chain([folder.clone()]);
            let mode = |path: PathBuf| {
                let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                (path.is_dir(), mode)
            };
            let mut modes: Vec<_> = all.map(mode).collect();
            modes.sort_unstable();
            modes
        };
        let private = [
            (false, 0o600),
            (false, 0o600),
            (false, 0o600),
            (true, 0o700),
        ];
        kept.note(id, 0, Proof::of(Note::Made(&here)));
        kept.keep_resume(id, b"state".to_vec()).await;
        kept.keep_dht(b"nodes".to_vec()).await;
        assert_eq!(modes(), private);

        for entry in fs::read_dir(&folder).unwrap() {
            let open = fs::Permissions::from_mode(0o644);
            fs::set_permissions(entry.unwrap().path(), open).unwrap();
        }
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        kept.tidy(HashSet::from([id])).await;
        assert_eq!(modes(), private);
        assert_eq!(kept.resume(id).await, b"state");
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
