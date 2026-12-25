//! The queue and the life of a run: starting queued jobs, and the messages a
//! job's task sends back until it has finished.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_engine::{SpeedMeter, sanitize_filename};
use allmedia_extract::Selector;
use allmedia_net::Url;
use allmedia_store::{JobId, JobState, ProgressUpdate};
use tracing::{info, warn};

use super::{Actor, Entry, Phase, Run, progress::resume_update, save::Part};
use crate::{
    Failure, FailureKind,
    choice::Offer,
    failure::CRASHED,
    media::{Facts, Plan, link_request},
    naming::{next_dest, unique_dest},
    saved::Saved,
    task::{Ended, Internal, JobTask, Lists},
};

impl Actor {
    /// Starts queued jobs, oldest first, while there are free slots.
    pub(super) async fn schedule(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        let mut running = self.jobs.values().filter(|e| e.run.is_some()).count();
        for id in self.order.clone() {
            if running >= self.max_active {
                break;
            }
            let ready = self.jobs.get(&id).is_some_and(|e| {
                e.run.is_none() && e.removing.is_none() && e.rec.state == JobState::Queued
            });
            if ready {
                self.start(id).await;
                // A job that could not even be started has failed and
                // holds no slot: the next one in line gets it now, not at
                // whatever happens next.
                if self.jobs.get(&id).is_some_and(|e| e.run.is_some()) {
                    running += 1;
                }
            }
        }
        // Told on the next progress tick.
        self.queue_moved = true;
    }

    async fn start(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get(&id) else {
            return;
        };
        let url = match Url::parse(&entry.rec.url) {
            Ok(u) => u,
            Err(e) => {
                // `add` checks every link, so this one was not saved by it.
                let failure = Failure::new(FailureKind::Internal, format!("invalid link: {e}"));
                self.fail(id, failure).await;
                return;
            }
        };
        let resume = entry.rec.resume.as_deref().and_then(|json| {
            Saved::read(json)
                .inspect_err(|e| {
                    warn!(%id, "couldn't read the saved progress; starting over: {e}");
                })
                .ok()
        });
        let selector = match self.selector_of(entry) {
            Ok(selector) => selector,
            Err(failure) => {
                self.fail(id, failure).await;
                return;
            }
        };
        let plan = Plan {
            selector,
            remembered: entry.meta.format.clone(),
            item: entry.meta.item.clone(),
        };
        let link = link_request(url, &entry.rec.headers);
        let job = JobTask {
            id,
            generation: self.next_generation,
            engine: self.engine.clone(),
            media: self.media.clone(),
            itx: self.itx.clone(),
            link,
            plan,
            // A job that has a file already is past the question.
            ask: entry.meta.ask && entry.rec.dest.is_none(),
            chosen: entry.meta.chosen && entry.rec.dest.is_none(),
            chose_items: entry.meta.items.is_some(),
            lists: match entry.meta.no_expand {
                _ if entry.rec.dest.is_some() => Lists::HasFile,
                true => Lists::Refuse,
                false => Lists::Expand,
            },
            connections: usize::from(entry.rec.connections.max(1)),
            resume,
        };
        self.next_generation += 1;

        let generation = job.generation;
        let task = job.spawn();
        if let Some(entry) = self.jobs.get_mut(&id) {
            entry.meter = SpeedMeter::new();
            entry.run = Some(Run {
                generation,
                task,
                phase: Phase::Probing,
                pause_requested: false,
            });
        }
        self.set_state(id, JobState::Probing).await;
    }

    /// The job's own selector, or the app's.
    pub(super) fn selector_of(&self, entry: &Entry) -> Result<Arc<Selector>, Failure> {
        match &entry.meta.selector {
            None => Ok(self.media.default_selector()),
            // It was checked when it was given; one from another version of
            // the app may not read here.
            Some(text) => Selector::parse(text)
                .map(Arc::new)
                .map_err(|e| Failure::new(FailureKind::Other, e.to_string())),
        }
    }

    // ---- messages from download tasks -------------------------------------

