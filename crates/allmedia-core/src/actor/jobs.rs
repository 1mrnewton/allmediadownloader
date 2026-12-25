//! What the user does to one job: add, pause, resume, remove.

use std::path::Path;

use allmedia_engine::sanitize_filename;
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord, JobState};
use tracing::warn;

use super::{Actor, Entry, Phase};
use crate::{
    AddRequest, Choice, CoreError, CoreEvent,
    choice::Offer,
    media::{parse_selector, pick, pick_ids},
    meta::JobMeta,
    naming::part_path,
};

/// The answer to a question about the choice of a job that has none open.
pub(super) const NOT_WAITING: CoreError =
    CoreError::NotAllowed("this download isn't waiting for a choice");

impl Actor {
    pub(super) async fn add(&mut self, req: AddRequest) -> Result<JobId, CoreError> {
        let url = parse_link(&req.url)?;
        let mut meta = JobMeta::default();
        if let Some(selector) = req.format.as_deref().map(str::trim)
            && !selector.is_empty()
        {
            parse_selector(selector)?;
            meta.selector = Some(selector.to_owned());
        }
        meta.ask = req.ask;
        let mut rec = JobRecord::new(
            url.as_str(),
            req.dir.unwrap_or_else(|| self.config.download_dir.clone()),
        );
        rec.headers = req.headers;
        rec.filename = req
            .filename
            .map(|f| sanitize_filename(&f))
            .filter(|f| !f.is_empty());
        rec.connections = u16::try_from(self.config.connections).unwrap_or(u16::MAX);
        if req.paused {
            rec.state = JobState::Paused;
        }
        rec.meta = meta.to_json();
        self.store.insert_job(rec.clone()).await?;

        let id = rec.id;
        self.order.push(id);
        self.jobs.insert(id, Entry::new(rec, meta));
        if let Some(v) = self.view_to_send(id) {
            self.emit(CoreEvent::Added(v));
        }
        self.schedule().await;
        Ok(id)
    }

    /// Pausing a job that is still probing frees its queue slot. The caller
    /// calls `schedule()` when it is done, not this function: `pause_all`
    /// would otherwise start the next queued job only to pause it.
    pub(super) async fn pause(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if !entry.rec.state.can_pause() {
            return Err(CoreError::NotAllowed("this download can't be paused now"));
        }
        match &mut entry.run {
            None => self.set_state(id, JobState::Paused).await,
            Some(run) => match &run.phase {
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                    self.set_state(id, JobState::Paused).await;
                }
                // The task reports `Finished` once the engine has stopped and
                // flushed; the state changes then.
                Phase::Starting => run.pause_requested = true,
                Phase::Downloading(control) => {
                    run.pause_requested = true;
                    control.pause();
                }
            },
        }
        Ok(())
    }

    pub(super) async fn resume(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if let Some(run) = entry.run.as_mut().filter(|r| r.pause_requested) {
            // The pause has not come through yet. The download may be past
            // the point where it can be called off, so it stops and then
            // goes back in the queue (see `finished`).
            run.pause_requested = false;
            return Ok(());
        }
        if entry.awaits_choice() {
            return Err(CoreError::NotAllowed(
                "choose a quality for this download first",
            ));
        }
        if !entry.rec.state.can_resume() || entry.run.is_some() {
            return Err(CoreError::NotAllowed("this download isn't paused"));
        }
        // A new try: the last failure is history.
        entry.meta.failure = None;
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        Ok(())
    }

    /// Takes the user's choice for a job that waits for it and puts the job
    /// in the queue. What cannot be downloaded is refused where that is
    /// known already, and the job goes on waiting.
    pub(super) async fn choose(&mut self, id: JobId, choice: Choice) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if !entry.awaits_choice() {
            return Err(NOT_WAITING);
        }
        let offered = entry.offer.last_seen();
        match choice {
            Choice::Selector(text) => {
                let selector = parse_selector(text.trim())?;
                if let Some(info) = offered {
                    pick(&info, &selector).map_err(CoreError::Failed)?;
                }
                entry.meta.selector = Some(text.trim().to_owned());
            }
            Choice::Formats(ids) => {
                entry.meta.format = Some(pick_ids(offered.as_deref(), ids)?);
            }
        }
        entry.meta.ask = false;
        entry.meta.awaiting_choice = false;
        entry.offer = Offer::default();
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        Ok(())
    }

    pub(super) async fn remove(&mut self, id: JobId, delete_files: bool) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        match &mut entry.run {
            None => {}
            Some(run) => match &run.phase {
                Phase::Probing => {
                    run.task.abort();
                    entry.run = None;
                }
                Phase::Starting | Phase::Downloading(_) => {
                    // Let the engine stop and close its files first; the rest
                    // happens in `finished`.
                    if let Phase::Downloading(control) = &run.phase {
                        control.pause();
                    }
                    run.pause_requested = true;
                    entry.removing = Some(delete_files);
                    self.emit(CoreEvent::Removed(id));
                    return Ok(());
                }
            },
        }
        self.emit(CoreEvent::Removed(id));
        self.purge(id, delete_files, false).await;
        Ok(())
    }

    /// Deletes a stopped job from memory, disk and the database.
    ///
    /// `just_completed`: the run that ended a moment ago finished the file.
    /// The saved state doesn't say so, because a job that is being removed
    /// gets no further state.
    pub(super) async fn purge(&mut self, id: JobId, delete_files: bool, just_completed: bool) {
        let Some(entry) = self.jobs.remove(&id) else {
            return;
        };
        self.order.retain(|j| *j != id);
        if let Some(dest) = &entry.rec.dest {
            // Partial data is useless without its record, so it always goes.
            remove_file_quietly(&part_path(dest));
            let file_exists = just_completed || entry.rec.state == JobState::Completed;
            if delete_files && file_exists {
                remove_file_quietly(dest);
            }
        }
        if let Err(e) = self.store.delete_job(id).await {
            warn!(%id, "couldn't delete job from database: {e}");
            self.last_writes.failed(&e);
        }
    }
}

/// A link the core can work with.
pub(super) fn parse_link(text: &str) -> Result<Url, CoreError> {
    let url = Url::parse(text.trim()).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(CoreError::InvalidUrl(format!(
            "{} links aren't supported yet",
            url.scheme()
        )));
    }
    Ok(url)
}

fn remove_file_quietly(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!("couldn't delete {}: {e}", path.display()),
    }
}
