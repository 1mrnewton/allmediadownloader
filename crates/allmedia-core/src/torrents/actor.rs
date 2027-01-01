//! What the actor does with the jobs that are torrents. This is a part of
//! [`super`], and only here to be with the other files about torrents.
//!
//! Such a job holds its queue slot like any other, by `entry.run`, while it
//! gets its details, checks its files and downloads. Its phase stays
//! [`Phase::Starting`], which says to everybody else: not to be aborted, and
//! without a control. What stops it is in [`Live`]. That is there for as long
//! as the torrent has a task, so also while the job is complete and sends.
//!
//! It waits for its time in [`Torrents::held`] if it is complete, and in the
//! queue if not: see `actor::timetable`.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_engine::sanitize_filename;
use allmedia_settings::{AskQuality, Change, Field};
use allmedia_store::{JobId, JobKind, JobRecord, JobState};
use allmedia_torrent::{
    InfoHash, Magnet, Metainfo,
    peer::Bitfield,
    picker::Priority,
    session::{TorrentHandle, storage_state},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};
use tracing::{info, warn};

use super::{
    Actor, Entry, Phase, Run,
    jobs::REMOVAL,
    save::Part,
    timetable::{expected_name, sort, sort_in},
};
use crate::{
    AddRequest, Ask, Choice, CoreConfig, CoreError, CoreEvent, Failure, JobProgress, Removed,
    Settings,
    choice::Found,
    meta::JobMeta,
    task::Internal,
    torrents::{
        FilePriority, SeedLimit, SeedingEnd, TorrentCommand, TorrentDetails, TorrentFacts,
        TorrentInfo, TorrentLimits, TorrentStage,
        asked::Asked,
        failures,
        hub::{Hub, Wishes},
        kept::Kept,
        limits::OwnLimits,
        place::{self, Mending, Past, Place},
        record::{Marks, Numbers, Origin, Origins, Seeding, TorrentMeta},
        run::{
            End, Event, FileChoice, Go, Last, Looked, Order, Plan, Search, Shared, Step, Taken,
            TorrentTask,
        },
    },
};

/// How often the numbers of a torrent are told.
const TOLD: Duration = Duration::from_secs(1);

const NO_TORRENT: CoreError = CoreError::NotAllowed("this download isn't a torrent");
const NO_DETAILS: CoreError =
    CoreError::NotAllowed("it isn't known yet what is in this torrent; wait until it is");
const CHOOSE_FIRST: CoreError =
    CoreError::NotAllowed("choose which files of this torrent to download first");

/// The torrents of the app.
pub(super) struct Torrents {
    hub: Arc<Hub>,
    live: HashMap<JobId, Live>,
    /// What is in them, as far as somebody has asked.
    known: HashMap<JobId, Arc<Metainfo>>,
    /// Jobs for which somebody looks at the disk before other files are
    /// wanted, and the choices that have come since. Each has its turn, or an
    /// older one could win.
    looks: HashMap<JobId, VecDeque<FileChoice>>,
    /// Complete torrents that go on sending when it is time for that.
    held: HashSet<JobId>,
    /// The speed limits of each alone, for those that have run. The session
    /// keeps them between two runs, while a torrent waits for its choice.
    own: HashMap<JobId, OwnLimits>,
    /// Who waits to hear which file of a torrent stays. That is only known
    /// when the session has closed them and somebody has looked at them.
    leaving: HashMap<JobId, Answer>,
    /// Those whose files are being removed. The job is there until that is
    /// done, but nobody sees it: see [`Entry::removing`].
    going: HashMap<JobId, Going>,
    /// Raised when the core has ended, for whoever still reads files.
    ending: Arc<AtomicBool>,
}

type Answer = oneshot::Sender<Result<Removed, CoreError>>;

/// A removal under way. [`Event::Gone`] tells of its end.
struct Going {
    task: JoinHandle<()>,
    since: Instant,
}

/// A torrent that has a task.
struct Live {
    generation: u64,
    /// Raised to end it. If this goes away, it ends too.
    stop: watch::Sender<bool>,
    shared: Arc<Shared>,
    orders: mpsc::UnboundedSender<Order>,
    handle: Option<TorrentHandle>,
    /// The session has its files. Before that there is only something to say
    /// about the details.
    has_files: bool,
    /// The end is taken back, by the user or because it is time again.
    again: bool,
    told: Instant,
}

impl Live {
    fn stop(&self) {
        self.shared.cancel();
        self.stop.send_replace(true);
    }
}

/// What becomes of a choice of files.
enum Chosen {
    Done,
    /// The session is still to hear of it.
    Ordered(Ordered),
    /// Somebody is to look at the disk first.
    Look(Look),
}

struct Look {
    root: PathBuf,
    metainfo: Arc<Metainfo>,
    /// How the files would be wanted.
    marks: Marks,
    /// Those whose places are to be looked at.
    files: Vec<usize>,
    origins: Origins,
    is_open: bool,
}

struct Ordered {
    orders: mpsc::UnboundedSender<Order>,
    files: Vec<Priority>,
    before: Marks,
}

impl Ordered {
    fn send(self, reply: oneshot::Sender<Result<(), CoreError>>) {
        let order = Order::Files {
            files: self.files,
            before: self.before,
            reply,
        };
        if let Err(mpsc::error::SendError(Order::Files { reply, .. })) = self.orders.send(order) {
            // The run has just ended. The choice is saved for the next.
            let _ = reply.send(Ok(()));
        }
    }
}

fn no_such_file(at: usize) -> CoreError {
    CoreError::InvalidItems(format!("the torrent has no file number {at}"))
}

fn no_file_chosen() -> CoreError {
    CoreError::InvalidItems("choose at least one file of the torrent".into())
}

fn name_of(metainfo: &Metainfo) -> Option<String> {
    let name = place::name_on_disk(metainfo.info())?;
    Some(name.to_string_lossy().into_owned())
}

/// How far a download is, by the bytes of the wanted files. What is missing is
/// counted in whole pieces, and those at the ends of a file have bytes of its
/// neighbours.
fn note_progress(entry: &mut Entry, missing: Option<u64>) {
    if let (Some(missing), Some(total)) = (missing, entry.rec.total) {
        entry.rec.downloaded = total.saturating_sub(missing);
    }
}

impl Torrents {
    pub(super) fn new(
        config: &CoreConfig,
        (net, down): (allmedia_net::Net, allmedia_engine::RateLimiter),
        settings: &Settings,
        itx: mpsc::UnboundedSender<Internal>,
    ) -> Self {
        let kept = match (&config.database, &config.torrents.folder) {
            (Some(_), Some(folder)) => Kept::within(Some(folder.clone())),
            (database, _) => Kept::new(database.as_deref()),
        };
        let hub = Hub::new(config.torrents.clone(), net, down, kept, itx, of(settings));
        let up = settings.limit_upload.bytes_per_second();
        hub.up.set_rate(up.unwrap_or(0));
        Self {
            hub: Arc::new(hub),
            live: HashMap::new(),
            known: HashMap::new(),
            looks: HashMap::new(),
            held: HashSet::new(),
            own: HashMap::new(),
            leaving: HashMap::new(),
            going: HashMap::new(),
            ending: Arc::default(),
        }
    }
}

fn upload_slots(settings: &Settings) -> usize {
    usize::try_from(settings.upload_slots).unwrap_or(usize::MAX)
}

fn of(settings: &Settings) -> Wishes {
    Wishes {
        port: settings.torrent_port,
        find_peers: settings.find_peers,
    }
}

impl Entry {
    /// Complete, and sending or about to.
    pub(super) fn is_seeding(&self) -> bool {
        self.seeding() == Some(Seeding::On)
    }

