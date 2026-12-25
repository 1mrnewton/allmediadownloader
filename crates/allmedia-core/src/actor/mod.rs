//! The core's single owner of state. Commands from UIs, results from download
//! tasks and timers all arrive here in order, so job state needs no locks.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_engine::{
    DownloadControl, DownloadRequest, Engine, Outcome, ProbeInfo, ResumeState, Source,
    SourceRequest, SpeedMeter, UrlSource, sanitize_filename,
};
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Registry, Selection, Selector,
    types::{FileInfo, Format, MediaInfo, Protocol},
};
use allmedia_net::{Net, Url};
use allmedia_store::{JobId, JobRecord, JobState, ProgressUpdate, Store};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};
use tracing::{debug, info, warn};

use crate::{
    AddRequest, Command, CoreConfig, CoreError, CoreEvent, JobProgress, JobView, Settings,
    naming::{name_from_url, part_path, unique_dest},
};

const SETTING_SPEED_LIMIT: &str = "speed_limit";
const SETTING_MAX_ACTIVE: &str = "max_active";

/// How long shutdown waits for downloads to flush before giving up.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Messages from download tasks back to the actor.
enum Internal {
    /// The probe finished; the actor decides where the file goes (it knows
    /// every other job's destination). `None` means "stop quietly".
    NeedDest {
        id: JobId,
        generation: u64,
        probe: ProbeInfo,
        /// Filename from the media's title, when the link was a page.
        name: Option<String>,
        reply: oneshot::Sender<Option<PathBuf>>,
    },
    Started {
        id: JobId,
        generation: u64,
        control: DownloadControl,
    },
    Finished {
        id: JobId,
        generation: u64,
        /// The error is already a message for the user.
        result: Result<Outcome, String>,
    },
}

struct Entry {
    rec: JobRecord,
    run: Option<Run>,
    meter: SpeedMeter,
    /// The user removed this job while it was downloading; the removal
    /// completes once the download has stopped. `true` = delete files too.
    /// Such jobs are already gone as far as UIs know.
    removing: Option<bool>,
}

/// A job that currently has a task.
struct Run {
    /// Distinguishes this run from earlier ones of the same job, so a late
    /// message from a cancelled run can't touch the new one.
    generation: u64,
    task: JoinHandle<()>,
    phase: Phase,
    pause_requested: bool,
}

enum Phase {
    /// Finding the media and probing; nothing written yet, so the task can
    /// simply be aborted.
    Probing,
    /// Destination handed out; the engine is about to start.
    Starting,
    Downloading(DownloadControl),
}

pub(crate) struct Actor {
    config: CoreConfig,
    store: Store,
    engine: Engine,
    media: Media,
    events: broadcast::Sender<CoreEvent>,
    order: Vec<JobId>,
    jobs: HashMap<JobId, Entry>,
    max_active: usize,
    next_generation: u64,
    itx: mpsc::UnboundedSender<Internal>,
    irx: mpsc::UnboundedReceiver<Internal>,
    /// Waiting shutdown callers and the time we stop waiting for downloads.
    shutdown: Option<(Vec<oneshot::Sender<()>>, Instant)>,
    done: bool,
}