    pub(super) async fn internal(&mut self, msg: Internal) {
        match msg {
            Internal::Learned {
                id,
                generation,
                facts,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.learned(id, facts).await;
                }
            }
            Internal::Offered {
                id,
                generation,
                offer,
                list_len,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.offered(id, offer, list_len).await;
                }
            }
            Internal::List {
                id,
                generation,
                list,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.listed(id, *list).await;
                }
            }
            Internal::ChoiceGone {
                id,
                generation,
                failure,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.ask_again(id);
                    self.finished(id, Err(failure)).await;
                }
            }
            Internal::NeedDest {
                id,
                generation,
                total,
                names,
                reply,
            } => {
                let dest = self.assign_dest(id, generation, total, names).await;
                let _ = reply.send(dest);
            }
            Internal::DestTaken {
                id,
                generation,
                reply,
            } => {
                let dest = self.other_dest(id, generation).await;
                let _ = reply.send(dest);
            }
            Internal::Started {
                id,
                generation,
                control,
            } => {
                let stopping = self.shutdown.is_some();
                let Some(run) = self.run_mut(id, generation) else {
                    // Stale run: make sure it stops.
                    control.pause();
                    return;
                };
                // A pause or a shutdown that came while the engine was being
                // started had no control to signal yet.
                if run.pause_requested || stopping {
                    control.pause();
                }
                run.phase = Phase::Downloading(control);
            }
            Internal::Finished {
                id,
                generation,
                result,
            } => {
                if self.run_mut(id, generation).is_some() {
                    self.finished(id, result).await;
                }
            }
            Internal::Crashed { id, generation } => {
                let Some(run) = self.run_mut(id, generation) else {
                    return;
                };
                // The engine has a task of its own, which outlives the
                // job's: stop it, or it would go on writing the file of a
                // job that has failed.
                if let Phase::Downloading(control) = &run.phase {
                    control.pause();
                }
                let crashed = Failure::new(FailureKind::Internal, CRASHED);
                self.finished(id, Err(crashed)).await;
            }
        }
    }

    /// Keeps what a page told about a job and shows it to the UIs.
    async fn learned(&mut self, id: JobId, facts: Facts) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let before = entry.meta.clone();
        let meta = &mut entry.meta;
        meta.site = Some(facts.site);
        // A page that says less than it did last time takes nothing back.
        meta.title = facts.title.or(meta.title.take());
        meta.thumbnail = facts.thumbnail.or(meta.thumbnail.take());
        meta.duration_ms = facts.duration_ms.or(meta.duration_ms);
        // The first choice stays for the life of the job; the task was told
        // to take it again, so this is the same format.
        meta.format = facts.format.or(meta.format.take());
        if *meta != before {
            self.save_meta(id).await;
            self.announce(id);
        }
    }

    /// The run has ended with a choice for the user: the job waits, out of
    /// the queue, until [`Actor::choose`].
    async fn offered(&mut self, id: JobId, offer: Offer, list_len: Option<usize>) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.run = None;
        entry.offer = offer;
        entry.meta.list_len = list_len;
        entry.meta.awaiting_choice = true;
        // The mark first: a job that is saved as under way with the mark on
        // it loads as waiting.
        self.save_meta(id).await;
        self.set_state(id, JobState::Paused).await;
        self.schedule().await;
        self.check_shutdown().await;
    }

    /// What the user chose cannot be had, and nothing was downloaded yet:
    /// the next try asks again instead of failing the same way for ever.
    pub(super) fn ask_again(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.meta.ask = true;
        entry.meta.chosen = false;
        if entry.meta.items.take().is_some() {
            return;
        }
        if entry.meta.format.take().is_none() {
            // They chose with a selector, which is no suggestion any more.
            entry.meta.selector = None;
        }
    }

    async fn assign_dest(
        &mut self,
        id: JobId,
        generation: u64,
        total: Option<u64>,
        names: Vec<String>,
    ) -> Option<PathBuf> {
        if self.shutdown.is_some() {
            return None;
        }
        let entry = self.jobs.get(&id)?;
        let run = entry.run.as_ref().filter(|r| r.generation == generation)?;
        if !matches!(run.phase, Phase::Probing) {
            return None;
        }
        let rec = &entry.rec;

        let dest = match &rec.dest {
            // Resuming: keep the file we started.
            Some(dest) => dest.clone(),
            None => {
                let own = rec.filename.clone();
                let name = own
                    .into_iter()
                    .chain(names)
                    .map(|n| sanitize_filename(&n))
                    .find(|n| !n.is_empty())
                    .unwrap_or_else(|| "download".into());
                unique_dest(&rec.dir, &name, &self.dests_of_others(id))
            }
        };
        let name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        if let Some(parent) = dest.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            let reason = format!("couldn't create {}: {e}", parent.display());
            if let Some(entry) = self.jobs.get_mut(&id) {
                entry.run = None;
            }
            self.fail(id, Failure::new(FailureKind::Disk, reason)).await;
            self.schedule().await;
            return None;
        }

        let entry = self.jobs.get_mut(&id)?;
        entry.rec.filename = Some(name);
        entry.rec.dest = Some(dest.clone());
        if total.is_some() {
            entry.rec.total = total;
        }
        if let Some(run) = &mut entry.run {
            run.phase = Phase::Starting;
        }
        self.save(id, Part::Destination).await;
        self.set_state(id, JobState::Downloading).await;
        Some(dest)
    }

    /// Another place for a file whose own was taken while it was downloaded.
    /// `None` for a job that is to stop anyway.
    async fn other_dest(&mut self, id: JobId, generation: u64) -> Option<PathBuf> {
        if self.shutdown.is_some() {
            return None;
        }
        self.run_mut(id, generation)?;
        let entry = self.jobs.get(&id).filter(|e| e.removing.is_none())?;
        let old = entry.rec.dest.as_deref()?;
        let dest = next_dest(old, &self.dests_of_others(id));
        self.moved(id, dest.clone()).await;
        Some(dest)
    }

    /// The places of all jobs but this one.
    fn dests_of_others(&self, id: JobId) -> Vec<&Path> {
        self.jobs
            .values()
            .filter(|e| e.rec.id != id)
            .filter_map(|e| e.rec.dest.as_deref())
            .collect()
    }

    /// The job's file is, or will be, at `dest` and not where it was to be.
    async fn moved(&mut self, id: JobId, dest: PathBuf) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let name = dest.file_name().map(|n| n.to_string_lossy().into_owned());
        entry.rec.filename = name.or(entry.rec.filename.take());
        entry.rec.dest = Some(dest);
        self.save(id, Part::Destination).await;
        self.announce(id);
    }

    pub(super) async fn finished(&mut self, id: JobId, result: Result<Ended, Failure>) {
        if let Ok(Ended::Completed { path, .. }) = &result
            && let Some(entry) = self.jobs.get(&id)
            && entry.rec.dest.as_ref() != Some(path)
        {
            self.moved(id, path.clone()).await;
        }
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let Some(run) = entry.run.take() else {
            return;
        };

        if let Some(delete_files) = entry.removing {
            // The file may have been finished before the pause that the
            // removal sent could stop it.
            let completed = matches!(result, Ok(Ended::Completed { .. }));
            self.purge(id, delete_files, completed).await;
        } else {
            // The run may have found the size since the last save.
            let total = match &run.phase {
                Phase::Downloading(control) => control.progress().total,
                Phase::Probing | Phase::Starting => None,
            }
            .or(entry.rec.total);
            // `None` leaves the saved progress as it is.
            let (update, end) = match result {
                Ok(Ended::Completed { bytes, .. }) => {
                    // Kept for as long as there is a work folder: see
                    // `drop_work`.
                    let parts = match &run.phase {
                        Phase::Downloading(control) => control.saved(),
                        Phase::Probing | Phase::Starting => None,
                    }
                    .filter(|saved| matches!(saved, Saved::Parts(_)));
                    let update = ProgressUpdate {
                        total: Some(bytes),
                        downloaded: bytes,
                        resume: parts.and_then(|saved| saved.to_json()),
                    };
                    (Some(update), Ok(JobState::Completed))
                }
                Ok(Ended::Paused(saved)) => {
                    // Stopped by a shutdown, or by a pause the user has
                    // taken back since: it goes on when it can.
                    let next = if run.pause_requested {
                        JobState::Paused
                    } else {
                        JobState::Queued
                    };
                    (Some(resume_update(total, saved.as_ref())), Ok(next))
                }
                Err(e) => {
                    info!(%id, kind = ?e.kind, "download failed: {e}");
                    let update = match &run.phase {
                        // The engine has no state when it could not even
                        // open the partial file (a disk that is read-only
                        // for the moment): as below. If it did write one
                        // without ranges, the lengths tell it so next time.
                        Phase::Downloading(control) => control
                            .saved()
                            .map(|saved| resume_update(total, Some(&saved))),
                        // The run failed before the engine started (the
                        // link, the site or the network): the partial file
                        // was not touched, so what an earlier run saved
                        // still describes it. Erasing it here would make
                        // the next attempt start from zero.
                        Phase::Probing | Phase::Starting => None,
                    };
                    (update, Err(e))
                }
            };
            if let Some(update) = update {
                entry.rec.total = update.total;
                entry.rec.downloaded = update.downloaded;
                entry.rec.resume = update.resume;
                self.save(id, Part::Progress).await;
            }
            match end {
                Ok(state) => self.set_state(id, state).await,
                Err(failure) => self.fail(id, failure).await,
            }
        }

        self.schedule().await;
        self.check_shutdown().await;
    }
}