    pub(super) fn is_seeding_paused(&self) -> bool {
        self.seeding() == Some(Seeding::Paused)
    }

    fn seeding(&self) -> Option<Seeding> {
        let is_complete = self.rec.state == JobState::Completed;
        let meta = self.meta.torrent.as_ref().filter(|_| is_complete)?;
        Some(meta.seeding)
    }

    /// The folder the torrent has its files in.
    fn root(&self) -> Option<PathBuf> {
        let dest = self.rec.dest.as_deref()?;
        dest.parent().map(Path::to_owned)
    }

    pub(super) fn torrent_facts(&self) -> Option<TorrentFacts> {
        let meta = self.meta.torrent.as_ref()?;
        let is_complete = self.rec.state == JobState::Completed;
        let live = self.torrent.as_ref();
        // The total of a torrent is that of its files that are wanted.
        let size = self.rec.total;
        Some(TorrentFacts::of(meta, live, is_complete, size))
    }
}

impl Actor {
    pub(super) fn is_torrent(&self, id: JobId) -> bool {
        let entry = self.jobs.get(&id);
        entry.is_some_and(|entry| entry.meta.torrent.is_some())
    }

    /// The job that has this torrent already.
    fn job_of(&self, info_hash: InfoHash) -> Option<JobId> {
        let has = |entry: &Entry| {
            let meta = entry.meta.torrent.as_ref();
            entry.removing.is_none() && meta.is_some_and(|meta| meta.is(info_hash))
        };
        self.visible_where(has).first().copied()
    }

    /// Whether another job with the same torrent is being removed. Its files
    /// may be open, or about to go.
    fn is_leaving(&self, id: JobId) -> bool {
        let hash_of = |entry: &Entry| Some(entry.meta.torrent.as_ref()?.info_hash.clone());
        let own = self.jobs.get(&id).and_then(hash_of);
        let mut others = self.jobs.values().filter(|e| e.removing.is_some());
        own.is_some() && others.any(|other| other.rec.id != id && hash_of(other) == own)
    }

    // ---- at the start ------------------------------------------------------

    /// Goes on sending what was sent when the app stopped, and forgets what
    /// was kept for jobs that are gone. Those that were being removed when it
    /// was cut off go now.
    pub(super) async fn begin_torrents(&mut self) {
        let jobs = self.jobs.keys().copied().collect();
        self.torrents.hub.kept.tidy(jobs).await;
        let going = &self.torrents.going;
        let left = self
            .jobs
            .values()
            .filter(|e| !going.contains_key(&e.rec.id));
        let removed = left.filter_map(|entry| Some((entry.rec.id, entry.removing?)));
        let removed: Vec<_> = removed.collect();
        for (id, delete_files) in removed {
            info!(%id, "the app was cut off while this torrent was being removed");
            self.purge_torrent(id, delete_files).await;
        }
        if self.config.resume_on_start && self.config.torrents.seeds {
            for id in self.visible_where(Entry::is_seeding) {
                self.send(id).await;
            }
        }
    }

    // ---- the user's times --------------------------------------------------

    /// Has a complete torrent send, now or when it is time.
    async fn send(&mut self, id: JobId) {
        if self.is_out_of_time(id) {
            self.torrents.held.insert(id);
        } else {
            self.run_torrent(id).await;
        }
    }

    /// The times have begun, or there are none any more.
    pub(super) async fn send_again(&mut self) {
        let held = std::mem::take(&mut self.torrents.held);
        for id in self.visible_where(Entry::is_seeding) {
            if !held.contains(&id) {
                continue;
            }
            match self.torrents.live.get_mut(&id) {
                // It is still stopping.
                Some(live) => live.again = true,
                None => self.run_torrent(id).await,
            }
        }
    }

    /// Stops a torrent for which it is not the time. One that downloads goes
    /// back into the queue when it has stopped. One that is to ask its user
    /// something gets its details, as pages are read: see `details_of`.
    /// `false`: it is none, or does nothing.
    pub(super) fn hold_torrent(&mut self, id: JobId) -> bool {
        let entry = self.jobs.get(&id);
        let Some(entry) = entry.filter(|_| self.torrents.live.contains_key(&id)) else {
            return false;
        };
        let is_to_ask = entry.run.is_some() && entry.is_to_ask(&self.timetable);
        if entry.is_seeding() {
            self.torrents.held.insert(id);
        }
        if !is_to_ask {
            self.stop_torrent(id);
        }
        true
    }

    // ---- what the user does ------------------------------------------------

    /// The job for a new torrent, for the caller to put into the list.
    pub(super) fn torrent_job(
        &mut self,
        req: AddRequest,
        asked: &Asked,
        batch: Option<u64>,
    ) -> Result<(JobRecord, JobMeta), CoreError> {
        let (info_hash, url, name) = match asked {
            Asked::Magnet(magnet) => (
                magnet.info_hash(),
                req.url.trim().to_owned(),
                magnet.name().map(sanitize_filename),
            ),
            Asked::File(metainfo) => (
                metainfo.info_hash(),
                metainfo.magnet().to_string(),
                name_of(metainfo),
            ),
        };
        if let Some(other) = self.job_of(info_hash) {
            return Err(CoreError::SameTorrent(other));
        }
        let mut torrent = TorrentMeta::new(info_hash);
        let folder = self.preferences.folder().to_owned();
        // Like every download it goes to the folder of its category, by the
        // name of its file or of its folder.
        let sort_in = (req.dir.is_none()).then(|| sort_in(&self.timetable, &folder));
        let mut rec = JobRecord::new(url, req.dir.unwrap_or(folder));
        rec.kind = JobKind::Torrent;
        rec.headers = req.headers;
        rec.filename = name.filter(|name| !name.is_empty());
        rec.connections = self.preferences.connections();
        if req.paused {
            rec.state = JobState::Paused;
        }
        let mut meta = JobMeta {
            batch,
            ask: req.ask == Ask::Always,
            ask_as_set: req.ask == Ask::AsSet,
            sort_in: sort_in.flatten(),
            ..JobMeta::default()
        };
        let expected = expected_name(&rec, &meta);
        sort(&self.timetable, &meta, &mut rec, &expected);
        if let Asked::File(metainfo) = asked {
            torrent.files = Marks::all(metainfo.info());
            rec.total = Some(torrent.files.size(metainfo.info()));
            if self.asks_about(&meta, &torrent) {
                rec.state = JobState::Paused;
                meta.awaiting_choice = true;
            }
        }
        meta.torrent = Some(torrent);
        rec.meta = meta.to_json();
        Ok((rec, meta))
    }

    /// Keeps the torrent file of a job that is about to be in the list.
    pub(super) async fn keep_torrent(&mut self, id: JobId, asked: Asked) {
        if let Asked::File(metainfo) = asked {
            self.know(id, metainfo.into()).await;
        }
    }

    async fn know(&mut self, id: JobId, metainfo: Arc<Metainfo>) {
        self.torrents.hub.kept.keep_metainfo(id, &metainfo).await;
        self.torrents.known.insert(id, metainfo);
    }

    /// What is in the torrent of a job, if that is known.
    async fn metainfo(&mut self, id: JobId) -> Option<Arc<Metainfo>> {
        if let Some(known) = self.torrents.known.get(&id) {
            return Some(known.clone());
        }
        let metainfo = Arc::new(self.torrents.hub.kept.metainfo(id).await?);
        self.torrents.known.insert(id, metainfo.clone());
        Some(metainfo)
    }