impl Actor {
    pub(crate) async fn load(
        config: CoreConfig,
        events: broadcast::Sender<CoreEvent>,
    ) -> Result<Self, CoreError> {
        let store = match &config.database {
            Some(path) => Store::open(path)?,
            None => Store::in_memory()?,
        };
        let net = Net::new(&config.net)?;
        let media = Media {
            cx: ExtractCx::new(net.clone()),
            registry: config.extractors.clone(),
            selector: Arc::new(
                Selector::parse(&config.format)
                    .map_err(|e| CoreError::InvalidFormat(e.to_string()))?,
            ),
        };
        let engine = Engine::new(net);

        let speed_limit = parse_setting(store.setting(SETTING_SPEED_LIMIT).await?).unwrap_or(0);
        engine.global_limit().set_rate(speed_limit);
        let max_active = parse_setting(store.setting(SETTING_MAX_ACTIVE).await?)
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
            .unwrap_or(config.max_active)
            .max(1);

        let mut order = Vec::new();
        let mut jobs = HashMap::new();
        for mut rec in store.list_jobs().await? {
            // Anything that was in flight when the app stopped goes back in
            // the queue (or is paused, if the user turned that off).
            let was_running = matches!(
                rec.state,
                JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing
            );
            if was_running {
                let next = if config.resume_on_start {
                    JobState::Queued
                } else {
                    JobState::Paused
                };
                if rec.state != next {
                    store.set_state(rec.id, next.clone()).await?;
                    rec.state = next;
                }
            }
            order.push(rec.id);
            jobs.insert(
                rec.id,
                Entry {
                    rec,
                    run: None,
                    meter: SpeedMeter::new(),
                    removing: None,
                },
            );
        }
        info!(jobs = order.len(), "core loaded");

        let (itx, irx) = mpsc::unbounded_channel();
        Ok(Self {
            config,
            store,
            engine,
            media,
            events,
            order,
            jobs,
            max_active,
            next_generation: 0,
            itx,
            irx,
            shutdown: None,
            done: false,
        })
    }

    pub(crate) async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let mut progress = interval(self.config.progress_interval);
        progress.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut save = interval(self.config.save_interval);
        save.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut commands_open = true;

