//! Writing jobs to the database, and what did not get there.
//!
//! A write can fail while the app runs, on a disk that has run full for
//! example. The job goes on: memory is what counts until the core stops. What
//! the database lacks is remembered, and tried again:
//!
//! - after a pause that grows while nothing helps ([`Actor::try_again`]), in
//!   a task of its own, so that the jobs go on meanwhile,
//! - and once more by a shutdown.
//!
//! A database that another program has locked makes every write wait for
//! seconds before it fails, and the actor with it. So after the first one
//! that failed for that reason the actor only remembers what is to be
//! written, until a try has come through. It does the same while a try is on
//! its way, for what that one writes is older.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use allmedia_store::{JobId, JobState, ProgressUpdate, Store, StoreError};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use super::Actor;
use crate::task::Internal;

/// How long after a failure it is tried again for the first time. The pause
/// doubles with every try that saves nothing.
pub(crate) const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);

/// What is written about a job after it has been added, each with a call of
/// its own. In the order in which a shutdown writes them: a core killed in
/// the middle of it must not leave a state without the facts behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Part {
    /// Where it is downloaded from, and the headers that go with it.
    Link,
    Destination,
    Progress,
    Meta,
    State,
    /// The job is gone, and so must be its row.
    Removal,
}

/// One part of a job as it was when it was to be written.
enum Write {
    Link(String, Vec<(String, String)>),
    Destination(String, PathBuf),
    Progress(ProgressUpdate),
    Meta(Option<String>),
    State(JobState),
    /// With the time in Unix milliseconds: this can be written much later.
    Completed(i64),
    Removal,
}

impl Write {
    async fn run(self, store: &Store, id: JobId) -> Result<(), StoreError> {
        match self {
            Self::Link(url, headers) => store.set_link(id, url, headers).await,
            Self::Destination(name, dest) => store.set_destination(id, name, dest).await,
            Self::Progress(update) => store.save_progress(vec![(id, update)]).await,
            Self::Meta(meta) => store.set_meta(id, meta).await,
            Self::State(state) => store.set_state(id, state).await,
            Self::Completed(at) => store.set_completed(id, at).await,
            Self::Removal => store.delete_job(id).await,
        }
    }
}

/// The parts of jobs that the database does not have as they are.
pub(super) struct Unsaved {
    /// With the number of the change that is missing, which tells whether
    /// there was another one while the part was written.
    parts: BTreeMap<(JobId, Part), u64>,
    changes: u64,
    /// The last write failed because of another program's lock.
    is_locked: bool,
    /// When to try again. `None` while there is nothing to save, and while a
    /// try is on its way.
    due: Option<Instant>,
    /// How many tries in a row have saved nothing.
    vain: u32,
    /// The pause before the first one: see [`crate::Waits::unsaved`].
    first_pause: Duration,
    trying: Option<JoinHandle<()>>,
}

impl Unsaved {
    pub(super) fn new(first_pause: Duration) -> Self {
        Self {
            parts: BTreeMap::new(),
            changes: 0,
            is_locked: false,
            due: None,
            vain: 0,
            first_pause,
            trying: None,
        }
    }

    pub(super) fn has(&self, id: JobId, part: Part) -> bool {
        self.parts.contains_key(&(id, part))
    }

    /// Keeps how a write of `part` ended. A success makes up for every
    /// failure before it, because a part is always written whole.
    pub(super) fn note(&mut self, id: JobId, part: Part, result: &Result<(), StoreError>) {
        self.is_locked = result.as_ref().is_err_and(StoreError::is_locked);
        if result.is_ok() {
            self.parts.remove(&(id, part));
            self.rest();
        } else {
            self.put_off(id, part);
        }
    }

    /// `part` is to be written, and not now.
    pub(super) fn put_off(&mut self, id: JobId, part: Part) {
        self.changes += 1;
        self.parts.insert((id, part), self.changes);
        if self.trying.is_none() && self.due.is_none() {
            self.due = Some(Instant::now() + self.pause());
        }
    }

    /// Whether a write is to wait for the next try, instead of being made at
    /// once.
    pub(super) fn is_to_wait(&self) -> bool {
        self.is_locked || self.trying.is_some()
    }

    /// When to call [`Actor::try_again`].
    pub(super) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// The row of a removed job has no parts left to save.
    pub(super) fn forget(&mut self, id: JobId) {
        self.parts.retain(|(j, _), _| *j != id);
        self.rest();
    }

    fn rest(&mut self) {
        if self.parts.is_empty() {
            self.due = None;
            self.vain = 0;
            self.is_locked = false;
        }
    }

