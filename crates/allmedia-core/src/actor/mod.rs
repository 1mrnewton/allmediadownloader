//! The core's single owner of state. Commands from UIs, results from download
//! tasks and timers all arrive here in order, so job state needs no locks.
//!
//! This file holds the state, loading, the run loop and command dispatch.
//! The rest is split by concern:
//!
//! - `jobs`: what the user does to one job (add, pause, resume, remove)
//! - `expand`: a link to several items becomes several jobs
//! - `schedule`: what starts next, and a run from its start to its result
//! - `reading`: looking at the links of new jobs before there is a place for
//!   them
//! - `queues`: the queues, and which job is in which. It is with their rules,
//!   in `src/queues`
//! - `progress`: progress events and the periodic save
//! - `row_facts`: what the rows show beside the jobs, such as their pictures
//! - `save`: writing jobs to the database, and what did not get there
//! - `shutdown`: stopping without losing progress
//! - `timetable`: the user's schedule, categories, and what follows a
//!   download
//! - `torrents`: all of this for the jobs that are torrents. It is with the
//!   rest about them, in `src/torrents`
//!
//! Rules every part keeps:
//!
//! 1. Only the actor changes job state or calls the store. A job's task
//!    sends [`Internal`] messages and never sees an [`Entry`].
//! 2. Every `Internal` message carries the generation of its run; a message
//!    from an earlier run is ignored. Only [`Internal::Tried`],
//!    [`Internal::Answered`] and [`Internal::CannotOffer`] are of no run.
//! 3. State changes go through `set_state`, which updates memory, saves and
//!    tells the UIs. What is written about a job after it was added goes
//!    through `save`, which remembers what failed. Only `save` knows when
//!    the database can be written to: see there.
//! 4. A job holds a slot of its queue (`rec.queue`, which always is one that
//!    exists) exactly while `entry.run` is set, unless that run only reads
//!    (`Entry::is_reading`). Whatever clears `run` is followed by `schedule()` (by the command dispatcher, for commands) and,
//!    during shutdown, by `check_shutdown()`.
//! 5. A job's task may be aborted only in [`Phase::Probing`]. Once the
//!    download has started it runs in tasks of its own; stop it through its
//!    control. That of a removed job is stopped with `cancel`, which waits
//!    for no disk.
//! 6. Once `rec.dest` is set it stays, and no other job may take it. It
//!    changes only when something that is not the job's turns up there
//!    before the job's own file is complete (`other_dest`, `reserve_place`
//!    and the engine's numbering). The folder never changes, because the
//!    parts are in it; only a job that has nothing on disk can be given
//!    another one, and loses `rec.dest` with that (`set_folder`).
//!    What keeps the name from other processes is the partial file: it is
//!    there from the moment the name is chosen, also for a download made of
//!    parts, and no run goes without it. `meta.part` tells it from every
//!    other file, whatever its length (`Entry::may_use`): one that is damaged,
//!    or that parts take the place of, is emptied and used again, and so is a
//!    copy of it (`meta.part_was`). Another download's is never written to or
//!    deleted, also if it has all that the job is known by: it can lack some of
//!    the rest. The job takes another name then. Nothing is read here to find
//!    that out: a run looks into the file before it asks for its place
//!    (`Kept`), and until then one of the right size that is not known to be
//!    another passes for the job's. A job that stops with nothing in it gives
//!    the name back (`release`); its partial file is then not the job's to
//!    touch until the name is reserved again.
//!    With the name go the folders that were made for the job's category
//!    (`meta.made_folders`), as they do with a removed job, if they are empty.
//!    While its folder is not there, or another one is in its place
//!    (`Entry::is_elsewhere`), everything stays as it is, for the folder may
//!    come back. No run starts over then (`Entry::waits_for_folder`): it
//!    ends with [`DiskProblem::Away`].
//! 7. A job with `removing` set is gone as far as the user knows: use
//!    `visible_mut` for anything a user asks for.
//! 8. What the core learns about a job lives in `entry.meta`; whoever
//!    changes it calls `save_meta`. Views are sent with `announce`, which
//!    remembers the queue and the position it told. `schedule()` notes that
//!    places may have moved, and `announce_queue` tells the UIs which, a few on
//!    each progress tick.
//! 9. A job that waits for its user's choice is `Paused` with a mark in its
//!    meta (`awaits_choice`) and has no run. Only `choose` ends the wait, or
//!    `fail_waiting` when its page can't be read again (`cannot_offer`) or has
//!    nothing that can be chosen (`give_up`); whatever resumes jobs leaves it
//!    alone.
//! 10. Jobs that took the place of another, or came by the hundred, are
//!     told to the UIs little by little (`announce_news`). Until its
//!     `Added` was sent (`is_told`), a job sends no other event but
//!     `Removed`.

mod expand;
#[path = "../fresh/actor.rs"]
mod fresh;
mod goes_to;
mod jobs;
mod progress;
#[path = "../queues/actor.rs"]
mod queues;
mod reading;
mod row_facts;
mod save;
mod schedule;
mod shutdown;
mod timetable;
#[path = "../torrents/actor.rs"]
mod torrents;

pub(crate) use jobs::parse_link;
pub(crate) use reading::{Goal, Ready};
pub(crate) use save::Tried;

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use allmedia_engine::{Engine, SourceRequest, SpeedMeter, sanitize_filename};
use allmedia_extract::ExtractCx;
use allmedia_media_ffmpeg::Discovery;
use allmedia_net::{Net, Url};
use allmedia_settings::{AskQuality, Change, Field, Quality};
use allmedia_store::{JobId, JobRecord, JobState, QueueId, Store};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::AbortHandle,
    time::{MissedTickBehavior, interval},
};
use tracing::{debug, error, info, warn};

use expand::News;
use jobs::REMOVAL;
use queues::Places;
pub(crate) use save::FIRST_PAUSE;
use save::{Part, Unsaved};
use shutdown::Closing;
pub(crate) use shutdown::SHUTDOWN_GRACE;
use timetable::{known_name, sort_at_start};
use torrents::Torrents;

use crate::{
    Command, CoreConfig, CoreError, CoreEvent, DiskProblem, ExpectedSize, Failure, FailureFacts,
    FailureKind, Inspection, JobDetails, JobRange, JobView, Offers, PlaylistPlace, TorrentProblem,
    caught,
    choice::{Found, Offer},
    cookies::Cookies,
    failure::RunFailure,
    fresh::{OfJob as OwnLink, offer as offer_of_link},
    live::Sites,
    media::{Media, link_request, parse_selector},
    meta::JobMeta,
    naming::{is_empty_file, name_from_url, part_path},
    preferences::{Preferences, selector_for},
    queues::Queues,
    ranges::{held, share},
    row_facts::{OfJob, RowFacts},
    saved::{Home, HomeId, Kept, Look, OnDisk, Saved, is_other_part, is_own_part},
    source::raised,
    task::{Internal, RunControl},
    timetable::{Scheduled, Timetable},
    tools::Tools,
    torrents::TorrentFacts,
};

/// The most jobs whose new place in the queue is told at one time, and the
/// most that are told to be there when many come at once.
const EVENTS_PER_TICK: usize = 200;

