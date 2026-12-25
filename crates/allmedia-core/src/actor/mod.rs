//! The core's single owner of state. Commands from UIs, results from download
//! tasks and timers all arrive here in order, so job state needs no locks.

mod jobs;
mod schedule;

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use allmedia_engine::{DownloadControl, Engine, ResumeState, SpeedMeter};
use allmedia_extract::ExtractCx;
use allmedia_net::Net;
use allmedia_store::{JobId, JobRecord, JobState, ProgressUpdate, Store};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    task::JoinHandle,
    time::{MissedTickBehavior, interval},
};
use tracing::{debug, info, warn};

use crate::{
    Command, CoreConfig, CoreError, CoreEvent, JobProgress, JobView, Settings, media::Media,
    naming::name_from_url, task::Internal,
};

const SETTING_SPEED_LIMIT: &str = "speed_limit";
const SETTING_MAX_ACTIVE: &str = "max_active";

/// How long shutdown waits for downloads to flush before giving up.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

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
        let media = Media::new(
            ExtractCx::new(net.clone()),
            config.extractors.clone(),
            &config.format,
        )?;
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

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d.into()).await,
        None => std::future::pending().await,
    }
}

fn parse_setting(v: Option<String>) -> Option<u64> {
    v?.parse().ok()
}
