//! Writing jobs to the database, and what did not get there.
//!
//! A write can fail while the app runs, on a disk that has run full for
//! example. The job goes on: memory is what counts until the core stops. What
//! the database lacks is remembered, and a shutdown writes it once more.

use std::collections::BTreeSet;

use allmedia_store::{JobId, ProgressUpdate, StoreError};
use tracing::warn;

use super::Actor;

/// What is written about a job after it has been added, each with a call of
/// its own. In the order in which a shutdown writes them: a core killed in
/// the middle of it must not leave a state without the facts behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Part {
    Destination,
    Progress,
    Meta,
    State,
    /// The job is gone, and so must be its row.
    Removal,
}

/// The parts of jobs whose last write failed.
#[derive(Default)]
pub(super) struct Unsaved(BTreeSet<(JobId, Part)>);

impl Unsaved {
    pub(super) fn has(&self, id: JobId, part: Part) -> bool {
        self.0.contains(&(id, part))
    }

    /// Keeps how a write of `part` ended. A success makes up for every
    /// failure before it, because a part is always written whole.
    pub(super) fn note(&mut self, id: JobId, part: Part, result: &Result<(), StoreError>) {
        if result.is_ok() {
            self.0.remove(&(id, part));
        } else {
            self.0.insert((id, part));
        }
    }

    /// The row of a removed job has no parts left to save.
    pub(super) fn forget(&mut self, id: JobId) {
        self.0.retain(|(j, _)| *j != id);
    }
}

impl Actor {
    /// Writes one part of a job as it is in memory now. A failure is logged
    /// and made up for later: by the next write of the same part, or by a
    /// shutdown.
    pub(super) async fn save(&mut self, id: JobId, part: Part) {
        let _ = self.try_save(id, part).await;
    }

    async fn try_save(&mut self, id: JobId, part: Part) -> Result<(), StoreError> {
        let result = self.write(id, part).await;
        if let Err(e) = &result {
            warn!(%id, ?part, "couldn't save the download: {e}");
        }
        self.unsaved.note(id, part, &result);
        result
    }

    async fn write(&mut self, id: JobId, part: Part) -> Result<(), StoreError> {
        if part == Part::Removal {
            self.unsaved.forget(id);
            return self.store.delete_job(id).await;
        }
        let Some(rec) = self.jobs.get(&id).map(|e| &e.rec) else {
            return Ok(());
        };
        match part {
            Part::Destination => {
                let (Some(name), Some(dest)) = (rec.filename.clone(), rec.dest.clone()) else {
                    return Ok(());
                };
                self.store.set_destination(id, name, dest).await
            }
            Part::Progress => {
                let update = ProgressUpdate {
                    total: rec.total,
                    downloaded: rec.downloaded,
                    resume: rec.resume.clone(),
                };
                self.store.save_progress(vec![(id, update)]).await
            }
            Part::Meta => self.store.set_meta(id, rec.meta.clone()).await,
            // The store stamps a completed job with the time of the write.
            Part::State => self.store.set_state(id, rec.state.clone()).await,
            Part::Removal => Ok(()),
        }
    }

    /// Deletes the rows whose removal failed before. Fails with the first of
    /// the errors if one of them is still there.
    pub(super) async fn save_removals(&mut self) -> Result<(), StoreError> {
        let is_removal = |(_, part): &&(JobId, Part)| *part == Part::Removal;
        let removals: Vec<_> = self.unsaved.0.iter().filter(is_removal).copied().collect();
        let mut result = Ok(());
        for (id, part) in removals {
            let saved = self.try_save(id, part).await;
            result = result.and(saved);
        }
        result
    }

    /// Writes once more what the database lacks. Fails with the first of the
    /// errors if some of it is still not there.
    pub(super) async fn save_the_rest(&mut self) -> Result<(), StoreError> {
        let mut result = Ok(());
        for (id, part) in self.unsaved.0.clone() {
            let saved = self.try_save(id, part).await;
            result = result.and(saved);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_write_of_the_same_part_makes_up_for_a_failure() {
        let (id, other) = (JobId::new(), JobId::new());
        let failed = || Err(StoreError::Io("disk full".into()));
        let mut unsaved = Unsaved::default();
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