struct Entry {
    rec: JobRecord,
    /// What the core has learned about the job. `rec.meta` is its saved
    /// form.
    meta: JobMeta,
    /// What `rec.resume` says is on disk. The list of jobs is told often, and
    /// the text is not read again for it.
    ranges: Option<Arc<[JobRange]>>,
    /// See [`JobDetails::total_is_estimate`] and [`JobDetails::to_write`]:
    /// from there too.
    is_estimated: bool,
    to_write: Option<u64>,
    /// See [`JobDetails::expected_size`].
    expected_size: Option<ExpectedSize>,
    /// What there is to choose, while the job waits for that choice.
    offer: Offer,
    /// How its torrent was doing a moment ago, if it runs.
    torrent: Option<TorrentFacts>,
    run: Option<Run>,
    /// The folder of its file, from when the run took its place there.
    home: Option<Home>,
    meter: SpeedMeter,
    /// A file at the place the user named is to be replaced
    /// ([`crate::AddRequest::replace`]).
    replace: bool,
    /// Its name is still to be given back, because the database could not be
    /// told so: `release` waits for that, with this for its `is_ours`.
    to_release: Option<bool>,
    /// The user removed this job while it was downloading; the removal
    /// completes once the download has stopped. That of a torrent completes
    /// once its files are dealt with. `true` = delete files too.
    /// Such jobs are already gone as far as UIs know.
    removing: Option<bool>,
    /// It ran when its queue was stopped, or when it was moved to a stopped
    /// one, and goes on to its end there. When that is over is said in
    /// [`crate::queues`].
    is_to_end: bool,
    /// The queue position in the last view of this job the UIs were given.
    told_position: Option<usize>,
    /// The queue in that view.
    told_queue: QueueId,
    /// What that view said it waits for.
    told_scheduled: Option<Scheduled>,
    /// The question that its last run was to put to the user, if its page
    /// had something to choose.
    asked: AskQuality,
    /// What was found behind its link, until its download begins.
    ready: Option<reading::Kept>,
    /// The UIs have been told of this job, or could list it from the start.
    is_told: bool,
    /// What its row shows beside the job.
    row: OfJob,
    /// Whether it waits for a fresh link.
    fresh: OwnLink,
}

impl Entry {
    fn new(rec: JobRecord, meta: JobMeta) -> Self {
        let mut entry = Self {
            told_queue: rec.queue,
            rec,
            meta,
            ranges: None,
            is_estimated: false,
            to_write: None,
            expected_size: None,
            offer: Offer::default(),
            torrent: None,
            run: None,
            home: None,
            meter: SpeedMeter::new(),
            replace: false,
            to_release: None,
            removing: None,
            is_to_end: false,
            told_position: None,
            told_scheduled: None,
            asked: AskQuality::Never,
            ready: None,
            is_told: true,
            row: OfJob::default(),
            fresh: OwnLink::default(),
        };
        entry.read_saved();
        entry
    }

    /// After every change of `rec.resume`.
    fn read_saved(&mut self) {
        let saved = || Saved::read(self.rec.resume.as_deref()?).ok();
        let saved = saved();
        let saved = saved.as_ref();
        share(&mut self.ranges, saved.and_then(Saved::ranges));
        self.is_estimated = saved.is_some_and(Saved::is_estimated);
        self.to_write = saved.and_then(Saved::to_write);
    }

    /// See [`JobDetails::ranges`]. What was saved can be away with its disk,
    /// and then the job has nothing.
    fn ranges(&self) -> Option<Arc<[JobRange]>> {
        let ranges = self.ranges.as_ref()?;
        let is_all = held(ranges) == self.rec.downloaded;
        let is_complete = self.rec.state == JobState::Completed;
        (is_all && !is_complete).then(|| ranges.clone())
    }

    /// Waiting in its queue for a free slot, or to be read.
    fn is_waiting(&self) -> bool {
        self.removing.is_none() && self.rec.state == JobState::Queued
    }

    /// Paused until the user has chosen a format, or items of a list.
    fn awaits_choice(&self) -> bool {
        self.meta.awaiting_choice && self.rec.state == JobState::Paused
    }

    /// Complete, and what it was made with is there still.
    fn has_leftovers(&self) -> bool {
        self.rec.state == JobState::Completed && self.rec.resume.is_some()
    }

    /// Where its file is, or will be.
    fn folder(&self) -> &Path {
        let of_file = self.rec.dest.as_deref().and_then(Path::parent);
        of_file.unwrap_or(&self.rec.dir)
    }

    /// Whether something of it is in its folder, or may be. A job that had
    /// nothing there has given the place back, with the name.
    fn has_begun(&self) -> bool {
        self.rec.dest.is_some()
            && (self.run.is_some()
                || !self.meta.released
                || self.rec.downloaded > 0
                || self.out_of_reach().is_some())
    }

    /// Its file goes to `got`, and was to go to `wanted`. The first name that
    /// was wanted counts: what comes after it is numbered already.
    fn note_wanted(&mut self, wanted: &Path, got: &Path) {
        if wanted != got && self.meta.wanted_name.is_none() {
            let name = wanted.file_name();
            self.meta.wanted_name = name.map(|n| n.to_string_lossy().into_owned());
        }
    }

    fn saved(&self) -> Option<Saved> {
        Saved::read(self.rec.resume.as_deref()?).ok()
    }

    /// Whether a run may write to the partial file at `dest`, where this job
    /// has had its own. If not, it takes another name. `kept` is what the run
    /// has found in the file.
    fn may_use(&self, dest: &Path, kept: Option<Kept>) -> bool {
        let part = part_path(dest);
        if self.meta.released {
            return false;
        }
        let has_it = kept.is_some_and(|kept| self.has_kept(&part, kept));
        if !is_other_part(self.meta.part, &part) {
            let is_known = self.meta.part.is_some();
            return is_known
                || match self.saved() {
                    Some(Saved::File(state)) if state.downloaded() > 0 => has_it,
                    saved => is_own_part(None, saved.as_ref(), &part, Look::Size),
                };
        }
        // In a folder that was put back from a copy an empty one is the copy of
        // the job's own. In the same one it keeps the name for somebody.
        let is_new_home = || HomeId::is_gone(self.meta.home, dest) != Some(false);
        has_it || (is_empty_file(&part) && is_new_home())
    }

    /// Whether the file at `part`, where a run has found `kept`, has all that
    /// was saved.
    fn has_kept(&self, part: &Path, kept: Kept) -> bool {
        kept.is_at(part) && self.may_have_kept(part)
    }

    /// Whether what was saved can be in the file at `part`. It is not in one that
    /// is known to be another, whatever that has: a second download of the link
    /// has the same data, but not everywhere, and what it lacks need not be where
    /// one looks. Only a copy of the job's own has all of it.
    fn may_have_kept(&self, part: &Path) -> bool {
        let is_copy = || (self.meta.part_was).is_some_and(|was| was.is_copied_to(part));
        !is_other_part(self.meta.part, part) || is_copy()
    }

    /// Whether the file at `part` may go with this job. One that is only like
    /// its own may not.
    async fn may_delete(&self, part: &Path) -> bool {
        if self.meta.part.is_some() || self.meta.released {
            return self.has_made(part);
        }
        // From before it was saved which file it is.
        let (saved, part) = (self.saved(), part.to_owned());
        let look = move || is_own_part(None, saved.as_ref(), &part, Look::Content);
        let looked = tokio::time::timeout(REMOVAL, tokio::task::spawn_blocking(look)).await;
        matches!(looked, Ok(Ok(true)))
    }

    /// Whether the file at `part` is the very one that was made for this job.
    fn has_made(&self, part: &Path) -> bool {
        let made = self.meta.part.filter(|_| !self.meta.released);
        made.is_some_and(|made| made.is_at(part))
    }

    /// Whether what this job left at `dest`, where its file goes, is out of
    /// reach: its folder is gone, or is another one with nothing of it. Unless
    /// that was found before, only for a folder whose disk is not connected.
    ///
    /// In a folder that is still the same, somebody has deleted the file, or
    /// its disk has lost it. Then there is nothing to wait for.
    ///
    /// `kept` is what a run has found there. Without one, a file of the right
    /// size passes for the job's, if it is not known to be another.
    fn is_elsewhere(&self, dest: &Path, kept: Option<Kept>) -> bool {
        let was_away = self.out_of_reach().is_some();
        if !was_away && (self.rec.downloaded == 0 || self.has_its_disk(dest) != Some(false)) {
            return false;
        }
        let has_data = || {
            let saved = self.saved()?;
            let part = part_path(dest);
            let is_there = match kept {
                Some(kept) => self.has_kept(&part, kept),
                None => {
                    (matches!(saved, Saved::Parts(_)) || self.may_have_kept(&part))
                        && saved.on_disk(dest, self.rec.id, Look::Size) == OnDisk::There
                }
            };
            Some(saved.downloaded() > 0 && is_there)
        };
        HomeId::is_gone(self.meta.home, dest).unwrap_or(was_away)
            && !self.has_made(&part_path(dest))
            && !has_data().unwrap_or(false)
    }

