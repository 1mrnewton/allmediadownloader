//! Progress of running downloads: the batched event for UIs and the periodic
//! save to the database.

use std::time::Instant;

use allmedia_engine::ResumeState;
use allmedia_store::ProgressUpdate;
use tracing::warn;

use super::{Actor, Phase, Run, save::Part};
use crate::{CoreEvent, JobProgress};

impl Actor {
    pub(super) fn emit_progress(&mut self) {
        let now = Instant::now();
        let mut batch = Vec::new();
        for id in &self.order {
            let Some(entry) = self.jobs.get_mut(id) else {
                continue;
            };
            if entry.removing.is_some() {
                continue;
            }
            let Some(Run {
                phase: Phase::Downloading(control),
                ..
            }) = &entry.run
            else {
                continue;
            };
            let p = control.progress();
            let speed = entry.meter.sample(now, p.downloaded);
            batch.push(JobProgress {
                id: *id,
                downloaded: p.downloaded,
                total: p.total,
                speed,
                connections: p.connections,
                eta_secs: entry.meter.eta_secs(&p),
            });
        }
        if !batch.is_empty() {
            self.emit(CoreEvent::Progress(batch));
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
            let Some(state) = control.resume_state() else {
                continue;
            };
            let update = resume_update(Some(state.total), Some(&state));
            entry.rec.total = update.total;
            entry.rec.downloaded = update.downloaded;
            entry.rec.resume.clone_from(&update.resume);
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

/// What to save for a job whose download stopped with `state`.
pub(super) fn resume_update(total: Option<u64>, state: Option<&ResumeState>) -> ProgressUpdate {
    match state {
        Some(s) => ProgressUpdate {
            total: Some(s.total),
            downloaded: s.downloaded(),
            resume: serde_json::to_string(s).ok(),
        },
        // No ranges: the next attempt starts from zero.
        None => ProgressUpdate {
            total,
            downloaded: 0,
            resume: None,
        },
    }
}