        self.schedule().await;
        while !self.done {
            let deadline = self.shutdown.as_ref().map(|(_, d)| *d);
            tokio::select! {
                cmd = commands.recv(), if commands_open => match cmd {
                    Some(cmd) => self.command(cmd).await,
                    None => {
                        // Every handle was dropped without calling shutdown.
                        commands_open = false;
                        self.begin_shutdown(None).await;
                    }
                },
                Some(msg) = self.irx.recv() => self.internal(msg).await,
                _ = progress.tick() => self.emit_progress(),
                _ = save.tick() => self.save_progress().await,
                () = sleep_until(deadline), if deadline.is_some() => {
                    warn!("shutdown: downloads didn't stop in time; saving what we have");
                    self.save_progress().await;
                    self.finish_shutdown();
                }
            }
        }
        info!("core stopped");
    }

    // ---- commands ----------------------------------------------------------

    async fn command(&mut self, cmd: Command) {
        if self.shutdown.is_some() {
            // Only more shutdown calls make sense now.
            match cmd {
                Command::Shutdown(reply) => self.begin_shutdown(Some(reply)).await,
                Command::List(reply) => {
                    let _ = reply.send(self.views());
                }
                _ => debug!("command ignored during shutdown"),
            }
            return;
        }
        match cmd {
            Command::Add(req, reply) => {
                let _ = reply.send(self.add(req).await);
            }
            Command::Pause(id, reply) => {
                let _ = reply.send(self.pause(id).await);
            }
            Command::Resume(id, reply) => {
                let r = self.resume(id).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::Remove {
                id,
                delete_files,
                reply,
            } => {
                let r = self.remove(id, delete_files).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::List(reply) => {
                let _ = reply.send(self.views());
            }
            Command::Settings(reply) => {
                let _ = reply.send(self.settings());
            }
            Command::SetSpeedLimit(bps, reply) => {
                self.engine.global_limit().set_rate(bps);
                let r = self
                    .store
                    .set_setting(SETTING_SPEED_LIMIT, &bps.to_string())
                    .await
                    .map_err(CoreError::from);
                self.emit(CoreEvent::Settings(self.settings()));
                let _ = reply.send(r);
            }
            Command::SetMaxActive(n, reply) => {
                self.max_active = n.max(1);
                let r = self
                    .store
                    .set_setting(SETTING_MAX_ACTIVE, &self.max_active.to_string())
                    .await
                    .map_err(CoreError::from);
                self.emit(CoreEvent::Settings(self.settings()));
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::PauseAll(reply) => {
                for id in self.order.clone() {
                    if self.jobs.get(&id).is_some_and(|e| e.rec.state.can_pause()) {
                        let _ = self.pause(id).await;
                    }
                }
                let _ = reply.send(());
            }
            Command::ResumeAll(reply) => {
                for id in self.order.clone() {
                    if self
                        .jobs
                        .get(&id)
                        .is_some_and(|e| e.rec.state == JobState::Paused)
                    {
                        let _ = self.resume(id).await;
                    }
                }
                self.schedule().await;
                let _ = reply.send(());
            }
            Command::Shutdown(reply) => self.begin_shutdown(Some(reply)).await,
        }
    }

    async fn add(&mut self, req: AddRequest) -> Result<JobId, CoreError> {
        let url = Url::parse(req.url.trim()).map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(CoreError::InvalidUrl(format!(
                "{} links aren't supported yet",
                url.scheme()
            )));
        }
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
        self.store.insert_job(rec.clone()).await?;

        let id = rec.id;
        self.emit(CoreEvent::Added(view(&rec)));
        self.order.push(id);
        self.jobs.insert(
            id,
            Entry {
                rec,
                run: None,
                meter: SpeedMeter::new(),
                removing: None,
            },
        );
        self.schedule().await;
        Ok(id)
    }

    async fn pause(&mut self, id: JobId) -> Result<(), CoreError> {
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
                    self.schedule().await;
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

    async fn resume(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if !entry.rec.state.can_resume() || entry.run.is_some() {
            return Err(CoreError::NotAllowed("this download isn't paused"));
        }
        self.set_state(id, JobState::Queued).await;
        Ok(())
    }

    async fn remove(&mut self, id: JobId, delete_files: bool) -> Result<(), CoreError> {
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
        self.purge(id, delete_files).await;
        Ok(())
    }

    /// Deletes a stopped job from memory, disk and the database.
    async fn purge(&mut self, id: JobId, delete_files: bool) {
        let Some(entry) = self.jobs.remove(&id) else {
            return;
        };
        self.order.retain(|j| *j != id);
        if let Some(dest) = &entry.rec.dest {
            // Partial data is useless without its record, so it always goes.
            remove_file_quietly(&part_path(dest));
            if delete_files && entry.rec.state == JobState::Completed {
                remove_file_quietly(dest);
            }
        }
        if let Err(e) = self.store.delete_job(id).await {
            warn!(%id, "couldn't delete job from database: {e}");
        }
    }

    // ---- scheduling --------------------------------------------------------

    /// Starts queued jobs, oldest first, while there are free slots.
    async fn schedule(&mut self) {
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
                running += 1;
            }
        }
    }

    async fn start(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get(&id) else {
            return;
        };
        let url = match Url::parse(&entry.rec.url) {
            Ok(u) => u,
            Err(e) => {
                self.set_state(id, failed(format!("invalid link: {e}")))
                    .await;
                return;
            }
        };
        let resume = entry
            .rec
            .resume
            .as_deref()
            .and_then(|json| serde_json::from_str::<ResumeState>(json).ok());
        let mut link = SourceRequest::new(url);
        link.headers = entry.rec.headers.clone();
        let job = JobTask {
            id,
            generation: self.next_generation,
            engine: self.engine.clone(),
            media: self.media.clone(),
            itx: self.itx.clone(),
            link,
            connections: usize::from(entry.rec.connections.max(1)),
            resume,
        };
        self.next_generation += 1;

        let generation = job.generation;
        let task = tokio::spawn(job.run());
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

    // ---- messages from download tasks -------------------------------------

    async fn internal(&mut self, msg: Internal) {
        match msg {
            Internal::NeedDest {
                id,
                generation,
                probe,
                name,
                reply,
            } => {
                let dest = self.assign_dest(id, generation, &probe, name).await;
                let _ = reply.send(dest);
            }
            Internal::Started {
                id,
                generation,
                control,
            } => {
                let Some(run) = self.run_mut(id, generation) else {
                    // Stale run: make sure it stops.
                    control.pause();
                    return;
                };
                if run.pause_requested {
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
        }
    }

    async fn assign_dest(
        &mut self,
        id: JobId,
        generation: u64,
        probe: &ProbeInfo,
        media_name: Option<String>,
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
                let name = [
                    rec.filename.clone(),
                    media_name,
                    Some(probe.filename.clone()),
                ]
                .into_iter()
                .flatten()
                .map(|n| sanitize_filename(&n))
                .find(|n| !n.is_empty())
                .unwrap_or_else(|| "download".into());
                let taken: Vec<&Path> = self
                    .jobs
                    .values()
                    .filter(|e| e.rec.id != id)
                    .filter_map(|e| e.rec.dest.as_deref())
                    .collect();
                unique_dest(&rec.dir, &name, &taken)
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
            self.set_state(id, failed(reason)).await;
            self.schedule().await;
            return None;
        }

        if let Err(e) = self
            .store
            .set_destination(id, name.clone(), dest.clone())
            .await
        {
            warn!(%id, "couldn't save destination: {e}");
        }
        let entry = self.jobs.get_mut(&id)?;
        entry.rec.filename = Some(name);
        entry.rec.dest = Some(dest.clone());
        if probe.total.is_some() {
            entry.rec.total = probe.total;
        }
        if let Some(run) = &mut entry.run {
            run.phase = Phase::Starting;
        }
        self.set_state(id, JobState::Downloading).await;
        Some(dest)
    }

    async fn finished(&mut self, id: JobId, result: Result<Outcome, String>) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let Some(run) = entry.run.take() else {
            return;
        };
        let last_resume = match &run.phase {
            Phase::Downloading(control) => control.resume_state(),
            _ => None,
        };

        if let Some(delete_files) = entry.removing {
            self.purge(id, delete_files).await;
        } else {
            let (update, state) = match result {
                Ok(Outcome::Completed { bytes, .. }) => (
                    ProgressUpdate {
                        total: Some(bytes),
                        downloaded: bytes,
                        resume: None,
                    },
                    JobState::Completed,
                ),
                Ok(Outcome::Paused(state)) => {
                    // Paused by shutdown: pick it up again on next start.
                    let next = if self.shutdown.is_some() && !run.pause_requested {
                        JobState::Queued
                    } else {
                        JobState::Paused
                    };
                    (resume_update(entry.rec.total, state.as_ref()), next)
                }
                Err(e) => {
                    info!(%id, "download failed: {e}");
                    (
                        resume_update(entry.rec.total, last_resume.as_ref()),
                        failed(e),
                    )
                }
            };
            entry.rec.total = update.total;
            entry.rec.downloaded = update.downloaded;
            entry.rec.resume.clone_from(&update.resume);
            if let Err(e) = self.store.save_progress(vec![(id, update)]).await {
                warn!(%id, "couldn't save progress: {e}");
            }
            self.set_state(id, state).await;
        }

        self.schedule().await;
        self.check_shutdown();
    }

    // ---- progress -----------------------------------------------------------

    fn emit_progress(&mut self) {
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
    /// at most one save interval.
    async fn save_progress(&mut self) {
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
        if let Err(e) = self.store.save_progress(updates).await {
            warn!("couldn't save progress: {e}");
        }
    }

    // ---- shutdown -----------------------------------------------------------

    async fn begin_shutdown(&mut self, reply: Option<oneshot::Sender<()>>) {
        match &mut self.shutdown {
            Some((replies, _)) => replies.extend(reply),
            None => {
                info!("core shutting down");
                self.shutdown =
                    Some((reply.into_iter().collect(), Instant::now() + SHUTDOWN_GRACE));
                for entry in self.jobs.values_mut() {
                    let Some(run) = &mut entry.run else {
                        continue;
                    };
                    match &run.phase {
                        // Its saved state is "probing", which loads as queued.
                        Phase::Probing => {
                            run.task.abort();
                            entry.run = None;
                        }
                        Phase::Starting => {}
                        Phase::Downloading(control) => control.pause(),
                    }
                }
            }
        }
        self.save_progress().await;
        self.check_shutdown();
    }

    fn check_shutdown(&mut self) {
        if self.shutdown.is_some() && self.jobs.values().all(|e| e.run.is_none()) {
            self.finish_shutdown();
        }
    }

    fn finish_shutdown(&mut self) {
        if let Some((replies, _)) = self.shutdown.take() {
            for r in replies {
                let _ = r.send(());
            }
        }
        for entry in self.jobs.values() {
            if let Some(run) = &entry.run {
                run.task.abort();
            }
        }
        self.done = true;
    }

    // ---- helpers ------------------------------------------------------------

    fn emit(&self, event: CoreEvent) {
        // No receivers is fine.
        let _ = self.events.send(event);
    }

    fn settings(&self) -> Settings {
        Settings {
            speed_limit: self.engine.global_limit().rate(),
            max_active: self.max_active,
        }
    }

    fn views(&self) -> Vec<JobView> {
        self.order
            .iter()
            .filter_map(|id| self.jobs.get(id))
            .filter(|e| e.removing.is_none())
            .map(|e| view(&e.rec))
            .collect()
    }

    /// A job the user can see (not one being removed).
    fn visible_mut(&mut self, id: JobId) -> Result<&mut Entry, CoreError> {
        self.jobs
            .get_mut(&id)
            .filter(|e| e.removing.is_none())
            .ok_or(CoreError::NoSuchJob(id))
    }

    fn run_mut(&mut self, id: JobId, generation: u64) -> Option<&mut Run> {
        self.jobs
            .get_mut(&id)?
            .run
            .as_mut()
            .filter(|r| r.generation == generation)
    }

    async fn set_state(&mut self, id: JobId, state: JobState) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        if entry.rec.state == state {
            return;
        }
        entry.rec.state = state.clone();
        let hidden = entry.removing.is_some();
        let v = view(&entry.rec);
        if let Err(e) = self.store.set_state(id, state).await {
            warn!(%id, "couldn't save state: {e}");
        }
        if !hidden {
            self.emit(CoreEvent::Changed(v));
        }
    }
}

/// What the core needs to find media behind links. Cheap to clone.
#[derive(Clone)]
struct Media {
    cx: ExtractCx,
    registry: Registry,
    selector: Arc<Selector>,
}

impl Media {
    /// What to download for `link`: the chosen format of the media on the
    /// page, or the link itself if it's an ordinary file. Also returns a
    /// filename from the media's title.
    async fn resolve(
        &self,
        link: SourceRequest,
    ) -> Result<(SourceRequest, Option<String>), String> {
        match self.registry.extract(&self.cx, &link.url).await {
            Ok(Extraction::Media(info)) => self.pick(&info),
            Ok(Extraction::File(file)) => Ok(Self::file(*file)),
            Ok(Extraction::Playlist(_)) => {
                Err("playlists and profiles aren't supported yet".into())
            }
            // The registry follows these itself.
            Ok(Extraction::Redirect(url)) => Err(ExtractError::RedirectLoop(url).to_string()),
            Err(ExtractError::PlainFile(_)) => Ok((link, None)),
            Err(e) => Err(e.to_string()),
        }
    }

    /// A plain file an extractor found: its own link, headers and name.
    fn file(file: FileInfo) -> (SourceRequest, Option<String>) {
        let mut source = SourceRequest::new(file.url);
        source.headers = file.http_headers.into_iter().collect();
        let name = file.name.trim();
        (source, (!name.is_empty()).then(|| name.to_owned()))
    }

    fn pick(&self, info: &MediaInfo) -> Result<(SourceRequest, Option<String>), String> {
        if info.drm {
            return Err(ExtractError::Drm.to_string());
        }
        let format = choose_format(info, &self.selector)?;
        let mut source = SourceRequest::new(format.url.clone());
        source.headers = info
            .http_headers
            .iter()
            .chain(&format.http_headers)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // A link straight to a file: the server's filename is better than
        // one made up from the URL.
        let name = (format.url != info.webpage_url && !info.title.trim().is_empty())
            .then(|| format!("{}.{}", info.title.trim(), format.ext));
        Ok((source, name))
    }
}

/// The format to download. Until the media backend lands, only single files
/// can be downloaded: no streams (HLS/DASH) and no merging video with audio.
fn choose_format<'a>(info: &'a MediaInfo, selector: &Selector) -> Result<&'a Format, String> {
    let files: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| f.protocol == Protocol::Http)
        .cloned()
        .collect();
    if files.is_empty() {
        return Err(if info.formats.is_empty() {
            ExtractError::NoMedia(info.webpage_url.clone()).to_string()
        } else {
            "this media is only offered as a stream (HLS/DASH), which isn't supported yet".into()
        });
    }
    let single = |s: &Selector| match s.select(&files, info.duration_ms) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        _ => None,
    };
    let id = match selector.select(&files, info.duration_ms) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        // Merging needs the media backend; take the best single file.
        Some(Selection::Merge { .. }) => Selector::parse(crate::DEFAULT_FORMAT)
            .ok()
            .and_then(|s| single(&s)),
        None => None,
    }
    .ok_or("no format matches the chosen quality")?;
    info.formats
        .iter()
        .find(|f| f.id == id)
        .ok_or_else(|| "no format matches the chosen quality".into())
}