    /// Whether the disk that this job has begun on is connected where `dest`
    /// is. `None`: nobody knows which one that was.
    fn has_its_disk(&self, dest: &Path) -> Option<bool> {
        self.meta.home.map(|home| home.has_its_disk(dest))
    }

    /// Whether a run may not begin at `dest`, because it would start over: it
    /// would throw away what the user was told is only out of reach, or leave
    /// the old file for good on a disk that is not connected.
    ///
    /// A disk that is there can have lost a folder that was new when it was
    /// pulled out. If nothing was saved, that is no reason to wait.
    fn waits_for_folder(&self, dest: &Path, kept: Option<Kept>) -> bool {
        let had_some = self.out_of_reach() > Some(0);
        self.is_elsewhere(dest, kept) && (had_some || self.has_its_disk(dest) == Some(false))
    }

    /// See [`JobDetails::out_of_reach`]. The record of what was saved is kept
    /// without its number of bytes only when the folder was not there
    /// (`finished`). Where nothing was saved the mark tells, unless the job
    /// has given its name back and so has nothing there.
    fn out_of_reach(&self) -> Option<u64> {
        let has_begun = matches!(
            self.rec.state,
            JobState::Downloading | JobState::Finalizing | JobState::Completed
        );
        if has_begun || self.rec.downloaded > 0 {
            return None;
        }
        let saved = || Saved::read(self.rec.resume.as_deref()?).ok();
        let saved = saved().map(|saved| saved.downloaded());
        let is_away = self.meta.away && !self.meta.released;
        (saved.filter(|bytes| *bytes > 0)).or(is_away.then_some(0))
    }

    /// It has failed for want of a network, and goes on when that is back.
    fn waits_for_network(&self) -> bool {
        self.meta.waits_for_network && matches!(self.rec.state, JobState::Failed { .. })
    }

    /// It has failed because its disk was full.
    fn lacked_room(&self) -> bool {
        matches!(self.rec.state, JobState::Failed { .. })
            && matches!(self.meta.facts.disk, Some(DiskProblem::Full { .. }))
    }

    /// Told to pause, and its download has not stopped yet.
    fn is_stopping(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.pause_requested)
    }
}

/// A job that currently has a task.
struct Run {
    /// Distinguishes this run from earlier ones of the same job, so a late
    /// message from a cancelled run can't touch the new one.
    generation: u64,
    /// Stops the job's task. Only for [`Phase::Probing`]: later the
    /// download runs in tasks of its own and is stopped through its control.
    task: AbortHandle,
    phase: Phase,
    pause_requested: bool,
    /// It only looks at the link of the job, and holds no place: see
    /// `reading`.
    is_reading: bool,
}

enum Phase {
    /// Finding the media and probing; nothing written yet, so the task can
    /// simply be aborted.
    Probing,
    /// Destination handed out; the download is about to start.
    Starting,
    Downloading(RunControl),
}

pub(crate) struct Actor {
    config: CoreConfig,
    store: Store,
    engine: Engine,
    media: Media,
    torrents: Torrents,
    cookies: Cookies,
    events: broadcast::Sender<CoreEvent>,
    order: Vec<JobId>,
    jobs: HashMap<JobId, Entry>,
    /// The settings, and what this run was given instead.
    preferences: Preferences,
    /// What the user has set to happen by itself.
    timetable: Timetable,
    /// [`Preferences::max_active`], where tests can set it. It is the number
    /// of the main queue.
    max_active: usize,
    queues: Queues,
    /// Some jobs' place in the queue may not be the one the UIs were told.
    queue_moved: bool,
    /// What the UIs are still to be told about jobs that took another's
    /// place, or came with many others, in this order.
    news: VecDeque<News>,
    next_generation: u64,
    /// The number of the next [`crate::Batch`].
    next_batch: u64,
    /// How often a fresh link was asked for ([`crate::fresh`]).
    links_asked: u64,
    itx: mpsc::UnboundedSender<Internal>,
    irx: mpsc::UnboundedReceiver<Internal>,
    shutdown: Option<Closing>,
    /// How long a shutdown waits: see [`crate::Waits::shutdown`].
    grace: Duration,
    /// What the rows show beside the jobs.
    row_facts: RowFacts,
    /// What the database lacks because writing it failed.
    unsaved: Unsaved,
    /// Raised when a shutdown is asked for: it ends the looks at links that
    /// belong to no job ([`Actor::inspect`]), and the waiting for answers
    /// ([`crate::CoreHandle`]).
    closing: watch::Sender<bool>,
    done: bool,
}

