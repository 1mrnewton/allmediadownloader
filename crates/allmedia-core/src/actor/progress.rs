//! Progress of running downloads: the batched event for UIs and the periodic
//! save to the database.

use std::time::Instant;

use allmedia_store::{JobId, JobState, ProgressUpdate};
use tracing::warn;

use super::{Actor, Phase, Run, save::Part};
use crate::{CoreEvent, JobProgress, ranges::share, saved::Saved};

impl Actor {
    pub(super) fn emit_progress(&mut self) {
        let now = Instant::now();
        let mut batch = Vec::new();
        for id in &self.order {
            let Some(entry) = self.jobs.get_mut(id) else {
                continue;
            };
            if entry.removing.is_some() || !entry.is_told {
                continue;
            }
            let Some(Run {
                phase: Phase::Downloading(control),
                ..
            }) = &mut entry.run
            else {
                continue;
            };
            let (p, ranges) = control.watch();
            let speed = entry.meter.sample(now, p.downloaded);
            batch.push(JobProgress {
                id: *id,
                downloaded: p.downloaded,
                total: p.total,
                speed,
                connections: p.connections,
                eta_secs: entry.meter.eta_secs(&p),
                ranges,
            });
        }
        if !batch.is_empty() {
            self.emit(CoreEvent::Progress(batch));
        }
    }

    /// Shows the downloads that have everything and are being put together as
    /// [`JobState::Finalizing`].
    pub(super) async fn note_finishing(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let is_finishing = |id: &JobId| {
            let entry = self.jobs.get(id)?;
            let run = entry.run.as_ref().filter(|run| !run.pause_requested)?;
            let Phase::Downloading(control) = &run.phase else {
                return None;
            };
            (entry.removing.is_none()
                && entry.rec.state == JobState::Downloading
                && control.is_finishing())
            .then_some(*id)
        };
        let finishing: Vec<JobId> = self.order.iter().filter_map(is_finishing).collect();
        if finishing.is_empty() {
            return;
        }
        // With the final numbers, and with a record that knows that
        // everything is there: a crash from here on costs only the finish.
        self.save_progress().await;
        for id in finishing {
            self.set_state(id, JobState::Finalizing).await;
        }
    }

    /// Writes running downloads' progress to the database so a crash loses
    /// at most one save interval. A failure is made up for by the next save.
    pub(super) async fn save_progress(&mut self) {
        let mut updates = Vec::new();
        for entry in self.jobs.values_mut() {
            let Some(Run {
                phase: Phase::Downloading(control),
                ..
            }) = &entry.run
            else {
                continue;
            };
            let saved = control.saved();
            let progress = control.progress();
            // Nothing is told yet. Or the server knows no ranges any more and
            // the file is written anew: then what an earlier run saved about
            // it is no longer true, and would make it look like another's.
            if saved.is_none() && (progress.downloaded == 0 || entry.rec.resume.is_none()) {
                continue;
            }
            let total = progress.total.or(entry.rec.total);
            let update = resume_update(total, saved.as_ref());
            entry.rec.total = update.total;
            entry.rec.downloaded = update.downloaded;
            entry.rec.resume.clone_from(&update.resume);
            share(&mut entry.ranges, saved.and_then(|saved| saved.ranges()));
            updates.push((entry.rec.id, update));
        }
        if updates.is_empty() {
            return;
        }
        let ids: Vec<_> = updates.iter().map(|(id, _)| *id).collect();
        let result = self.store.save_progress(updates).await;
        if let Err(e) = &result {
            warn!("couldn't save progress: {e}");
        }
        for id in ids {
            self.unsaved.note(id, Part::Progress, &result);
        }
    }
}

/// What to save for a job whose download stopped with `saved`. `total` is
/// its size where `saved` does not say.
pub(super) fn resume_update(total: Option<u64>, saved: Option<&Saved>) -> ProgressUpdate {
    match saved {
        Some(saved) => ProgressUpdate {
            total: saved.total().or(total),
            downloaded: saved.downloaded(),
            resume: saved.to_json(),
        },
        // No ranges: the next attempt starts from zero.
        None => ProgressUpdate {
            total,
            downloaded: 0,
            resume: None,
        },
    }
}