/// One download's life: find the media, probe, get a destination, download.
struct JobTask {
    id: JobId,
    generation: u64,
    engine: Engine,
    media: Media,
    itx: mpsc::UnboundedSender<Internal>,
    /// The link the user added.
    link: SourceRequest,
    connections: usize,
    resume: Option<ResumeState>,
}

impl JobTask {
    async fn run(self) {
        let (id, generation) = (self.id, self.generation);
        let finish = |result| {
            let _ = self.itx.send(Internal::Finished {
                id,
                generation,
                result,
            });
        };

        let (request, name) = match self.media.resolve(self.link.clone()).await {
            Ok(r) => r,
            Err(e) => return finish(Err(e)),
        };
        let source: Arc<dyn Source> = Arc::new(UrlSource(request));
        let probe = match self.engine.probe(&*source).await {
            Ok(p) => p,
            Err(e) => return finish(Err(e.to_string())),
        };
        let (tx, rx) = oneshot::channel();
        let asked = self.itx.send(Internal::NeedDest {
            id,
            generation,
            probe: probe.clone(),
            name,
            reply: tx,
        });
        if asked.is_err() {
            return;
        }
        // `None`: the actor already dealt with this job (paused, removed,
        // failed to create the folder, shutting down).
        let Ok(Some(dest)) = rx.await else {
            return;
        };

        let mut request = DownloadRequest::new(source, dest.clone());
        request.options.connections = self.connections;
        request.options.part_path = Some(part_path(&dest));
        request.resume = self.resume.clone();
        request.probe = Some(probe);
        let handle = self.engine.start(request);
        let _ = self.itx.send(Internal::Started {
            id,
            generation,
            control: handle.control(),
        });
        finish(handle.wait().await.map_err(|e| e.to_string()));
    }
}

fn view(rec: &JobRecord) -> JobView {
    JobView {
        id: rec.id,
        url: rec.url.clone(),
        name: rec
            .filename
            .clone()
            .unwrap_or_else(|| name_from_url(&rec.url)),
        dest: rec.dest.clone(),
        state: rec.state.clone(),
        total: rec.total,
        downloaded: rec.downloaded,
        created_at: rec.created_at,
    }
}

fn failed(reason: String) -> JobState {
    JobState::Failed { reason }
}

fn resume_update(total: Option<u64>, state: Option<&ResumeState>) -> ProgressUpdate {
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

fn remove_file_quietly(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!("couldn't delete {}: {e}", path.display()),
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d.into()).await,
        None => std::future::pending().await,
    }
}

fn parse_setting(v: Option<String>) -> Option<u64> {
    v?.parse().ok()
}