    /// Whether the user is asked which files of the torrent they want.
    fn asks_about(&self, meta: &JobMeta, torrent: &TorrentMeta) -> bool {
        let asks = match meta {
            meta if meta.chosen => AskQuality::Never,
            meta if meta.ask => AskQuality::Always,
            meta if meta.ask_as_set => self.preferences.ask_quality(),
            _ => AskQuality::Never,
        };
        match asks {
            AskQuality::Always => true,
            AskQuality::Playlists => torrent.files.count() > 1,
            AskQuality::Never => false,
        }
    }

    pub(super) async fn pause_torrent(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        let is_complete = entry.rec.state == JobState::Completed;
        if is_complete && !entry.is_seeding() || !is_complete && !entry.rec.state.can_pause() {
            return Err(CoreError::NotAllowed("this download can't be paused now"));
        }
        self.forget_start_now(id).await;
        let entry = self.visible_mut(id)?;
        if is_complete {
            if let Some(torrent) = &mut entry.meta.torrent {
                torrent.seeding = Seeding::Paused;
            }
            self.save_meta(id).await;
            self.stop_torrent(id);
            self.announce(id);
        } else if let Some(run) = &mut entry.run {
            // `Step::Ended` says when it has stopped.
            run.pause_requested = true;
            self.stop_torrent(id);
        } else {
            self.set_state(id, JobState::Paused).await;
        }
        Ok(())
    }

    /// Tells the task of a torrent to end.
    fn stop_torrent(&mut self, id: JobId) {
        if let Some(live) = self.torrents.live.get_mut(&id) {
            live.again = false;
            live.stop();
        }
    }

    /// `None`: this is for the rest of [`Actor::resume`] to do.
    pub(super) async fn resume_torrent(&mut self, id: JobId) -> Option<Result<(), CoreError>> {
        let settings = SeedLimit::of(self.preferences.saved());
        let live = self.torrents.live.get(&id);
        let is_on = live.is_some_and(|live| !*live.stop.borrow());
        // It waits for its time, and only `start_now` changes that.
        let is_held = self.torrents.held.contains(&id) && self.is_out_of_time(id);
        let entry = self.visible_mut(id).ok()?;
        if entry.meta.torrent.is_some() && entry.awaits_choice() {
            return Some(Err(CHOOSE_FIRST));
        }
        let seeding = entry.seeding()?;
        let size = entry.rec.total.unwrap_or(0);
        let torrent = entry.meta.torrent.as_mut()?;
        if seeding == Seeding::On && (is_on || is_held) {
            return Some(Err(CoreError::NotAllowed("this download isn't paused")));
        }
        let limit = torrent.seed_limit.unwrap_or(settings);
        if matches!(seeding, Seeding::Over(_)) {
            // The limit may be a higher one than that which it had reached.
            let beyond = limit.beyond(torrent, size);
            if beyond != limit {
                torrent.seed_limit = Some(beyond);
            }
        }
        torrent.seeding = Seeding::On;
        self.save_meta(id).await;
        match self.torrents.live.get_mut(&id) {
            // It is still stopping.
            Some(live) => live.again = true,
            None => self.send(id).await,
        }
        self.announce(id);
        Some(Ok(()))
    }