    fn pause(&self) -> Duration {
        let doubled = 2_u32.saturating_pow(self.vain);
        self.first_pause.saturating_mul(doubled).min(LONGEST_PAUSE)
    }

    /// Takes in what a try has saved, and sets the time of the next one.
    /// Returns the parts that the database now has as they are.
    fn tried(&mut self, tried: &Tried) -> Vec<(JobId, Part)> {
        self.trying = None;
        let mut settled = Vec::new();
        for (id, part, change) in &tried.saved {
            if self.parts.get(&(*id, *part)) == Some(change) {
                self.parts.remove(&(*id, *part));
                settled.push((*id, *part));
            }
        }
        self.is_locked = tried.is_locked;
        self.vain = match tried.saved.is_empty() {
            true => self.vain.saturating_add(1),
            false => 0,
        };
        self.due = Some(match tried.failed {
            Some(_) => Instant::now() + self.pause(),
            // What there is came while this was written.
            None => Instant::now(),
        });
        self.rest();
        settled
    }
}

/// How a try to save what the database lacks has ended.
pub(crate) struct Tried {
    /// What was written, with the numbers of the changes.
    saved: Vec<(JobId, Part, u64)>,
    /// The first error.
    failed: Option<StoreError>,
    /// It ended before its time, because the database was locked.
    is_locked: bool,
}

impl Tried {
    async fn all(store: Store, writes: Vec<(JobId, Part, u64, Option<Write>)>) -> Self {
        let mut tried = Self {
            saved: Vec::new(),
            failed: None,
            is_locked: false,
        };
        for (id, part, change, write) in writes {
            let result = match write {
                Some(write) => write.run(&store, id).await,
                None => Ok(()),
            };
            match result {
                Ok(()) => tried.saved.push((id, part, change)),
                Err(e) => {
                    tried.is_locked = e.is_locked();
                    tried.failed.get_or_insert(e);
                    if tried.is_locked {
                        break;
                    }
                }
            }
        }
        tried
    }
}

impl Actor {
    /// Writes one part of a job as it is in memory now. A failure is logged
    /// and made up for later.
    pub(super) async fn save(&mut self, id: JobId, part: Part) {
        if self.unsaved.is_to_wait() {
            if part == Part::Removal {
                self.unsaved.forget(id);
            }
            self.unsaved.put_off(id, part);
        } else {
            let _ = self.save_now(id, part).await;
        }
    }

    async fn save_now(&mut self, id: JobId, part: Part) -> Result<(), StoreError> {
        if part == Part::Removal {
            self.unsaved.forget(id);
        }
        let result = match self.write_of(id, part) {
            Some(write) => write.run(&self.store, id).await,
            None => Ok(()),
        };
        if let Err(e) = &result {
            warn!(%id, ?part, "couldn't save the download: {e}");
        }
        self.unsaved.note(id, part, &result);
        result
    }

    /// `None`: there is nothing to write.
    fn write_of(&self, id: JobId, part: Part) -> Option<Write> {
        if part == Part::Removal {
            return Some(Write::Removal);
        }
        let rec = &self.jobs.get(&id)?.rec;
        Some(match part {
            Part::Link => Write::Link(rec.url.clone(), rec.headers.clone()),
            Part::Destination => Write::Destination(rec.filename.clone()?, rec.dest.clone()?),
            Part::Progress => Write::Progress(ProgressUpdate {
                total: rec.total,
                downloaded: rec.downloaded,
                resume: rec.resume.clone(),
            }),
            Part::Meta => Write::Meta(rec.meta.clone()),
            Part::State => match (&rec.state, rec.completed_at) {
                (JobState::Completed, Some(at)) => Write::Completed(at),
                (state, _) => Write::State(state.clone()),
            },
            Part::Removal => Write::Removal,
        })
    }

    /// Starts to write what the database lacks. The answer comes as
    /// [`Internal::Tried`].
    pub(super) fn try_again(&mut self) {
        self.unsaved.due = None;
        let writes = (self.unsaved.parts.iter())
            .map(|((id, part), change)| (*id, *part, *change, self.write_of(*id, *part)))
            .collect();
        let (store, itx) = (self.store.clone(), self.itx.clone());
        self.unsaved.trying = Some(tokio::spawn(async move {
            let _ = itx.send(Internal::Tried(Tried::all(store, writes).await));
        }));
    }