/// The most connections to one server. One download may have as many as the
/// user has set, and all of them go to one server as a rule.
fn per_host(config: &CoreConfig, preferences: &Preferences) -> usize {
    usize::from(preferences.connections()).max(config.net.max_connections_per_host)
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
        store.set_lock_wait(config.waits.lock).await?;
        let preferences = Preferences::load(&store, &config).await?;
        let net = Net::new(&config.net)?;
        net.limiter()
            .set_max_per_host(per_host(&config, &preferences));
        let row_facts = RowFacts::new(&config, &net);
        let engine = Engine::new(net.clone());
        let clock = config.timetable.then(|| config.clock.clone());
        let timetable = Timetable::new(clock, preferences.saved().clone(), config.save_to.clone());
        let ffmpeg = preferences.ffmpeg().map(Path::to_owned);
        let places = match config.ffmpeg_folders.clone() {
            Some(folders) => Discovery::new()
                .with_search_path(None)
                .with_folders(folders),
            None => Discovery::new(),
        };
        let given = config.media.clone();
        let tools = Tools::new(engine.clone(), net.clone(), given, places, ffmpeg);
        // Nobody waits for them here: by the time a page has been read they
        // are there, as a rule.
        tools.look();
        let sites = Sites::load(
            ExtractCx::new(net.clone()),
            config.extractors.clone(),
            config.live_fixes.as_ref(),
            &config.net,
        )?;
        let media =
            Media::new(sites, preferences.selector()?, tools).with_waits(config.waits.looks);
        let cookies = Cookies::load(&config);
        let max_active = preferences.max_active();
        let queues = Queues::load(&store, max_active).await?;

        let mut order = Vec::new();
        let mut jobs = HashMap::new();
        let rows = store.list_jobs().await?.into_iter();
        let mut rows: Vec<(JobRecord, JobMeta)> = rows
            .map(|mut rec| {
                queues.adopt(&mut rec);
                let mut meta = JobMeta::read(rec.id, rec.meta.as_deref());
                if let (JobState::Failed { reason }, Some(kind)) = (&rec.state, meta.failure)
                    && meta.facts == FailureFacts::default()
                {
                    meta.facts = FailureFacts::from_old_words(kind, reason);
                }
                (rec, meta)
            })
            .collect();
        let mut unsaved = Unsaved::new(config.waits.unsaved);
        Self::tidy(&store, &mut unsaved, &mut rows).await;
        for (mut rec, meta) in rows {
            // Anything that was in flight when the app stopped goes back in
            // the queue (or is paused, if the user turned that off). A job
            // that waits for a choice goes on waiting.
            let was_running = matches!(
                rec.state,
                JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing
            );
            if was_running {
                let next = if config.resume_on_start && !meta.awaiting_choice {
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
            let mut entry = Entry::new(rec, meta);
            // For the user it is gone. `begin_torrents` does the rest.
            entry.removing = entry.meta.torrent.as_ref().and_then(|t| t.removing);
            jobs.insert(entry.rec.id, entry);
        }
        info!(jobs = order.len(), "core loaded");
        let batches = jobs.values().filter_map(|entry: &Entry| entry.meta.batch);
        let next_batch = batches.max().map_or(1, |last| last.saturating_add(1));

        let (itx, irx) = mpsc::unbounded_channel();
        let shared = (net, engine.global_limit().clone());
        let torrents = Torrents::new(&config, shared, preferences.saved(), itx.clone());
        let mut actor = Self {
            grace: config.waits.shutdown,
            config,
            store,
            engine,
            media,
            torrents,
            cookies,
            events,
            order,
            jobs,
            preferences,
            timetable,
            max_active,
            queues,
            queue_moved: false,
            news: VecDeque::new(),
            next_generation: 0,
            next_batch,
            links_asked: 0,
            itx,
            irx,
            shutdown: None,
            row_facts,
            unsaved,
            closing: watch::Sender::new(false),
            done: false,
        };
        actor.set_limit();
        // The app was cut off right after these were complete, with that
        // stored or not.
        actor.complete_placed().await;
        actor.recover_parts().await;
        for id in actor.order.clone() {
            actor.drop_work(id).await;
        }
        // Whether there is a network now is for a try to say.
        let next = match actor.config.resume_on_start {
            true => JobState::Queued,
            false => JobState::Paused,
        };
        for id in actor.visible_where(Entry::waits_for_network) {
            actor.end_wait(id, next.clone()).await;
        }
        // The newest first: those are looked at.
        for id in actor.order.clone().into_iter().rev() {
            actor.find_picture(id, false);
        }
        actor.timetable.ends().forget();
        // The first `list` tells these places; only later moves are news.
        let mut places = Places::default();
        for id in &actor.order {
            if let Some(entry) = actor.jobs.get_mut(id) {
                entry.told_position = places.next(entry);
                sort_at_start(&actor.timetable, entry);
                entry.told_scheduled = entry.scheduled(&actor.timetable);
            }
        }
        Ok(actor)
    }

    pub(crate) fn closing(&self) -> watch::Sender<bool> {
        self.closing.clone()
    }

    pub(crate) fn sites(&self) -> Sites {
        self.media.sites().clone()
    }

    pub(crate) fn cookies(&self) -> Cookies {
        self.cookies.clone()
    }

    pub(crate) async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let mut progress = interval(self.config.progress_interval);
        progress.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut save = interval(self.config.save_interval);
        save.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut commands_open = true;

        self.media.sites().keep_fresh(self.closing.subscribe());
        self.begin_torrents().await;
        self.schedule().await;
        while !self.done {
            let deadline = self.shutdown.as_ref().map(|closing| closing.deadline);
            // A shutdown makes a last try of its own.
            let retry = self.unsaved.due().filter(|_| deadline.is_none());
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
                _ = progress.tick() => self.tell().await,
                _ = save.tick() => {
                    self.save_progress().await;
                    self.release_the_rest().await;
                }
                () = &mut self.timetable.alarm, if deadline.is_none() => {
                    self.look_at_the_clock().await;
                }
                () = sleep_until(retry), if retry.is_some() => self.try_again(),
                () = sleep_until(deadline), if deadline.is_some() => {
                    self.give_up_waiting().await;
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
            Command::Add(adds) => self.add_all(adds).await,
            Command::WaitForFreshLink(id, reply) => {
                let _ = reply.send(self.wait_for_fresh_link(id));
            }
            Command::UseLink(id, link, reply) => self.use_link(id, &link, reply),
            Command::Pause(id, reply) => {
                let r = self.pause(id).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::Resume(id, reply) => {
                let r = self.resume(id).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::StartNow(id, reply) => {
                let r = self.start_now(id).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::Remove {
                id,
                delete_files,
                reply,
            } => {
                let reply = self.answer_when_gone(id, delete_files, reply);
                let r = self.remove(id, delete_files).await;
                self.schedule().await;
                if let Some(reply) = reply {
                    let _ = reply.send(r);
                }
            }
            Command::List(reply) => {
                let _ = reply.send(self.views());
            }
            Command::Conditions(reply) => {
                let _ = reply.send(self.row_facts.conditions.clone());
            }
            Command::Inspect {
                url,
                headers,
                reply,
            } => self.inspect(&url, &headers, reply),
            Command::Picture { link, page, reply } => self.picture(&link, &page, reply),
            Command::Choices(id, reply) => self.choices(id, reply),
            Command::Offers(id, qualities, reply) => self.offers(id, &qualities, reply),
            Command::Choose(id, choice, reply) => {
                let r = self.choose(id, choice).await;
                self.schedule().await;
                let _ = reply.send(r);
            }
            Command::GoesTo(choices, reply) => self.goes_to(choices, reply),
            Command::GiveUp(id, why, reply) => {
                let _ = reply.send(self.give_up(id, *why).await);
            }
            Command::SetFolder(id, folder, reply) => {
                let _ = reply.send(self.set_folder(id, folder).await);
            }
            Command::WaitsForFolder(id, reply) => {
                let waits = |entry: &mut Entry| {
                    let dest = entry.rec.dest.as_deref();
                    entry.rec.state != JobState::Completed
                        && dest.is_some_and(|dest| entry.waits_for_folder(dest, None))
                };
                let _ = reply.send(self.visible_mut(id).map(waits));
            }
            Command::Ffmpeg(look_again, reply) => {
                if look_again && let Some(tools) = self.media.tools().anew() {
                    self.media.set_tools(tools);
                }
                let tools = self.media.tools().clone();
                tokio::spawn(async move { reply.send(tools.kit().await.ffmpeg.clone()) });
            }
            Command::Settings(reply) => {
                let _ = reply.send(self.preferences.saved().clone());
            }
            Command::SetSpeedLimit(bps, reply) => {
                let change = self.preferences.limit_of(bps);
                let _ = reply.send(self.change_setting(change).await);
            }
            Command::ChangeSetting(change, reply) => {
                let _ = reply.send(self.change_setting(change).await);
            }
            Command::PauseAll(reply) => {
                // Everything that is waiting or under way, whether or not
                // it can be paused at this moment: one that can't is told
                // to the caller, not skipped.
                let ids = self.visible_where(|e| {
                    (!e.rec.state.is_terminal() && e.rec.state != JobState::Paused)
                        || e.is_seeding()
                        || e.waits_for_network()
                });
                let mut refused = 0;
                for id in &ids {
                    if let Err(e) = self.pause(*id).await {
                        warn!(%id, "pause all: not paused: {e}");
                        refused += 1;
                    }
                }
                // Only now: every queued job has been paused, so freeing a
                // slot above starts nothing.
                self.schedule().await;
                let _ = reply.send(all_or_some("paused", refused, ids.len()));
            }
            Command::ResumeAll(reply) => {
                // One that is still on its way to paused counts too. One
                // that waits for a choice was not paused by anybody.
                let ids = self.visible_where(|e| {
                    (e.rec.state == JobState::Paused && !e.awaits_choice())
                        || e.is_stopping()
                        || e.is_seeding_paused()
                });
                let mut refused = 0;
                for id in &ids {
                    if let Err(e) = self.resume(*id).await {
                        warn!(%id, "resume all: not resumed: {e}");
                        refused += 1;
                    }
                }
                self.schedule().await;
                let _ = reply.send(all_or_some("resumed", refused, ids.len()));
            }
            Command::Queue(command) => self.queue_command(command).await,
            Command::Torrent(command) => self.torrent_command(command).await,
            Command::Shutdown(reply) => self.begin_shutdown(Some(reply)).await,
        }
    }

    /// Saves a change of a setting, makes it count and tells everybody.
    async fn change_setting(&mut self, change: Change) -> Result<(), CoreError> {
        let field = change.field();
        let before = self.preferences.saved().clone();
        if !self.preferences.change(&self.store, change).await? {
            return Ok(());
        }
        self.emit(CoreEvent::Settings(self.preferences.saved().clone()));
        self.rules_changed(field, &before).await;
        match field {
            Field::DownloadsAtOnce => {
                self.max_active = self.preferences.max_active();
                self.tell_queues();
                self.schedule().await;
            }
            Field::Connections => {
                let per_host = per_host(&self.config, &self.preferences);
                self.row_facts.net.limiter().set_max_per_host(per_host);
            }
            Field::SaveTo => self.row_facts.disks.look_soon(),
            Field::DefaultQuality => self.media.set_selector(self.preferences.selector()?),
            Field::Ffmpeg => {
                let ffmpeg = self.preferences.ffmpeg().map(Path::to_owned);
                self.media.set_tools(self.media.tools().with_ffmpeg(ffmpeg));
            }
            // Read where they are used, or not used here.
            field => self.torrent_setting(field),
        }
        Ok(())
    }

    /// Looks for ffmpeg again if there was none: it can have been installed
    /// since. For a job that is of no use without it.
    fn look_for_ffmpeg(&mut self) {
        if let Some(tools) = self.media.tools().if_missing() {
            self.media.set_tools(tools);
        }
    }

    /// Looks at a link that belongs to no job.
    fn inspect(
        &self,
        url: &str,
        headers: &[(String, String)],
        reply: oneshot::Sender<Result<Inspection, CoreError>>,
    ) {
        let link = match jobs::parse_link(url) {
            Ok(url) => self.cookies.with(link_request(url, headers)).0,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let (media, engine) = (self.media.clone(), self.engine.clone());
        let selector = media.default_selector();
        let look = async move {
            let what = media.inspect(&engine, link, &selector).await?;
            Ok(Found {
                what,
                was_asked: true,
            })
        };
        self.look(None, reply, look);
    }

    /// Answers with what a waiting job offers, from memory if it can.
    fn choices(&mut self, id: JobId, reply: oneshot::Sender<Result<Inspection, CoreError>>) {
        if self.is_torrent(id) {
            return self.torrent_choices(id, Inspection::Torrent, reply);
        }
        let found = self.waiting(id).and_then(|(link, entry)| {
            let selector = self.selector_of(entry).map_err(CoreError::Failed)?;
            Ok((link, selector, entry.offer.clone()))
        });
        let (link, selector, offer) = match found {
            Ok(found) => found,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let (media, engine) = (self.media_to_choose_from(id), self.engine.clone());
        let of = Some((id, offer.clone()));
        let look = async move { offer.inspect(&media, &engine, link, &selector).await };
        self.look(of, reply, look);
    }

    /// The same with a word about each of `qualities` and every format.
    fn offers(
        &mut self,
        id: JobId,
        qualities: &[Quality],
        reply: oneshot::Sender<Result<Offers, CoreError>>,
    ) {
        if self.is_torrent(id) {
            return self.torrent_choices(id, Offers::Torrent, reply);
        }
        let found = self.waiting(id).and_then(|(link, entry)| {
            let selectors = qualities.iter().map(|q| parse_selector(&selector_for(q)));
            let selectors = selectors.collect::<Result<Vec<_>, _>>()?;
            Ok((link, selectors, entry.offer.clone()))
        });
        let (link, selectors, offer) = match found {
            Ok(found) => found,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let (media, engine) = (self.media_to_choose_from(id), self.engine.clone());
        let of = Some((id, offer.clone()));
        let look = async move { offer.offers(&media, &engine, link, &selectors).await };
        self.look(of, reply, look);
    }

    /// A job that waits for a choice, and its link.
    fn waiting(&self, id: JobId) -> Result<(SourceRequest, &Entry), CoreError> {
        let entry = self.jobs.get(&id).filter(|e| e.removing.is_none());
        let entry = entry.ok_or(CoreError::NoSuchJob(id))?;
        if !entry.awaits_choice() {
            return Err(jobs::NOT_WAITING);
        }
        let url = jobs::parse_link(&entry.rec.url)?;
        let (link, _) = (self.cookies).with(link_request(url, &entry.rec.headers));
        Ok((caught::follow(&entry.meta, link), entry))
    }

    /// With the ffmpeg that may have been installed since the last look: the
    /// user is about to see what can't be had without one.
    fn media_to_choose_from(&mut self, id: JobId) -> Media {
        self.look_for_ffmpeg();
        let media = self.media.clone();
        match self.jobs.get(&id) {
            Some(entry) => caught::for_choice(media, &entry.meta),
            None => media,
        }
    }

    /// Runs a look at a link in a task of its own and sends its answer: the
    /// site may take seconds, and the actor has jobs to mind.
    ///
    /// `of` is the job that waits for a choice, with what it had to offer. If
    /// the look fails, so does the job, before the answer is sent. If a server
    /// has answered, there is a network, and the actor hears of that too.
    fn look<T: Send + Sync + 'static>(
        &self,
        of: Option<(JobId, Offer)>,
        mut reply: oneshot::Sender<Result<T, CoreError>>,
        look: impl Future<Output = Result<Found<T>, Failure>> + Send + 'static,
    ) {
        let mut closing = self.closing.subscribe();
        let itx = self.itx.clone();
        let net = self.row_facts.net.clone();
        let answers_before = net.answers();
        tokio::spawn(async move {
            // A second task, so that an extractor's crash is an answer too.
            let look = tokio::spawn(look);
            let stop = look.abort_handle();
            let looked = tokio::select! {
                looked = look => looked,
                // Nobody is waiting for the answer any more.
                () = reply.closed() => return stop.abort(),
                // Dropping `reply` tells the caller that the core stopped.
                () = raised(&mut closing) => return stop.abort(),
            };
            let result = looked.unwrap_or_else(|e| {
                error!("looking at a link crashed: {e}");
                Err(Failure::new(
                    FailureKind::Internal,
                    "the app hit an internal error with this link; try again",
                ))
            });
            // Some links alone tell what is behind them, or that nothing is to
            // be had.
            let was_answered = net.answers() > answers_before;
            let is_an_answer = match &result {
                Ok(found) => was_answered && found.was_asked,
                Err(failure) => failure.is_an_answer(was_answered),
            };
            if is_an_answer {
                let _ = itx.send(Internal::Answered);
            }
            if let (Err(failure), Some((id, offer))) = (&result, of) {
                let (done, has_failed) = oneshot::channel();
                let _ = itx.send(Internal::CannotOffer {
                    id,
                    offer,
                    failure: failure.clone(),
                    was_answered,
                    done,
                });
                let _ = has_failed.await;
            }
            let result = result.map(|found| found.what);
            let _ = reply.send(result.map_err(CoreError::Failed));
        });
    }

    // ---- helpers ------------------------------------------------------------

    fn emit(&self, event: CoreEvent) {
        // No receivers is fine.
        let _ = self.events.send(event);
    }

    fn views(&self) -> Vec<JobView> {
        let mut places = Places::default();
        self.order
            .iter()
            .filter_map(|id| self.jobs.get(id))
            .filter(|e| e.removing.is_none())
            .map(|e| view(e, places.next(e), &self.timetable))
            .collect()
    }

    /// The job's place among the waiting jobs of its queue, 1 for the next to
    /// start.
    fn queue_position(&self, id: JobId) -> Option<usize> {
        let entry = self.jobs.get(&id).filter(|e| e.is_waiting())?;
        let is_ahead = |e: &Entry| e.is_waiting() && e.rec.queue == entry.rec.queue;
        let ahead = self
            .order
            .iter()
            .take_while(|j| **j != id)
            .filter(|j| self.jobs.get(j).is_some_and(is_ahead))
            .count();
        Some(ahead + 1)
    }

    /// The job as the UIs see it now, and a note of the queue position they
    /// are about to be told. `None` for a job they no longer know.
    fn view_to_send(&mut self, id: JobId) -> Option<JobView> {
        let position = self.queue_position(id);
        let entry = self.jobs.get_mut(&id).filter(|e| e.removing.is_none())?;
        entry.told_position = position;
        entry.told_queue = entry.rec.queue;
        entry.told_scheduled = entry.scheduled(&self.timetable);
        Some(view(entry, position, &self.timetable))
    }

    /// Tells the UIs how a job looks now.
    fn announce(&mut self, id: JobId) {
        // One they have not heard of is told as it is when its turn comes.
        if self.jobs.get(&id).is_some_and(|e| !e.is_told) {
            return;
        }
        if let Some(v) = self.view_to_send(id) {
            self.emit(CoreEvent::Changed(v));
        }
    }

    /// Tells the UIs about the jobs whose queue, or place in it, is no longer
    /// the one they were told. A job that starts, pauses or goes away moves
    /// all the jobs behind it, and none of those changed state.
    ///
    /// Runs on the progress tick and tells at most [`EVENTS_PER_TICK`] jobs,
    /// from the front of the list: thousands at once would push other
    /// events out of the channel before a UI has read them. The rest follow
    /// on the next ticks.
    fn announce_queue(&mut self) {
        if !std::mem::take(&mut self.queue_moved) {
            return;
        }
        let mut places = Places::default();
        let mut moved = Vec::new();
        for id in &self.order {
            let Some(entry) = self.jobs.get_mut(id).filter(|e| e.removing.is_none()) else {
                continue;
            };
            let position = places.next(entry);
            let scheduled = entry.scheduled(&self.timetable);
            let is_as_told = entry.told_position == position
                && entry.told_queue == entry.rec.queue
                && entry.told_scheduled == scheduled;
            if entry.is_told && !is_as_told {
                if moved.len() == EVENTS_PER_TICK {
                    self.queue_moved = true;
                    break;
                }
                entry.told_position = position;
                entry.told_queue = entry.rec.queue;
                entry.told_scheduled = scheduled;
                moved.push(view(entry, position, &self.timetable));
            }
        }
        for v in moved {
            self.emit(CoreEvent::Changed(v));
        }
    }

    /// Saves `entry.meta` if it differs from what the database has.
    async fn save_meta(&mut self, id: JobId) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let text = entry.meta.to_json();
        if entry.rec.meta == text && !self.unsaved.has(id, Part::Meta) {
            return;
        }
        entry.rec.meta = text;
        self.save(id, Part::Meta).await;
    }

    /// Ends a job as failed: the kind goes into its details, the words into
    /// its state.
    async fn fail(&mut self, id: JobId, failure: impl Into<RunFailure>) {
        let failure = *failure.into().failure;
        if let Some(entry) = self.jobs.get_mut(&id) {
            let mut facts = failure.facts;
            facts.disk = facts.disk.map(|problem| problem.of_folder(entry.folder()));
            entry.meta.failure = Some(failure.kind);
            entry.meta.facts = facts;
            entry.meta.waits_for_network = std::mem::take(&mut entry.row.is_to_wait);
            entry.row.has_room = false;
        }
        self.save_meta(id).await;
        let reason = failure.message;
        self.set_state(id, JobState::Failed { reason }).await;
    }

    /// The jobs the user can see that fit, in list order.
    fn visible_where(&self, fits: impl Fn(&Entry) -> bool) -> Vec<JobId> {
        self.order
            .iter()
            .filter(|id| {
                self.jobs
                    .get(id)
                    .is_some_and(|e| e.removing.is_none() && fits(e))
            })
            .copied()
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
        let completed = state == JobState::Completed;
        // One that its queue keeps from starting was only read, or asks its
        // user something: no download has ended with that.
        let has_failed = matches!(state, JobState::Failed { .. }) && !self.queues.holds(entry);
        if completed || has_failed {
            self.timetable.ends().note();
        }
        if completed {
            entry.rec.completed_at = Some(now_ms());
        }
        // It is at its end, or asks its user something and has lost its place.
        entry.is_to_end &= !completed && state != JobState::Paused;
        entry.fresh.state_is(&state, &entry.meta);
        entry.rec.state = state;
        self.save(id, Part::State).await;
        if completed {
            self.drop_work(id).await;
        }
        self.announce(id);
    }
}

fn view(entry: &Entry, queue_position: Option<usize>, timetable: &Timetable) -> JobView {
    let (rec, meta) = (&entry.rec, &entry.meta);
    let scheduled = entry.scheduled(timetable);
    // A job that was under way when the app was killed can have the facts of
    // an earlier failure saved with it.
    let has_failed = matches!(rec.state, JobState::Failed { .. });
    JobView {
        id: rec.id,
        url: rec.url.clone(),
        // The title goes through the rules for filenames, as the link does:
        // a UI may treat a name as a path or print it to a terminal.
        name: (known_name(rec, meta).map(str::to_owned))
            .or_else(|| {
                let title = meta.title.as_ref().or(meta.title_in_list.as_ref());
                title.map(|title| sanitize_filename(title))
            })
            .filter(|name| !name.is_empty())
            .or_else(|| caught::row_name(rec, meta))
            .unwrap_or_else(|| name_from_url(&rec.url)),
        dest: rec.dest.clone(),
        state: rec.state.clone(),
        total: rec.total,
        downloaded: rec.downloaded,
        created_at: rec.created_at,
        details: JobDetails {
            title: meta.title.clone(),
            site: meta.site.clone(),
            host: host_of(&rec.url),
            page_host: caught::page_link(meta).and_then(host_of),
            thumbnail: meta.thumbnail.clone(),
            picture: entry.row.picture.clone(),
            duration_ms: meta.duration_ms,
            format: meta
                .format
                .as_ref()
                .map(|f| f.label.clone())
                .filter(|label| !label.is_empty()),
            format_ids: (meta.format.as_ref()).map_or_else(Vec::new, |f| f.ids.clone()),
            left_out: meta.left_out.clone(),
            failure: meta.failure.filter(|_| has_failed),
            facts: match has_failed {
                true => meta.facts.clone(),
                false => FailureFacts::default(),
            },
            has_room: entry.row.has_room && entry.lacked_room(),
            waits_for_network: entry.waits_for_network(),
            out_of_reach: entry.out_of_reach(),
            fresh_link: offer_of_link(rec, meta, &entry.fresh),
            ranges: entry.ranges(),
            total_is_estimate: entry.is_estimated,
            expected_size: entry.expected_size,
            to_write: entry.to_write.filter(|_| rec.state != JobState::Completed),
            queue: rec.queue,
            queue_position,
            awaiting_choice: entry.awaits_choice(),
            folder: Some(entry.folder().to_owned()),
            keeps_folder: entry.has_begun(),
            playlist: meta.member.as_ref().map(|m| PlaylistPlace {
                title: m.title.clone(),
                index: m.path.last().copied().unwrap_or_default(),
                count: m.count,
                root: Some(m.root),
                path: m.path.clone(),
            }),
            batch: meta.batch,
            completed_at: rec.completed_at,
            scheduled: scheduled.is_some(),
            starts_at: scheduled.and_then(|s| s.starts_at.map(|at| at.saturating_mul(1000))),
            category: entry.category(timetable).map(|one| one.name.clone()),
            same_as: meta.same_as.filter(|_| {
                has_failed && meta.facts.torrent == Some(TorrentProblem::AlreadyInList)
            }),
            torrent: entry.torrent_facts(),
        },
    }
}

/// The answer of an action on many downloads, `refused` of which did not
/// take it.
fn all_or_some(action: &'static str, refused: usize, of: usize) -> Result<(), CoreError> {
    if refused == 0 {
        Ok(())
    } else {
        Err(CoreError::SomeRefused {
            action,
            refused,
            of,
        })
    }
}

/// The host of a link as a person names the site: no `www.` in front.
fn host_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(host.strip_prefix("www.").unwrap_or(host).to_owned())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d.into()).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::Registry;

    use super::*;
    use crate::{AddRequest, CoreHandle};

    /// An actor nobody runs: the test hands it commands one at a time. It
    /// knows no site and no link is fetched, so its jobs go nowhere.
    async fn actor_with_paused_jobs(n: usize) -> (Actor, Vec<JobId>) {
        let mut config = CoreConfig::new(std::env::temp_dir().join("amd-never-written"));
        config.extractors = Registry::new();
        let (events, _) = broadcast::channel(1024);
        let mut actor = Actor::load(config, events).await.unwrap();
        let mut ids = Vec::new();
        for i in 0..n {
            let request = AddRequest {
                paused: true,
                ..AddRequest::new(format!("http://127.0.0.1:9/{i}.bin"))
            };
            ids.push(actor.add(request).await.unwrap());
        }
        (actor, ids)
    }

    async fn pause_all(actor: &mut Actor) -> Result<(), CoreError> {
        let (tx, rx) = oneshot::channel();
        actor.command(Command::PauseAll(tx)).await;
        rx.await.unwrap()
    }

    async fn resume_all(actor: &mut Actor) -> Result<(), CoreError> {
        let (tx, rx) = oneshot::channel();
        actor.command(Command::ResumeAll(tx)).await;
        rx.await.unwrap()
    }

    fn states(actor: &Actor) -> Vec<JobState> {
        actor.views().into_iter().map(|j| j.state).collect()
    }

    #[tokio::test]
    async fn pause_all_pauses_the_others_and_names_how_many_refused() {
        let (mut actor, ids) = actor_with_paused_jobs(4).await;
        // Two wait in the queue, one is being put together after its
        // download (which cannot be interrupted), one is paused already.
        for id in &ids[..2] {
            actor.jobs.get_mut(id).unwrap().rec.state = JobState::Queued;
        }
        actor.jobs.get_mut(&ids[2]).unwrap().rec.state = JobState::Finalizing;

        let answer = pause_all(&mut actor).await;
        assert!(
            matches!(
                answer,
                Err(CoreError::SomeRefused {
                    action: "paused",
                    refused: 1,
                    of: 3
                })
            ),
            "{answer:?}"
        );
        assert_eq!(
            answer.unwrap_err().to_string(),
            "1 of 3 downloads couldn't be paused"
        );
        assert_eq!(
            states(&actor),
            [
                JobState::Paused,
                JobState::Paused,
                JobState::Finalizing,
                JobState::Paused
            ]
        );

        // With nothing left that refuses, it is a plain success again.
        actor.jobs.get_mut(&ids[2]).unwrap().rec.state = JobState::Completed;
        assert!(pause_all(&mut actor).await.is_ok());
    }

    #[tokio::test]
    async fn a_job_that_cannot_start_leaves_its_slot_to_the_next() {
        let (mut actor, ids) = actor_with_paused_jobs(2).await;
        actor.max_active = 1;
        // A selector this version cannot read, as another version of the
        // app might have saved it.
        let first = actor.jobs.get_mut(&ids[0]).unwrap();
        first.meta.selector = Some("b[height<=".into());
        for id in &ids {
            actor.jobs.get_mut(id).unwrap().rec.state = JobState::Queued;
        }

        actor.schedule().await;
        let views = actor.views();
        assert!(
            matches!(&views[0].state, JobState::Failed { reason } if reason.contains("selector")),
            "{:?}",
            views[0].state
        );
        assert_eq!(views[0].details.failure, Some(FailureKind::Other));
        assert_eq!(views[1].state, JobState::Probing);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_download_that_lacked_ffmpeg_goes_on_with_one_when_it_is_resumed() {
        let name = format!("amd-late-ffmpeg-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let (mut actor, ids) = actor_with_paused_jobs(3).await;
        actor.max_active = 1;
        actor.media.set_tools(Tools::of_test(&folder));
        assert!(actor.media.tools().kit().await.lacks_ffmpeg);
        for id in &ids[..2] {
            let failure = Failure::new(FailureKind::NeedsFfmpeg, "needs ffmpeg");
            actor.fail(*id, failure).await;
        }

        // Any other download has no reason to look for it.
        crate::tools::install_ffmpeg(&folder);
        actor.resume(ids[2]).await.unwrap();
        assert!(actor.media.tools().kit().await.lacks_ffmpeg);
        actor.resume(ids[0]).await.unwrap();
        actor.schedule().await;
        assert!(!actor.media.tools().kit().await.lacks_ffmpeg);
        let states = states(&actor);
        assert!(
            matches!(states[1], JobState::Failed { .. }),
            "nothing starts by itself: {states:?}"
        );
        assert_eq!(states[0], JobState::Probing);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ffmpeg_is_looked_for_again_before_the_user_chooses() {
        let name = format!("amd-choice-ffmpeg-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let (mut actor, ids) = actor_with_paused_jobs(1).await;
        actor.media.set_tools(Tools::of_test(&folder));
        assert!(actor.media.tools().kit().await.lacks_ffmpeg);

        crate::tools::install_ffmpeg(&folder);
        let media = actor.media_to_choose_from(ids[0]);
        // Until it is found, a choice is judged by what there was.
        assert!(media.tools().kit_now().unwrap().lacks_ffmpeg);
        assert!(!media.tools().kit().await.lacks_ffmpeg);
        // The choice is judged by the same as the answer.
        assert!(!actor.media.tools().kit_now().unwrap().lacks_ffmpeg);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Where a disk is connected there is often a folder without it too.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_was_on_a_disk_that_went_away_under_its_folder_is_not_lost() {
        use crate::{saved::FileId, torrents::test_dir::TestDir};

        let dir = TestDir::new("away-under-its-folder");
        let dest = dir.join("a.bin");
        let part = part_path(&dest);
        let saved = r#"{"total":4,"etag":null,"last_modified":null,
            "segments":[{"start":0,"end":3,"downloaded":2}]}"#;
        let (mut actor, ids) = actor_with_paused_jobs(1).await;
        actor.max_active = 0;
        let id = ids[0];
        let idle = tokio::spawn(std::future::pending::<()>());

        for (is_same_disk, is_there, downloaded, out_of_reach) in [
            (true, true, 2, None),
            (true, false, 0, None),
            (false, false, 0, Some(2)),
            // It is back, and the system has given it another number.
            (false, true, 2, None),
        ] {
            let case = format!("same disk: {is_same_disk}, file there: {is_there}");
            std::fs::write(&part, "some").unwrap();
            let entry = actor.jobs.get_mut(&id).unwrap();
            entry.rec.dest = Some(dest.clone());
            entry.rec.state = JobState::Downloading;
            entry.rec.downloaded = 2;
            entry.rec.resume = Some(saved.into());
            entry.meta.part = FileId::at(&part);
            entry.meta.released = false;
            entry.home = Home::of(&dest).map(|home| match is_same_disk {
                true => home,
                false => home.elsewhere(),
            });
            entry.run = Some(Run {
                generation: u64::MAX,
                task: idle.abort_handle(),
                phase: Phase::Starting,
                pause_requested: false,
                is_reading: false,
            });
            if !is_there {
                std::fs::remove_file(&part).unwrap();
            }
            let failure = || Failure::new(FailureKind::Network, "nobody there");
            actor.finished(id, Err(failure().into())).await;
            let left = |actor: &Actor| {
                let job = actor.views().remove(0);
                (job.downloaded, job.details.out_of_reach)
            };
            assert_eq!(left(&actor), (downloaded, out_of_reach), "{case}");

            // A run that doesn't get to the folder has no more to say.
            let entry = actor.jobs.get_mut(&id).unwrap();
            entry.rec.state = JobState::Probing;
            entry.run = Some(Run {
                generation: u64::MAX,
                task: idle.abort_handle(),
                phase: Phase::Probing,
                pause_requested: false,
                is_reading: false,
            });
            actor.finished(id, Err(failure().into())).await;
            assert_eq!(left(&actor), (downloaded, out_of_reach), "{case}");
        }
        idle.abort();
    }

    /// Nothing was saved yet, and its partial file is on the disk all the
    /// same. It must not stay there for good.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_partial_file_of_no_use_is_known_until_its_disk_is_back() {
        use crate::{saved::FileId, torrents::test_dir::TestDir};

        let dir = TestDir::new("away-with-nothing");
        let dest = dir.join("a.bin");
        let (part, away) = (part_path(&dest), dir.join("away"));
        let (mut actor, ids) = actor_with_paused_jobs(1).await;
        actor.max_active = 0;
        let id = ids[0];
        let idle = tokio::spawn(std::future::pending::<()>());
        let ends = async |actor: &mut Actor, state, phase| {
            let entry = actor.jobs.get_mut(&id).unwrap();
            entry.rec.state = state;
            entry.run = Some(Run {
                generation: u64::MAX,
                task: idle.abort_handle(),
                phase,
                pause_requested: false,
                is_reading: false,
            });
            let failure = Failure::new(FailureKind::Network, "nobody there");
            actor.finished(id, Err(failure.into())).await;
            let job = actor.views().remove(0);
            assert_eq!(job.downloaded, 0);
            let saved = JobMeta::read(id, actor.jobs[&id].rec.meta.as_deref());
            assert_eq!(saved, actor.jobs[&id].meta);
            job.details.out_of_reach
        };

        std::fs::write(&part, "some").unwrap();
        let entry = actor.jobs.get_mut(&id).unwrap();
        entry.rec.dest = Some(dest.clone());
        entry.meta.part = FileId::at(&part);
        entry.home = Home::of(&dest).map(Home::elsewhere);
        std::fs::rename(&part, &away).unwrap();
        let left = ends(&mut actor, JobState::Downloading, Phase::Starting).await;
        assert_eq!(left, Some(0));
        // Tries that don't get to the folder.
        let left = ends(&mut actor, JobState::Probing, Phase::Probing).await;
        assert_eq!(left, Some(0));
        std::fs::rename(&away, &part).unwrap();
        let left = ends(&mut actor, JobState::Probing, Phase::Probing).await;
        assert_eq!(left, None);
        assert!(!part.exists());
        idle.abort();
    }

    #[tokio::test]
    async fn new_places_are_told_a_few_at_a_time_from_the_front() {
        let (mut actor, ids) = actor_with_paused_jobs(1).await;
        // A run that stays holds the only slot.
        actor.max_active = 1;
        let holding = tokio::spawn(std::future::pending::<()>());
        actor.jobs.get_mut(&ids[0]).unwrap().run = Some(Run {
            generation: u64::MAX,
            task: holding.abort_handle(),
            phase: Phase::Starting,
            pause_requested: false,
            is_reading: false,
        });
        let mut queued = Vec::new();
        for i in 0..500 {
            let request = AddRequest::new(format!("http://127.0.0.1:9/{i}.bin"));
            let id = actor.add(request).await.unwrap();
            actor.is_read(id).await;
            queued.push(id);
        }
        actor.announce_queue();

        let mut events = actor.events.subscribe();
        let mut told = move || {
            let mut told = Vec::new();
            while let Ok(event) = events.try_recv() {
                if let CoreEvent::Changed(j) = event {
                    told.push((j.id, j.details.queue_position));
                }
            }
            told
        };
        // An added job is told its place with the job itself.
        assert_eq!(told(), []);

        actor.remove(queued[0], false).await.unwrap();
        actor.schedule().await;
        let want: Vec<_> = queued[1..].iter().copied().zip((1..).map(Some)).collect();
        assert_eq!(told(), [], "nothing before the tick");
        for part in [&want[..200], &want[200..400], &want[400..], &[]] {
            actor.announce_queue();
            assert_eq!(told(), part);
        }

        // The queue moves again while some have not been told yet: the
        // front is told first, and nobody is told a place that is over.
        actor.remove(queued[1], false).await.unwrap();
        actor.schedule().await;
        actor.announce_queue();
        assert_eq!(told().len(), 200);
        actor.remove(queued[2], false).await.unwrap();
        actor.schedule().await;
        let mut last = HashMap::new();
        for _ in 0..3 {
            actor.announce_queue();
            last.extend(told());
        }
        assert_eq!(told(), []);
        for (i, id) in queued[3..].iter().enumerate() {
            assert_eq!(last.get(id), Some(&Some(i + 1)));
        }
        holding.abort();
    }

    #[tokio::test]
    async fn resume_all_resumes_the_others_and_names_how_many_refused() {
        let (mut actor, ids) = actor_with_paused_jobs(3).await;
        for id in &ids {
            let entry = actor.jobs.get_mut(id).unwrap();
            entry.was_looked_at("file.bin".into());
        }
        // One job's last run has not let go of it yet.
        let lingering = tokio::spawn(std::future::pending::<()>());
        actor.jobs.get_mut(&ids[1]).unwrap().run = Some(Run {
            generation: u64::MAX,
            task: lingering.abort_handle(),
            phase: Phase::Starting,
            pause_requested: false,
            is_reading: false,
        });
        actor.max_active = 1;

        let answer = resume_all(&mut actor).await;
        assert!(
            matches!(
                answer,
                Err(CoreError::SomeRefused {
                    action: "resumed",
                    refused: 1,
                    of: 3
                })
            ),
            "{answer:?}"
        );
        // The slot is held by the lingering run, so the two that were
        // resumed wait in the queue.
        assert_eq!(
            states(&actor),
            [JobState::Queued, JobState::Paused, JobState::Queued]
        );
        lingering.abort();
    }

    #[tokio::test]
    async fn a_shutdown_that_runs_out_of_time_says_so_and_stops_the_core() {
        let (mut actor, ids) = actor_with_paused_jobs(2).await;
        let stuck = tokio::spawn(std::future::pending::<()>());
        actor.set_state(ids[0], JobState::Downloading).await;
        actor.jobs.get_mut(&ids[0]).unwrap().run = Some(Run {
            generation: u64::MAX,
            task: stuck.abort_handle(),
            phase: Phase::Starting,
            pause_requested: false,
            is_reading: false,
        });
        actor.grace = Duration::from_millis(50);
        let (tx, commands) = mpsc::unbounded_channel();
        let handle = CoreHandle {
            tx,
            events: actor.events.clone(),
            closing: actor.closing(),
            sites: actor.sites(),
            cookies: actor.cookies(),
            timer: tokio::runtime::Handle::current(),
            runtime: None,
        };
        let core = tokio::spawn(actor.run(commands));

        // Everyone who asked is told.
        let (first, second) = tokio::join!(handle.shutdown(), handle.shutdown());
        for answer in [first, second] {
            let Err(CoreError::NotSaved(why)) = answer else {
                panic!("{answer:?}");
            };
            assert_eq!(why, "a download did not stop in time");
        }
        core.await.unwrap();
        assert!(matches!(handle.shutdown().await, Err(CoreError::Shutdown)));
    }

    #[tokio::test]
    async fn what_was_asked_of_a_download_holds_when_shutdown_runs_out_of_time() {
        let (mut actor, ids) = actor_with_paused_jobs(3).await;
        let stuck = tokio::spawn(std::future::pending::<()>());
        // Running, told to pause, removed: none of them has stopped.
        for (id, pause_requested) in ids.iter().zip([false, true, true]) {
            actor.set_state(*id, JobState::Downloading).await;
            actor.jobs.get_mut(id).unwrap().run = Some(Run {
                generation: u64::MAX,
                task: stuck.abort_handle(),
                phase: Phase::Starting,
                pause_requested,
                is_reading: false,
            });
        }
        actor.jobs.get_mut(&ids[2]).unwrap().removing = Some(false);

        actor.settle_unstopped().await;
        let saved: Vec<_> = actor.store.list_jobs().await.unwrap();
        let saved: Vec<_> = saved.into_iter().map(|j| (j.id, j.state)).collect();
        assert_eq!(
            saved,
            [
                // Loads as queued next time.
                (ids[0], JobState::Downloading),
                (ids[1], JobState::Paused),
            ]
        );
    }
}