    pub(super) async fn choose_files(
        &mut self,
        id: JobId,
        choice: Choice,
    ) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        if !entry.awaits_choice() {
            return Err(super::jobs::NOT_WAITING);
        }
        let torrent = entry.meta.torrent.as_ref().ok_or(NO_TORRENT)?;
        let mut torrent = torrent.clone();
        let folder = match choice {
            // Whatever is thought to be best: that is all of it.
            Choice::Selector(_) => None,
            Choice::Torrent {
                files,
                folder,
                sequential,
                seed_limit,
            } => {
                if let Some(limit) = seed_limit {
                    limit.check()?;
                }
                if let Some(no_file) = files.iter().find(|at| !torrent.files.is_file(**at)) {
                    return Err(no_such_file(*no_file));
                }
                torrent.files = torrent.files.only(&files);
                torrent.sequential = sequential;
                torrent.seed_limit = seed_limit.or(torrent.seed_limit);
                folder
            }
            _ => {
                return Err(CoreError::NotAllowed(
                    "this is a torrent: choose which of its files to download",
                ));
            }
        };
        if torrent.files.wanted().next().is_none() {
            return Err(no_file_chosen());
        }
        if let Some(folder) = folder {
            self.set_folder(id, folder).await?;
        }
        let known = self.metainfo(id).await;
        let entry = self.visible_mut(id)?;
        if let Some(known) = known {
            entry.rec.total = Some(torrent.files.size(known.info()));
        }
        entry.meta.torrent = Some(torrent);
        entry.meta.ask = false;
        entry.meta.ask_as_set = false;
        entry.meta.awaiting_choice = false;
        entry.meta.chosen = true;
        self.save(id, Part::Progress).await;
        self.save_meta(id).await;
        self.set_state(id, JobState::Queued).await;
        Ok(())
    }

    /// Answers with what there is to choose of a torrent.
    pub(super) fn torrent_choices<T: Send + Sync + 'static>(
        &mut self,
        id: JobId,
        make: impl FnOnce(Box<TorrentInfo>) -> T + Send + 'static,
        reply: oneshot::Sender<Result<T, CoreError>>,
    ) {
        let entry = self.visible_mut(id).map(|entry| &*entry);
        let offer = match entry {
            Ok(entry) if entry.awaits_choice() => entry.offer.clone(),
            Ok(_) => {
                let _ = reply.send(Err(super::jobs::NOT_WAITING));
                return;
            }
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let known = self.torrents.known.get(&id).cloned();
        let kept = self.torrents.hub.kept.clone();
        self.look(Some((id, offer)), reply, async move {
            let metainfo = match known {
                Some(known) => Some(known),
                None => kept.metainfo(id).await.map(Arc::new),
            };
            // The next try asks the peers again.
            let metainfo = metainfo.ok_or_else(failures::no_details)?;
            Ok(Found {
                what: make(Box::new(TorrentInfo::of(&metainfo))),
                was_asked: false,
            })
        });
    }

    pub(super) async fn torrent_command(&mut self, command: TorrentCommand) {
        match command {
            TorrentCommand::Details(id, reply) => self.torrent_details(id, reply),
            TorrentCommand::SetFiles(id, files, reply) => {
                self.take_choice(id, FileChoice { files, reply }).await;
            }
            TorrentCommand::SetSequential(id, is_sequential, reply) => {
                let _ = reply.send(self.set_sequential(id, is_sequential).await);
            }
            TorrentCommand::SetLimits(id, limits, reply) => {
                let _ = reply.send(self.set_limits(id, limits).await);
            }
            TorrentCommand::StopSeeding(id, reply) => {
                let _ = reply.send(self.stop_seeding(id).await);
            }
        }
    }

    async fn take_choice(&mut self, id: JobId, choice: FileChoice) {
        match self.torrents.looks.get_mut(&id) {
            Some(waiting) => waiting.push_back(choice),
            None => self.carry_out(id, choice, None).await,
        }
    }

    /// The disk has been looked at for a choice of files.
    async fn looked(&mut self, id: JobId, choice: FileChoice, looked: Result<Looked, Failure>) {
        let waiting = self.torrents.looks.remove(&id).unwrap_or_default();
        if self.shutdown.is_some() {
            return;
        }
        match looked {
            Ok(looked) => self.carry_out(id, choice, Some(looked)).await,
            Err(failure) => {
                let _ = choice.reply.send(Err(CoreError::Failed(failure)));
            }
        }
        for choice in waiting {
            self.take_choice(id, choice).await;
        }
    }

    async fn carry_out(&mut self, id: JobId, choice: FileChoice, looked: Option<Looked>) {
        match self.set_files(id, &choice.files, looked).await {
            Ok(Chosen::Done) => {
                let _ = choice.reply.send(Ok(()));
            }
            Ok(Chosen::Ordered(order)) => order.send(choice.reply),
            Ok(Chosen::Look(look)) => {
                self.torrents.looks.insert(id, VecDeque::new());
                self.look_for(id, choice, look);
                return;
            }
            Err(e) => {
                let _ = choice.reply.send(Err(e));
            }
        }
        self.schedule().await;
    }

    /// Looks at the files of a torrent in a task: that can take long, and the
    /// disk may be one that does not answer.
    fn look_for(&self, id: JobId, choice: FileChoice, look: Look) {
        let kept = self.torrents.hub.kept.clone();
        let itx = self.itx.clone();
        let ending = self.torrents.ending.clone();
        tokio::spawn(async move {
            let saved = kept.resume(id).await;
            let proofs = kept.proofs(id).await;
            let mut origins = look.origins;
            origins.note(&proofs);
            let looked = tokio::task::spawn_blocking(move || {
                let info = look.metainfo.info();
                let saved = storage_state(&saved, info.info_hash()).unwrap_or_default();
                let have = place::pieces(&look.root, info, &saved);
                let past = Past {
                    origins,
                    proofs,
                    saved,
                    is_last: !look.is_open,
                };
                let (root, marks, files) = (&look.root, &look.marks, &look.files);
                let settled =
                    place::settle(root, info, marks, files, &past, &Mending::Refused, &ending);
                let settled = settled.map_err(|refusal| *refusal.failure)?;
                let origins = settled.origins;
                Ok(Looked { origins, have })
            });
            let looked = looked.await.unwrap_or_else(|_| Err(failures::stopped()));
            let _ = itx.send(Internal::Torrent(Event::Looked(id, choice, looked)));
        });
    }

    /// Nothing has changed if this says that the disk is to be looked at first.
    async fn set_files(
        &mut self,
        id: JobId,
        files: &[(usize, FilePriority)],
        looked: Option<Looked>,
    ) -> Result<Chosen, CoreError> {
        let known = self.metainfo(id).await;
        let entry = self.visible_mut(id)?;
        if entry.awaits_choice() {
            return Err(CHOOSE_FIRST);
        }
        let is_complete = entry.rec.state == JobState::Completed;
        let (root, runs) = (entry.root(), entry.run.is_some());
        let has_place = root.is_some();
        let torrent = entry.meta.torrent.as_mut().ok_or(NO_TORRENT)?;
        let known = known.ok_or(NO_DETAILS)?;
        let mut marks = torrent.files.clone();
        for (at, priority) in files {
            match marks.0.get_mut(*at) {
                Some(mark) if torrent.files.is_file(*at) => *mark = mark.set(*priority),
                _ => return Err(no_such_file(*at)),
            }
        }
        if marks.wanted().next().is_none() {
            return Err(no_file_chosen());
        }
        let wants_more = marks.wants_more_than(&torrent.files);
        if let Some(root) = root {
            // What is complete is not written to until it is to be downloaded
            // again. By then the user can have changed any of its files.
            let begins_again = is_complete && wants_more;
            let is_new = |file: &usize| {
                !torrent.files.is_wanted(*file) && torrent.origins.of(*file) == Origin::Unknown
            };
            let is_unsure = |file: &usize| begins_again || is_new(file);
            let files: Vec<usize> = marks.wanted().filter(is_unsure).collect();
            let was_looked_at = |file: &usize| {
                let origins = looked.iter().flat_map(|looked| &looked.origins);
                origins.map(|(at, _)| at).any(|at| at == file)
            };
            // Without a run nobody else counts what there is.
            let is_unknown = looked.is_none() && !runs && (!is_complete || wants_more);
            if is_unknown || !files.iter().all(was_looked_at) {
                return Ok(Chosen::Look(Look {
                    root,
                    metainfo: known,
                    marks,
                    files,
                    origins: torrent.origins.clone(),
                    is_open: torrent.is_open,
                }));
            }
        }
        // Whatever the user has agreed to was about the files as they were
        // wanted then.
        torrent.told.clear();
        let before = std::mem::replace(&mut torrent.files, marks.clone());
        let total = marks.size(known.info());
        entry.rec.total = Some(total);
        let Looked { origins, have } = looked.unwrap_or_default();
        // A file that is there already is found by the check of a new run,
        // and one that is not is made by the storage.
        let is_there = origins.iter().any(|(_, origin)| *origin == Origin::Found);
        if is_complete && !wants_more {
            entry.rec.downloaded = total;
        } else if !runs {
            entry.rec.downloaded = entry.rec.downloaded.min(total);
            let missing = have.map(|have| place::missing(known.info(), &marks, &have));
            note_progress(entry, missing);
        }
        self.save(id, Part::Progress).await;
        self.save_meta(id).await;
        if is_complete && wants_more {
            // Another download, with a place in the queue. If it is sending
            // now, that ends first.
            if let Some(torrent) = self.torrent_mut(id) {
                torrent.seeding = Seeding::On;
            }
            self.save_meta(id).await;
            self.stop_torrent(id);
            self.set_state(id, JobState::Queued).await;
            return Ok(Chosen::Done);
        }
        self.announce(id);
        if runs && (is_there || !has_place) {
            // It goes back into the queue when this run has ended. Without a
            // place for its files it may be looking for one, and for the files
            // that were wanted before.
            self.stop_torrent(id);
            return Ok(Chosen::Done);
        }
        let live = self.torrents.live.get(&id);
        Ok(live.map_or(Chosen::Done, |live| {
            Chosen::Ordered(Ordered {
                orders: live.orders.clone(),
                files: marks.priorities(),
                before,
            })
        }))
    }

    async fn set_sequential(&mut self, id: JobId, is_sequential: bool) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        entry.meta.torrent.as_mut().ok_or(NO_TORRENT)?.sequential = is_sequential;
        self.save_meta(id).await;
        if let Some(live) = self.torrents.live.get(&id) {
            let _ = live.orders.send(Order::Sequential(is_sequential));
        }
        self.announce(id);
        Ok(())
    }

    async fn set_limits(&mut self, id: JobId, limits: TorrentLimits) -> Result<(), CoreError> {
        let general = SeedLimit::of(self.preferences.saved());
        let entry = self.visible_mut(id)?;
        let torrent = entry.meta.torrent.as_mut().ok_or(NO_TORRENT)?;
        limits.check()?;
        torrent.download_limit = limits.download;
        torrent.upload_limit = limits.upload;
        torrent.seed_limit = limits.seeding;
        self.save_meta(id).await;
        if let Some(own) = self.torrents.own.get(&id) {
            own.set(&limits);
        }
        if let Some(live) = self.torrents.live.get(&id) {
            let limit = limits.seeding.unwrap_or(general);
            let _ = live.orders.send(Order::Limit(limit.for_session()));
        }
        self.announce(id);
        Ok(())
    }

    async fn stop_seeding(&mut self, id: JobId) -> Result<(), CoreError> {
        let entry = self.visible_mut(id)?;
        let is_over = matches!(entry.seeding(), None | Some(Seeding::Over(_)));
        let torrent = entry.meta.torrent.as_mut().ok_or(NO_TORRENT)?;
        if is_over {
            return Err(CoreError::NotAllowed("this torrent isn't seeding"));
        }
        torrent.seeding = Seeding::Over(SeedingEnd::Stopped);
        self.save_meta(id).await;
        self.stop_torrent(id);
        self.announce(id);
        Ok(())
    }

    fn torrent_mut(&mut self, id: JobId) -> Option<&mut TorrentMeta> {
        self.jobs.get_mut(&id)?.meta.torrent.as_mut()
    }

    /// Everything about one torrent. Asking the session and looking at the
    /// files is for a task of its own.
    fn torrent_details(
        &mut self,
        id: JobId,
        reply: oneshot::Sender<Result<TorrentDetails, CoreError>>,
    ) {
        let entry = self.visible_mut(id);
        let asked = entry.and_then(|entry| {
            let torrent = entry.meta.torrent.clone().ok_or(NO_TORRENT)?;
            Ok((torrent, entry.root(), entry.rec.filename.clone()))
        });
        let (torrent, root, name) = match asked {
            Ok(asked) => asked,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let known = self.torrents.known.get(&id).cloned();
        let hub = self.torrents.hub.clone();
        let limits = TorrentLimits::of(&torrent);
        let in_force = limits.with(hub.rates(), self.preferences.saved());
        let live = self.torrents.live.get(&id);
        let handle = live.and_then(|live| Some((live.handle.clone()?, live.has_files)));
        tokio::spawn(async move {
            let known = match known {
                Some(known) => Some(known),
                None => hub.kept.metainfo(id).await.map(Arc::new),
            };
            let runs = handle.as_ref().is_some_and(|(_, has_files)| *has_files);
            let have = match &handle {
                Some((handle, true)) => handle.pieces().await.ok().flatten(),
                _ => None,
            };
            let have = match (have, &known, root) {
                (Some(have), ..) => Some(have),
                // It does not run, or its files wait to be checked.
                (None, Some(known), Some(root)) => {
                    let saved = hub.kept.resume(id).await;
                    let known = known.clone();
                    let look = tokio::task::spawn_blocking(move || {
                        let info = known.info();
                        let saved = storage_state(&saved, info.info_hash())?;
                        place::pieces(&root, info, &saved)
                    });
                    look.await.ok().flatten()
                }
                _ => None,
            };
            let mut details = match &known {
                Some(known) => TorrentDetails::of(known, &torrent.files, have.as_ref()),
                None => TorrentDetails::nameless(&torrent.info_hash, name),
            };
            if let Some((handle, _)) = handle
                && (runs || known.is_none())
            {
                let peers = handle.peers().await.unwrap_or_default();
                let trackers = handle.trackers().await.unwrap_or_default();
                details.met(peers, trackers, handle.stats().pieces);
            }
            details.listens_at = hub.address().await;
            details.limits = limits;
            details.in_force = in_force;
            let _ = reply.send(Ok(details));
        });
    }

    /// A setting has changed. Those for the port and the search for peers count
    /// from the next start of the app, if there was a torrent in this one.
    pub(super) fn torrent_setting(&mut self, field: Field) {
        let settings = self.preferences.saved().clone();
        match field {
            Field::LimitUpload => {
                let limit = settings.limit_upload.bytes_per_second();
                self.torrents.hub.up.set_rate(limit.unwrap_or(0));
            }
            Field::SeedRatio | Field::SeedTime => {
                let limit = SeedLimit::of(&settings).for_session();
                for (id, live) in &self.torrents.live {
                    let torrent = self.jobs.get(id).and_then(|e| e.meta.torrent.as_ref());
                    if torrent.is_some_and(|torrent| torrent.seed_limit.is_none()) {
                        let _ = live.orders.send(Order::Limit(limit));
                    }
                }
            }
            Field::UploadSlots => {
                let slots = upload_slots(&settings);
                for live in self.torrents.live.values() {
                    let _ = live.orders.send(Order::UploadSlots(slots));
                }
            }
            Field::TorrentPort | Field::FindPeers => self.torrents.hub.wish(of(&settings)),
            _ => {}
        }
    }

    // ---- a run -------------------------------------------------------------

    /// Starts the download of a job whose turn it is. `false`: that is not
    /// for this to do.
    pub(super) async fn start_torrent(&mut self, id: JobId) -> bool {
        if !self.is_torrent(id) {
            return false;
        }
        if self.torrents.live.contains_key(&id) {
            // Its last run has not ended yet. It is started when it has.
            return true;
        }
        if self.is_leaving(id) {
            // It is started when the other has gone, and finds the files that
            // it leaves.
            return true;
        }
        let known = self.metainfo(id).await;
        let Some(entry) = self.jobs.get(&id) else {
            return true;
        };
        if known.is_none() && Magnet::parse(&entry.rec.url).is_err() {
            // Its torrent file is lost, and has to be fetched again.
            return false;
        }
        self.run_torrent(id).await;
        self.set_state(id, JobState::Probing).await;
        true
    }

    /// Gives a torrent its task, and a job that is not complete the slot.
    async fn run_torrent(&mut self, id: JobId) {
        let metainfo = self.metainfo(id).await;
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let magnet = Magnet::parse(&entry.rec.url).ok();
        let torrent = entry.meta.torrent.as_ref();
        let Some(info_hash) = torrent.and_then(|torrent| torrent.info_hash.parse().ok()) else {
            // Nobody but the app writes it.
            warn!(%id, "the torrent of this download isn't known any more");
            return;
        };
        let generation = self.next_generation;
        self.next_generation += 1;
        let (stop, stopped) = watch::channel(false);
        let (orders, ordered) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared::default());
        let own = self.torrents.own.entry(id).or_default().clone();
        own.set(&torrent.map(TorrentLimits::of).unwrap_or_default());
        let only_seeds = entry.rec.state == JobState::Completed;
        let task = TorrentTask {
            id,
            generation,
            hub: self.torrents.hub.clone(),
            itx: self.itx.clone(),
            info_hash,
            metainfo,
            magnet,
            only_seeds,
            stop: stopped,
            orders: ordered,
            own,
            shared: shared.clone(),
            files: None,
        };
        let task = task.spawn();
        if !only_seeds {
            entry.run = Some(Run {
                generation,
                task,
                phase: Phase::Starting,
                pause_requested: false,
            });
        }
        let live = Live {
            generation,
            stop,
            shared,
            orders,
            handle: None,
            has_files: false,
            again: false,
            told: Instant::now(),
        };
        self.torrents.live.insert(id, live);
        self.torrents.held.remove(&id);
    }

    pub(super) async fn torrent_event(&mut self, event: Event) {
        let (id, generation, step) = match event {
            Event::Port(port) => {
                // Kept, so that a router can be told once.
                let change = Change::TorrentPort(Some(port));
                if let Err(e) = self.change_setting(change).await {
                    warn!("couldn't save the port for torrents: {e}");
                }
                return;
            }
            Event::PortTaken(taken) => {
                return self.tell_conditions(|now| now.taken_port = Some(taken));
            }
            Event::Looked(id, choice, looked) => return self.looked(id, choice, looked).await,
            Event::Gone(id) => return self.torrent_gone(id).await,
            Event::Run {
                id,
                generation,
                step,
            } => (id, generation, step),
        };
        if let Step::Found(metainfo) = step {
            if self.run_mut(id, generation).is_some() {
                self.found_torrent(id, (*metainfo).into()).await;
            }
            return;
        }
        let live = self.torrents.live.get_mut(&id);
        let Some(live) = live.filter(|live| live.generation == generation) else {
            return;
        };
        match step {
            Step::Found(_) => {}
            Step::Details(metainfo, reply) => {
                let go = self.details_of(id, metainfo).await;
                let waits = matches!(go, Go::Wait);
                let _ = reply.send(go);
                if waits {
                    self.schedule().await;
                    self.check_shutdown().await;
                }
            }
            Step::Placed(place, reply) => {
                let taken = self.placed(id, place).await;
                let _ = reply.send(taken);
            }
            Step::Origins(origins, reply) => {
                if let Some(torrent) = self.torrent_mut(id) {
                    torrent.origins = origins;
                }
                self.save_meta(id).await;
                let _ = reply.send(());
            }
            Step::Made(file) => {
                if let Some(torrent) = self.torrent_mut(id) {
                    torrent.origins.set(file, Origin::Made);
                }
            }
            Step::Joined(handle, has_files) => {
                live.handle = Some(handle);
                live.has_files = has_files;
                if has_files {
                    self.torrent_joined(id).await;
                }
            }
            Step::Complete(numbers, have) => self.torrent_complete(id, numbers, have).await,
            Step::Refused(before) => {
                let known = self.metainfo(id).await;
                if let Some(entry) = self.jobs.get_mut(&id)
                    && let Some(torrent) = &mut entry.meta.torrent
                {
                    entry.rec.total = known.map(|known| before.size(known.info()));
                    torrent.files = before;
                }
                self.save_meta(id).await;
                self.announce(id);
            }
            Step::Whole(files) => {
                if let Some(torrent) = self.torrent_mut(id) {
                    torrent.origins.note_whole(files);
                }
            }
            Step::Ended(end, last) => self.torrent_ended(id, end, last).await,
        }
    }

    /// The link of a job has led to a torrent file. The job is a torrent from
    /// now on.
    async fn found_torrent(&mut self, id: JobId, metainfo: Arc<Metainfo>) {
        let info_hash = metainfo.info_hash();
        let other = self.job_of(info_hash).filter(|other| *other != id);
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        let run = entry.run.take();
        let before = entry.meta.torrent.clone();
        let failure = match other {
            Some(other) => {
                entry.meta.same_as = Some(other);
                Some(failures::already_in_list())
            }
            None => before
                .as_ref()
                .filter(|before| !before.is(info_hash) && entry.rec.dest.is_some())
                .map(|_| failures::another_torrent()),
        };
        if entry.removing.is_some() {
            drop(run);
            self.purge(id, false, false).await;
        } else if let Some(failure) = failure {
            self.fail(id, failure).await;
        } else {
            if !before.is_some_and(|before| before.is(info_hash)) {
                entry.meta.torrent = Some(TorrentMeta::new(info_hash));
            }
            self.know(id, metainfo).await;
            self.save_meta(id).await;
            // It is the next in the queue, or waits: `Go` says which.
            self.set_state(id, JobState::Queued).await;
        }
        self.schedule().await;
        self.check_shutdown().await;
    }

    /// It is known what is in a torrent: it starts, or the user is asked.
    async fn details_of(&mut self, id: JobId, metainfo: Arc<Metainfo>) -> Go {
        let is_new = !self.torrents.known.contains_key(&id);
        if is_new {
            self.know(id, metainfo.clone()).await;
        }
        let info = metainfo.info();
        let settings = self.preferences.saved().clone();
        let ask_quality = self.preferences.ask_quality();
        let is_ending = self.shutdown.is_some();
        let is_early = self.is_out_of_time(id);
        let Some(entry) = self.jobs.get_mut(&id) else {
            return Go::Stop;
        };
        let is_stopping = entry.is_stopping() || entry.removing.is_some() || is_ending;
        let Some(torrent) = &mut entry.meta.torrent else {
            return Go::Stop;
        };
        if torrent.files.0.len() != info.files().len() {
            torrent.files = Marks::all(info);
        }
        entry.rec.total = Some(torrent.files.size(info));
        if entry.rec.dest.is_none() {
            entry.rec.filename = name_of(&metainfo).or(entry.rec.filename.take());
            let expected = expected_name(&entry.rec, &entry.meta);
            sort(&self.timetable, &entry.meta, &mut entry.rec, &expected);
            let (dir, name) = (entry.rec.dir.clone(), entry.rec.filename.clone());
            // Only a name to show: the next start finds it out again.
            if let Err(e) = self.store.set_folder(id, dir, name).await {
                warn!(%id, "couldn't save the name of the torrent: {e}");
            }
        }
        self.save(id, Part::Progress).await;
        self.save_meta(id).await;
        let has_run = self.jobs.get(&id).is_some_and(|entry| entry.run.is_some());
        let asks = has_run
            && self.jobs.get(&id).is_some_and(|entry| {
                let torrent = entry.meta.torrent.as_ref();
                entry.rec.dest.is_none()
                    && torrent.is_some_and(|torrent| self.asks_about(&entry.meta, torrent))
            });
        if is_stopping {
            return Go::Stop;
        }
        let Some(entry) = self.jobs.get_mut(&id) else {
            return Go::Stop;
        };
        if is_early && !has_run {
            return Go::Stop;
        }
        // What there was to ask is known now. Before its time it was here for
        // nothing else.
        entry.asked = entry.question(ask_quality);
        entry.has_looked = true;
        if asks || is_early {
            entry.run = None;
            entry.torrent = None;
            entry.meta.awaiting_choice = asks;
            self.torrents.live.remove(&id);
            self.save_meta(id).await;
            let state = match asks {
                true => JobState::Paused,
                false => JobState::Queued,
            };
            self.set_state(id, state).await;
            return Go::Wait;
        }
        self.announce(id);
        let search = self.search(id);
        let Some(entry) = self.jobs.get(&id) else {
            return Go::Stop;
        };
        let Some(torrent) = &entry.meta.torrent else {
            return Go::Stop;
        };
        let limit = torrent.seed_limit.unwrap_or(SeedLimit::of(&settings));
        Go::Start(Box::new(Plan {
            origins: torrent.origins.clone(),
            was_cut_off: torrent.is_open,
            mending: Mending::Asks(torrent.told.clone()),
            marks: torrent.files.clone(),
            sequential: torrent.sequential,
            limit: limit.for_session(),
            upload_slots: upload_slots(&settings),
            root: entry.root(),
            has_begun: entry.rec.downloaded > 0,
            search,
        }))
    }

    fn search(&self, id: JobId) -> Search {
        let folder = self.jobs.get(&id).map(|entry| entry.rec.dir.clone());
        let others = self.dests_of_others(id, false);
        Search {
            folder: folder.unwrap_or_default(),
            others: others.into_iter().map(Path::to_owned).collect(),
        }
    }

    /// Gives a torrent the place it has found, unless something has changed
    /// since it looked.
    async fn placed(&mut self, id: JobId, place: Place) -> Taken {
        let search = self.search(id);
        // Other files may be wanted now than it has looked for.
        let is_told = |live: &Live| *live.stop.borrow();
        let is_ending = self.shutdown.is_some() || self.torrents.live.get(&id).is_some_and(is_told);
        let Some(entry) = self.jobs.get_mut(&id) else {
            return Taken::Stop;
        };
        if is_ending || entry.is_stopping() || entry.removing.is_some() {
            return Taken::Stop;
        }
        let is_there = match place.is_apart {
            true => place.root.parent() == Some(&*search.folder),
            false => place.root == search.folder,
        };
        if !is_there || search.others.contains(&place.dest) {
            return Taken::Again(search);
        }
        let name = place.dest.file_name().map(|n| n.to_string_lossy().into());
        entry.rec.filename = name.or(entry.rec.filename.take());
        if let Some(torrent) = &mut entry.meta.torrent {
            torrent.origins = place.origins(&torrent.files);
            torrent.is_apart = place.is_apart;
            torrent.folders = place.folders;
        }
        entry.rec.dest = Some(place.dest);
        self.save_meta(id).await;
        self.save(id, Part::Destination).await;
        self.announce(id);
        Taken::No
    }

    /// The session has a torrent with its files, and may write.
    async fn torrent_joined(&mut self, id: JobId) {
        let entry = self.jobs.get_mut(&id).filter(|entry| entry.run.is_some());
        let Some(entry) = entry.filter(|entry| entry.removing.is_none()) else {
            return;
        };
        if let Some(torrent) = &mut entry.meta.torrent {
            torrent.is_open = true;
            // It was agreed to once.
            torrent.told.clear();
        }
        self.save_meta(id).await;
        self.set_state(id, JobState::Downloading).await;
    }

    async fn torrent_complete(&mut self, id: JobId, numbers: Numbers, have: Bitfield) {
        let known = self.metainfo(id).await;
        let entry = self.jobs.get_mut(&id).filter(|e| e.removing.is_none());
        let (Some(entry), Some(known)) = (entry, known) else {
            return;
        };
        let Some(torrent) = &mut entry.meta.torrent else {
            return;
        };
        // The session is still to hear that more files are wanted, and says
        // this once more when it has those.
        if place::missing(known.info(), &torrent.files, &have) > 0 {
            return;
        }
        // Without a run it was complete before.
        let Some(run) = entry.run.take() else {
            return;
        };
        let total = torrent.files.size(known.info());
        (entry.rec.total, entry.rec.downloaded) = (Some(total), total);
        // A pause that came while the last piece was written holds: the
        // session is about to stop.
        torrent.seeding = match run.pause_requested {
            _ if !self.config.torrents.seeds => Seeding::Over(SeedingEnd::Stopped),
            true => Seeding::Paused,
            false => Seeding::On,
        };
        torrent.note(numbers);
        torrent.origins.note_whole(torrent.files.wanted());
        if let Some(live) = self.torrents.live.get_mut(&id) {
            // The user has taken a pause back that the task has heard of.
            live.again |= !run.pause_requested && *live.stop.borrow();
        }
        self.save(id, Part::Progress).await;
        self.save_meta(id).await;
        self.set_state(id, JobState::Completed).await;
        self.follow(id).await;
        // That the user has started it was for the download.
        self.forget_start_now(id).await;
        if self.is_out_of_time(id) {
            self.hold_torrent(id);
        }
        self.schedule().await;
        self.check_shutdown().await;
    }

    async fn torrent_ended(&mut self, id: JobId, end: End, last: Last) {
        let known = self.metainfo(id).await;
        let live = self.torrents.live.remove(&id);
        let is_ending = self.shutdown.is_some();
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.torrent = None;
        let run = entry.run.take();
        if let Some(torrent) = &mut entry.meta.torrent {
            torrent.origins.note_end(&last.files);
            if let End::Failed(_) = &end {
                torrent.told = last.told;
            }
        }
        if let Some(numbers) = last.numbers {
            if let Some(torrent) = &mut entry.meta.torrent {
                torrent.note(numbers);
                torrent.is_open = false;
            }
            // Counted anew: the session may not have heard of the last choice
            // of files.
            if run.is_some()
                && numbers.missing.is_some()
                && let (Some(torrent), Some(known)) = (&entry.meta.torrent, &known)
                && let Some(have) = &last.files.have
            {
                let missing = place::missing(known.info(), &torrent.files, have);
                note_progress(entry, Some(missing));
            }
        }
        if let Some(delete_files) = entry.removing {
            self.purge(id, delete_files, false).await;
        } else if let Some(run) = run {
            self.save(id, Part::Progress).await;
            self.save_meta(id).await;
            match end {
                End::Failed(failure) => {
                    info!(%id, kind = ?failure.kind, "torrent failed: {failure}");
                    self.fail(id, failure).await;
                }
                // Stopped by a shutdown, or by a pause that was taken back.
                _ if !run.pause_requested => self.set_state(id, JobState::Queued).await,
                _ => self.set_state(id, JobState::Paused).await,
            }
        } else if entry.rec.state == JobState::Completed {
            let torrent = entry.meta.torrent.as_mut();
            let is_on = torrent.as_ref().is_some_and(|t| t.seeding == Seeding::On);
            // It was stopped, and is to go on after all. If it has given
            // enough, the next run finds that out.
            let is_again = live.is_some_and(|live| live.again);
            match end {
                End::Over(end) if is_on && !is_again => {
                    info!(%id, ?end, "the torrent has stopped sending");
                    if let Some(torrent) = torrent {
                        torrent.seeding = Seeding::Over(end);
                    }
                    self.forget_start_now(id).await;
                    self.save_meta(id).await;
                    self.announce(id);
                }
                End::Failed(failure) if is_on => {
                    info!(%id, kind = ?failure.kind, "torrent failed: {failure}");
                    // The download had ended long before, and nobody is to
                    // hear that everything has finished because of this.
                    let ends = std::mem::take(self.timetable.ends());
                    self.fail(id, failure).await;
                    *self.timetable.ends() = ends;
                }
                _ => {
                    self.save_meta(id).await;
                    if is_on && is_again && !is_ending {
                        self.send(id).await;
                    }
                    self.announce(id);
                }
            }
        } else {
            // More files are wanted of one that was sending.
            self.save_meta(id).await;
        }
        self.schedule().await;
        self.check_shutdown().await;
    }

    // ---- removal and the end -----------------------------------------------

    /// Lets the session close the files of a torrent that is removed.
    /// `false`: it has none open.
    pub(super) async fn remove_torrent(&mut self, id: JobId, delete_files: bool) -> bool {
        let Some(live) = self.torrents.live.get(&id) else {
            return false;
        };
        if delete_files {
            live.shared.let_files_go();
        }
        self.stop_torrent(id);
        self.note_removal(id, delete_files).await;
        self.emit(CoreEvent::Removed(id));
        true
    }

    /// Takes a torrent off the list for good, and saves that: whatever becomes
    /// of the app until its files have gone, it does not come back.
    async fn note_removal(&mut self, id: JobId, delete_files: bool) {
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.removing = Some(delete_files);
        if let Some(torrent) = &mut entry.meta.torrent {
            torrent.removing = Some(delete_files);
        }
        self.save_meta(id).await;
    }

    /// Has the removal that comes next answered when the files have gone, if
    /// it is one that nobody else can answer: to find out which ones stay can
    /// take long, and the actor doesn't wait for it. Or gives the answer back.
    /// So it does for a download that runs: it is only told to stop. And for
    /// one that sends, if its files are to stay.
    pub(super) fn answer_when_gone(
        &mut self,
        id: JobId,
        delete_files: bool,
        answer: Answer,
    ) -> Option<Answer> {
        // For one that is being removed already there is an error.
        let entry = self.jobs.get(&id).filter(|entry| entry.removing.is_none());
        let is_leaving = entry.is_some_and(|entry| {
            let is_complete = entry.rec.state == JobState::Completed;
            let is_live = entry.run.is_some() || self.torrents.live.contains_key(&id);
            entry.meta.torrent.is_some() && (is_complete && delete_files || !is_live)
        });
        if !is_leaving {
            return Some(answer);
        }
        self.torrents.leaving.insert(id, answer);
        None
    }

    /// [`Actor::purge`] for a torrent. Its files are looked at and removed in
    /// a task, and the job goes when that is done. Until then nobody adds the
    /// same torrent again, which would find files that are about to go, and no
    /// other job gets its place.
    ///
    /// If the app is cut off meanwhile, the next start begins anew with it. Of
    /// the files that are left then, one can stay that is the torrent's: if the
    /// others that it shared a piece with have gone already, and it has changed
    /// since the state was saved, its bytes can't be held against anything.
    pub(super) async fn purge_torrent(&mut self, id: JobId, delete_files: bool) {
        if let Some(live) = self.torrents.live.remove(&id) {
            live.stop();
        }
        let known = self.torrents.known.remove(&id);
        self.torrents.held.remove(&id);
        self.torrents.own.remove(&id);
        let answer = self.torrents.leaving.remove(&id);
        // Before the first file goes.
        self.note_removal(id, delete_files).await;
        let Some(entry) = self.jobs.get_mut(&id) else {
            return;
        };
        entry.run = None;
        let Some(torrent) = &entry.meta.torrent else {
            return;
        };
        let hub = self.torrents.hub.clone();
        let info_hash = torrent.info_hash.parse::<InfoHash>().ok();
        let mut origins = torrent.origins.clone();
        let folders = torrent.folders.clone();
        let (is_apart, is_open) = (torrent.is_apart, torrent.is_open);
        let root = entry.root();
        let ending = self.torrents.ending.clone();
        let itx = self.itx.clone();
        let remove = async move {
            let mut left = None;
            if let Some(info_hash) = info_hash {
                hub.forget(info_hash).await;
            }
            let known = match known {
                Some(known) => Some(known),
                None => hub.kept.metainfo(id).await.map(Arc::new),
            };
            if let (Some(root), Some(known)) = (root, known) {
                let state = hub.kept.resume(id).await;
                let proofs = hub.kept.proofs(id).await;
                origins.note(&proofs);
                let past = Past {
                    origins,
                    proofs,
                    saved: storage_state(&state, known.info_hash()).unwrap_or_default(),
                    is_last: !is_open,
                };
                let removal = place::Removal {
                    info: known.info().clone(),
                    root,
                    past,
                    is_apart,
                    folders,
                    all: delete_files,
                };
                #[cfg(test)]
                let mut removals = hub.kept.removals.lock().await;
                let run = tokio::task::spawn_blocking(move || removal.run(&ending));
                left = run.await.ok().flatten();
                #[cfg(test)]
                {
                    *removals += 1;
                }
            }
            if let Some(left) = &left {
                info!(%id, "{} is not as the torrent has left it: it stays", left.display());
            }
            if let Some(answer) = answer {
                let _ = answer.send(Ok(Removed { left }));
            }
            let _ = itx.send(Internal::Torrent(Event::Gone(id)));
        };
        let going = Going {
            task: tokio::spawn(remove),
            since: Instant::now(),
        };
        self.torrents.going.insert(id, going);
    }

    /// The files of a torrent that was removed are dealt with.
    async fn torrent_gone(&mut self, id: JobId) {
        // If not, the core has given up on it.
        if self.torrents.going.remove(&id).is_none() {
            return;
        }
        self.forget_removed(id).await;
        self.schedule().await;
        self.check_shutdown().await;
    }

    async fn forget_removed(&mut self, id: JobId) {
        self.jobs.remove(&id);
        self.order.retain(|job| *job != id);
        self.save(id, Part::Removal).await;
        // Last of all: if the app is cut off before that, the next start does
        // it. The other way round it would find a job without its torrent.
        self.torrents.hub.kept.forget(id).await;
    }

    /// Tells all torrents to stop.
    pub(super) fn stop_torrents(&mut self) {
        for live in self.torrents.live.values() {
            live.stop();
        }
    }

    /// Whether one of them has a task, or files that are being removed.
    pub(super) fn has_live_torrents(&self) -> bool {
        !self.torrents.live.is_empty() || !self.torrents.going.is_empty()
    }

    /// Time is up. A torrent that was sending when it was removed has no run
    /// to say so.
    pub(super) async fn settle_torrents(&mut self) {
        let going = &self.torrents.going;
        let is_left = |entry: &&Entry| {
            let has_run = entry.run.is_some() || going.contains_key(&entry.rec.id);
            entry.meta.torrent.is_some() && !has_run
        };
        let left = self.jobs.values().filter(is_left);
        let left = left.filter_map(|entry| Some((entry.rec.id, entry.removing?)));
        for (id, delete_files) in left.collect::<Vec<_>>() {
            self.purge_torrent(id, delete_files).await;
        }
    }

    pub(super) async fn end_torrents(&mut self) {
        // Some may have begun only because time is up.
        let mut going = std::mem::take(&mut self.torrents.going);
        let begun = going.values().map(|going| going.since).max();
        let patience = begun.map_or(Duration::ZERO, |begun| {
            REMOVAL.saturating_sub(begun.elapsed())
        });
        let _ = tokio::time::timeout(patience, all_gone(&mut going)).await;
        self.torrents.ending.store(true, Ordering::Relaxed);
        self.torrents.hub.stop().await;
        // Now they read no more, and what they can't tell about stays.
        let _ = tokio::time::timeout(REMOVAL, all_gone(&mut going)).await;
        // One that the user has removed must not come back.
        for id in going.into_keys() {
            self.forget_removed(id).await;
        }
    }

    // ---- progress ----------------------------------------------------------

    /// Takes in how the torrents are, and adds those that download to what is
    /// told now.
    pub(super) fn torrent_progress(&mut self, batch: &mut Vec<JobProgress>) {
        let mut news = Vec::new();
        for (id, live) in &mut self.torrents.live {
            let (Some(entry), Some(handle)) = (self.jobs.get_mut(id), &live.handle) else {
                continue;
            };
            if entry.removing.is_some() {
                continue;
            }
            let stats = handle.stats();
            let facts = TorrentFacts::live(&stats, live.shared.trouble());
            let numbers = Numbers::of(&stats);
            let is_checking = matches!(facts.stage, TorrentStage::Checking { .. });
            if entry.run.is_some() && live.has_files {
                if !is_checking {
                    note_progress(entry, numbers.missing);
                }
                let left = numbers.missing.filter(|_| stats.down_speed > 0);
                if entry.is_told {
                    batch.push(JobProgress {
                        id: *id,
                        downloaded: entry.rec.downloaded,
                        total: entry.rec.total,
                        speed: stats.down_speed,
                        connections: u16::try_from(stats.peers).unwrap_or(u16::MAX),
                        eta_secs: left.map(|left| left.div_ceil(stats.down_speed.max(1))),
                        ranges: None,
                    });
                }
            }
            let told = entry.torrent.as_ref();
            let is_news = told.is_none_or(|told| facts.is_other_than(told));
            let is_due = live.told.elapsed() >= TOLD && told != Some(&facts);
            if is_news || is_due {
                live.told = Instant::now();
                entry.torrent = Some(facts);
                news.push(*id);
            }
        }
        for id in news {
            self.announce(id);
        }
    }

    /// Writes down how far the torrents are.
    pub(super) async fn save_torrents(&mut self) {
        let live: Vec<JobId> = self.torrents.live.keys().copied().collect();
        for id in live {
            let handle = self.torrents.live.get(&id).filter(|live| live.has_files);
            let handle = handle.and_then(|live| live.handle.clone());
            let (Some(entry), Some(handle)) = (self.jobs.get_mut(&id), handle) else {
                continue;
            };
            let numbers = Numbers::of(&handle.stats());
            if numbers.missing.is_none() {
                continue;
            }
            if let Some(torrent) = &mut entry.meta.torrent {
                torrent.note(numbers);
            }
            if entry.run.is_some() {
                self.save(id, Part::Progress).await;
            }
            self.save_meta(id).await;
        }
    }
}

/// Waits for those that are not at their end yet.
async fn all_gone(going: &mut HashMap<JobId, Going>) {
    for going in going.values_mut() {
        if !going.task.is_finished() {
            let _ = (&mut going.task).await;
        }
    }
}

#[cfg(test)]
#[path = "actor_tests.rs"]
mod tests;