    pub(super) async fn tried(&mut self, tried: Tried) {
        let settled = self.unsaved.tried(&tried);
        let left = self.unsaved.parts.len();
        match &tried.failed {
            Some(e) => warn!(left, "still couldn't save all downloads: {e}"),
            None => info!("the database has what it could not be told before"),
        }
        for (id, part) in settled {
            if part == Part::State {
                // It had to wait for this if the job is complete.
                self.drop_work(id).await;
            }
        }
    }

    /// Ends a try that is on its way. What it has not told of counts as
    /// unsaved, and after this it writes nothing more.
    pub(super) async fn stop_trying(&mut self) {
        if let Some(trying) = self.unsaved.trying.take() {
            trying.abort();
            // To the end: what it has asked the store for comes before
            // anything that is written from here on.
            let _ = trying.await;
        }
    }

    /// Deletes the rows whose removal failed before. Fails with the first of
    /// the errors if one of them is still there.
    pub(super) async fn save_removals(&mut self) -> Result<(), StoreError> {
        self.save_all(|part| part == Part::Removal).await
    }

    /// Writes once more what the database lacks. Fails with the first of the
    /// errors if some of it is still not there.
    pub(super) async fn save_the_rest(&mut self) -> Result<(), StoreError> {
        self.stop_trying().await;
        self.save_all(|_| true).await
    }

    async fn save_all(&mut self, fits: impl Fn(Part) -> bool) -> Result<(), StoreError> {
        let parts = self.unsaved.parts.keys().copied();
        let parts: Vec<_> = parts.filter(|(_, part)| fits(*part)).collect();
        let mut result = Ok(());
        for (id, part) in parts {
            let saved = self.save_now(id, part).await;
            let is_locked = saved.as_ref().is_err_and(StoreError::is_locked);
            result = result.and(saved);
            // The others would only wait for the same lock, each for as long.
            if is_locked {
                break;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A try that ended with `saved`.
    fn tried(saved: &[(JobId, Part, u64)], is_whole: bool) -> Tried {
        Tried {
            saved: saved.to_vec(),
            failed: (!is_whole).then(|| StoreError::Io("disk full".into())),
            is_locked: false,
        }
    }

    #[test]
    fn the_pause_grows_while_nothing_is_saved() {
        let id = JobId::new();
        let mut unsaved = Unsaved::new(FIRST_PAUSE);
        assert_eq!(unsaved.due(), None);
        unsaved.put_off(id, Part::Meta);
        unsaved.put_off(id, Part::State);
        assert!(unsaved.due().is_some());
        let mut pauses = vec![unsaved.pause().as_secs()];
        for _ in 0..8 {
            assert_eq!(unsaved.tried(&tried(&[], false)), []);
            pauses.push(unsaved.pause().as_secs());
        }
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60, 60]);

        let settled = unsaved.tried(&tried(&[(id, Part::Meta, 1)], false));
        assert_eq!(settled, [(id, Part::Meta)]);
        assert_eq!(unsaved.pause(), FIRST_PAUSE);
        assert!(unsaved.due().is_some());
        unsaved.tried(&tried(&[(id, Part::State, 2)], true));
        assert_eq!(unsaved.due(), None, "there is nothing left to save");
    }

    #[test]
    fn what_changed_while_it_was_written_is_still_unsaved() {
        let id = JobId::new();
        let mut unsaved = Unsaved::new(FIRST_PAUSE);
        unsaved.put_off(id, Part::State);
        unsaved.put_off(id, Part::State);
        assert_eq!(unsaved.tried(&tried(&[(id, Part::State, 1)], true)), []);
        assert!(unsaved.has(id, Part::State));
        assert!(unsaved.due().is_some());
        // Removed meanwhile.
        unsaved.forget(id);
        assert_eq!(unsaved.tried(&tried(&[(id, Part::State, 2)], true)), []);
        assert_eq!(unsaved.due(), None);
    }

    #[test]
    fn only_a_later_write_of_the_same_part_makes_up_for_a_failure() {
        let (id, other) = (JobId::new(), JobId::new());
        let failed = || Err(StoreError::Io("disk full".into()));
        let mut unsaved = Unsaved::new(FIRST_PAUSE);
        unsaved.note(id, Part::State, &failed());
        unsaved.note(id, Part::Progress, &failed());
        unsaved.note(other, Part::State, &failed());

        unsaved.note(id, Part::State, &Ok(()));
        assert!(!unsaved.has(id, Part::State));
        assert!(unsaved.has(id, Part::Progress));
        assert!(unsaved.has(other, Part::State));

        unsaved.forget(id);
        assert!(!unsaved.has(id, Part::Progress));
        assert!(unsaved.has(other, Part::State));
    }
}
