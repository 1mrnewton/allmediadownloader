//! The life of a torrent in the session, in a task of its own.
//!
//! One run goes from the job's turn in the queue, over its completion, to the
//! end of the sending: the queue slot is given back in the middle of it. The
//! task is never aborted. It is told to stop, and then it lets the session
//! close the files and keeps what that says about them.
//!
//! What the actor decides it is asked for: whether the torrent starts
//! ([`Step::Details`]) and whether it can have its place ([`Step::Placed`]).

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_store::JobId;
use allmedia_torrent::{
    InfoHash, Magnet, Metainfo,
    peer::Bitfield,
    picker::Priority,
    session::{
        DetailsSearch, Enough, Error, SeedLimit, TorrentHandle, TorrentRequest, TorrentState,
        storage_state,
    },
    storage::{DiskStorage, Note, Owners, Storage},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::{AbortHandle, JoinSet},
    time::{MissedTickBehavior, interval},
};
use tracing::{error, warn};

use super::{
    facts::{FilePriority, SeedingEnd, TorrentTrouble, all_refuse},
    failures,
    hub::Hub,
    kept::Kept,
    limits::OwnLimits,
    place::{self, Mending, Past, Place, Refusal},
    record::{Marks, Numbers, OnDisk, Origin, Origins, Proof, Proofs, Told},
};
use crate::{
    CoreError, Failure, FailureKind, TakenPort, failure::CRASHED, source::raised, task::Internal,
};

/// How often the task looks how things are.
const LOOK: Duration = Duration::from_secs(1);

/// How often the state of the files is saved. After a crash only what was
/// written since then is checked.
const SAVE: Duration = Duration::from_secs(60);

/// Files that the user wants or does not want any more, and who waits to hear
/// that this is so.
pub(crate) struct FileChoice {
    pub(crate) files: Vec<(usize, FilePriority)>,
    pub(crate) reply: oneshot::Sender<Result<(), CoreError>>,
}

/// What the disk says before other files are wanted.
#[derive(Default)]
pub(crate) struct Looked {
    /// Of the files that were to be looked at.
    pub(crate) origins: Vec<(usize, Origin)>,
    /// The pieces that are there, as far as that is known.
    pub(crate) have: Option<Bitfield>,
}

/// What the actor hears of torrents.
pub(crate) enum Event {
    /// Somebody has looked at the disk for a choice of files.
    Looked(JobId, FileChoice, Result<Looked, Failure>),
    /// The files of a torrent that was removed have gone, or stay.
    Gone(JobId),
    /// This port was chosen, and is to be kept.
    Port(u16),
    /// The one of the settings could not be had.
    PortTaken(TakenPort),
    Run {
        id: JobId,
        /// Of an earlier run it is no news any more.
        generation: u64,
        step: Step,
    },
}

pub(crate) enum Step {
    /// The link of an ordinary job leads to this torrent. The run is over: no
    /// other message follows.
    Found(Box<Metainfo>),
    /// It is known what is in the torrent.
    Details(Arc<Metainfo>, oneshot::Sender<Go>),
    /// Where its files could go.
    Placed(Place, oneshot::Sender<Taken>),
    /// It is about to write, and this is what is at the places of the files.
    Origins(Origins, oneshot::Sender<()>),
    /// The storage has made this file. That is in the list of [`Kept`] too.
    ///
    /// [`Kept`]: super::kept::Kept
    Made(usize),
    /// The session has it. `true`: with its files, and not only to ask what
    /// they are.
    Joined(TorrentHandle, bool),
    /// All files that the session knows to be wanted are complete, with these
    /// pieces. It goes on, and sends.
    Complete(Numbers, Bitfield),
    /// The files that were wanted last can't be had. These were wanted
    /// before.
    Refused(Marks),
    /// These files are complete, whatever becomes of the others.
    Whole(Vec<usize>),
    /// The last message.
    Ended(End, Last),
}

/// How things are at the end of a run.
#[derive(Debug, Default)]
pub(crate) struct Last {
    /// `None` if the session never had the files.
    pub(crate) numbers: Option<Numbers>,
    pub(crate) files: OnDisk,
    /// The files that the next run may mend, if the user tries again.
    pub(crate) told: Told,
}

/// Whether a torrent starts.
pub(crate) enum Go {
    Start(Box<Plan>),
    /// The user is to choose its files first. The run is over.
    Wait,
    Stop,
}

/// How a torrent is downloaded.
pub(crate) struct Plan {
    pub(crate) marks: Marks,
    pub(crate) sequential: bool,
    pub(crate) limit: SeedLimit,
    pub(crate) upload_slots: usize,
    /// Its place, if it has one.
    pub(crate) root: Option<PathBuf>,
    /// What is known about the files in there, without what a run has noted
    /// that was cut off.
    pub(crate) origins: Origins,
    /// Such a run was the last.
    pub(crate) was_cut_off: bool,
    /// Which files that were complete and have changed it may write to.
    pub(crate) mending: Mending,
    /// Something of it was there at the end of the last run.
    pub(crate) has_begun: bool,
    pub(crate) search: Search,
}

/// Where a place is looked for.
pub(crate) struct Search {
    pub(crate) folder: PathBuf,
    /// The places of the other jobs.
    pub(crate) others: Vec<PathBuf>,
}

/// Whether a place is free.
pub(crate) enum Taken {
    No,
    /// Another job has got it, or the job goes to another folder.
    Again(Search),
    Stop,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum End {
    /// Somebody wanted it to.
    Stopped,
    /// It was complete, and does not send any more.
    Over(SeedingEnd),
    Failed(Failure),
}

/// What is asked of a torrent that runs.
pub(crate) enum Order {
    Files {
        files: Vec<Priority>,
        /// For the case that it can't be done.
        before: Marks,
        reply: oneshot::Sender<Result<(), CoreError>>,
    },
    Sequential(bool),
    Limit(SeedLimit),
    UploadSlots(usize),
}

/// What the task and the actor both see.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// Ends the reading of files: that is on a thread that can't be told
    /// otherwise.
    cancel: AtomicBool,
    /// Its files are deleted next: nothing more is to be written to them.
    files_go: watch::Sender<bool>,
    trouble: Mutex<Option<TorrentTrouble>>,
}

impl Shared {
    pub(crate) fn trouble(&self) -> Option<TorrentTrouble> {
        *self.trouble.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_trouble(&self, trouble: Option<TorrentTrouble>) {
        *self.trouble.lock().unwrap_or_else(PoisonError::into_inner) = trouble;
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// To be said before the task is told to stop, unless it was told so
    /// before: then it still hears of this.
    pub(crate) fn let_files_go(&self) {
        self.files_go.send_replace(true);
    }

    pub(crate) fn do_files_go(&self) -> bool {
        *self.files_go.borrow()
    }
}

pub(crate) struct TorrentTask {
    pub(crate) id: JobId,
    pub(crate) generation: u64,
    pub(crate) hub: Arc<Hub>,
    pub(crate) itx: mpsc::UnboundedSender<Internal>,
    pub(crate) info_hash: InfoHash,
    /// What is in it, if that is known already.
    pub(crate) metainfo: Option<Arc<Metainfo>>,
    /// The link it came with.
    pub(crate) magnet: Option<Magnet>,
    /// The job is complete: files that are missing now are not downloaded
    /// again.
    pub(crate) only_seeds: bool,
    /// Raised to end the run.
    pub(crate) stop: watch::Receiver<bool>,
    pub(crate) orders: mpsc::UnboundedReceiver<Order>,
    /// The speed limits of this torrent alone. The actor changes them.
    pub(crate) own: OwnLimits,
    pub(crate) shared: Arc<Shared>,
    /// Once it has a place for them.
    pub(crate) files: Option<Files>,
}

/// The files of a run.
#[derive(Clone)]
pub(crate) struct Files {
    root: PathBuf,
    metainfo: Arc<Metainfo>,
    /// As long as this is missing nothing was written.
    storage: Option<Arc<DiskStorage>>,
}

/// A torrent that the session has with its files.
struct Joined {
    handle: TorrentHandle,
    storage: Arc<DiskStorage>,
}

/// Why a run ends before the torrent has begun.
enum Before {
    /// The job waits for its user, and the actor knows.
    Waits,
    Ends(End),
    /// The user is to say something about the files.
    Refused(Refusal),
}

impl From<Refusal> for Before {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<Failure> for Before {
    fn from(failure: Failure) -> Self {
        Self::Ends(End::Failed(failure))
    }
}

const STOPPED: Before = Before::Ends(End::Stopped);

impl TorrentTask {
    /// Runs it in a task of its own. The handle is for a core that has given
    /// up waiting.
    pub(crate) fn spawn(self) -> AbortHandle {
        let (id, generation, itx) = (self.id, self.generation, self.itx.clone());
        let (hub, info_hash) = (self.hub.clone(), self.info_hash);
        let task = tokio::spawn(self.run());
        let abort = task.abort_handle();
        tokio::spawn(async move {
            if let Err(e) = task.await
                && e.is_panic()
            {
                error!(%id, "the task of a torrent crashed: {e}");
                hub.forget(info_hash).await;
                let failure = Failure::new(FailureKind::Internal, CRASHED);
                let step = Step::Ended(End::Failed(failure), Last::default());
                let _ = itx.send(Internal::Torrent(Event::Run {
                    id,
                    generation,
                    step,
                }));
            }
        });
        abort
    }

    fn tell(&self, step: Step) {
        let _ = self.itx.send(Internal::Torrent(Event::Run {
            id: self.id,
            generation: self.generation,
            step,
        }));
    }

    /// Asks the actor. `None` if it is gone.
    async fn ask<T>(&self, step: impl FnOnce(oneshot::Sender<T>) -> Step) -> Option<T> {
        let (reply, answer) = oneshot::channel();
        self.tell(step(reply));
        answer.await.ok()
    }

    async fn run(mut self) {
        let (ending, ended) = oneshot::channel::<()>();
        let flushing = tokio::spawn(self.hub.kept.clone().keep_flushing(self.id, ended));
        let begun = self.begin().await;
        let mut told = Told::new();
        let (end, numbers) = match begun {
            Ok(joined) => {
                let (end, numbers) = self.mind(joined).await;
                (end, Some(numbers))
            }
            Err(before) => {
                let end = match before {
                    Before::Waits => return,
                    Before::Ends(end) => end,
                    Before::Refused(refusal) => {
                        told = refusal.told;
                        End::Failed(*refusal.failure)
                    }
                };
                self.hub.forget(self.info_hash).await;
                // Whatever went wrong while it was being stopped, or because
                // of that.
                let is_stopped = *self.stop.borrow();
                (if is_stopped { End::Stopped } else { end }, None)
            }
        };
        self.orders.close();
        while let Ok(order) = self.orders.try_recv() {
            if let Order::Files { reply, .. } = order {
                // It is saved with the job, and holds for its next run.
                let _ = reply.send(Ok(()));
            }
        }
        let files = look(self.files.clone()).await;
        // Nobody writes to the files any more, so there are no more notes.
        drop(ending);
        let _ = flushing.await;
        let last = Last {
            numbers,
            files,
            told,
        };
        self.tell(Step::Ended(end, last));
    }

    /// Everything until the session has the torrent and its files.
    async fn begin(&mut self) -> Result<Joined, Before> {
        let known = match self.metainfo.take() {
            Some(metainfo) => Some(metainfo),
            None => self.hub.kept.metainfo(self.id).await.map(Arc::new),
        };
        let metainfo = match known.filter(|known| known.info_hash() == self.info_hash) {
            Some(metainfo) => metainfo,
            None => self.details().await?,
        };
        let plan = match self
            .ask(|reply| Step::Details(metainfo.clone(), reply))
            .await
        {
            Some(Go::Start(plan)) => *plan,
            Some(Go::Wait) => return Err(Before::Waits),
            Some(Go::Stop) | None => return Err(STOPPED),
        };
        let (root, resume, past) = self.place(&metainfo, &plan).await?;
        let past = self.settle(&metainfo, &plan, &root, past).await?;
        let mut files = Files {
            root: root.clone(),
            metainfo: metainfo.clone(),
            storage: None,
        };
        self.files = Some(files.clone());
        let storage = self.storage(&metainfo, &plan, root, past).await?;
        files.storage = Some(storage.clone());
        self.files = Some(files);

        let session = self.hub.session().await?;
        let mut request = TorrentRequest::new(Metainfo::clone(&metainfo), storage.clone());
        // One that has waited for the choice knows who was there.
        let waiting = session.get(self.info_hash).filter(|handle| {
            resume.is_empty() && matches!(handle.stats().state, TorrentState::WaitingForChoice)
        });
        let failed = |e: Error| match e {
            Error::Stopped => STOPPED,
            e => failures::of_session(&e).into(),
        };
        let handle = match waiting {
            Some(handle) => {
                let _ = handle.set_sequential(plan.sequential).await;
                let _ = handle.set_seed_limit(plan.limit).await;
                let _ = handle.set_upload_slots(plan.upload_slots).await;
                let priorities = plan.marks.priorities();
                (handle.choose(storage.clone(), priorities).await).map_err(failed)?;
                handle
            }
            None => {
                self.hub.forget(self.info_hash).await;
                request.files = plan.marks.priorities();
                request.resume = resume;
                request.sequential = plan.sequential;
                request.seeding = plan.limit;
                request.upload_slots = plan.upload_slots;
                request.peers = self.magnet.as_ref().map(peers).unwrap_or_default();
                self.hub.limit(&mut request, &self.own);
                session.add(request).map_err(failed)?
            }
        };
        self.tell(Step::Joined(handle.clone(), true));
        Ok(Joined { handle, storage })
    }

    /// Asks peers what is behind the magnet link.
    async fn details(&mut self) -> Result<Arc<Metainfo>, Before> {
        let Some(magnet) = self.magnet.clone() else {
            return Err(failures::no_details().into());
        };
        let session = self.hub.session().await?;
        self.hub.forget(self.info_hash).await;
        let mut request = TorrentRequest::magnet(magnet);
        self.hub.limit(&mut request, &self.own);
        let handle = (session.add(request)).map_err(|e| failures::of_session(&e))?;
        self.tell(Step::Joined(handle.clone(), false));

        let mut watch = Watch::new(self.hub.config().no_peers_after);
        let patience = self.hub.config().details_patience;
        let (mut best, mut since) = (0, Instant::now());
        let mut tick = ticks();
        loop {
            tokio::select! {
                () = raised(&mut self.stop) => return Err(STOPPED),
                details = handle.details() => {
                    self.shared.set_trouble(None);
                    return match details {
                        Ok(metainfo) => Ok(Arc::new(metainfo.clone())),
                        Err(Error::Stopped) => Err(STOPPED),
                        Err(e) => Err(failures::of_session(&e).into()),
                    };
                }
                _ = tick.tick() => {
                    watch.look(&handle, &self.shared).await;
                    let stats = handle.stats();
                    if let TorrentState::GettingDetails(DetailsSearch::Asking { percent, .. }) =
                        stats.state
                        && percent > best
                    {
                        (best, since) = (percent, Instant::now());
                    }
                    if since.elapsed() >= patience {
                        return Err(failures::no_details().into());
                    }
                }
            }
        }
    }

    /// The folder for the files, what the session has saved about them, and
    /// what else is known.
    async fn place(
        &mut self,
        metainfo: &Arc<Metainfo>,
        plan: &Plan,
    ) -> Result<(PathBuf, Vec<u8>, Past), Before> {
        if let Some(root) = &plan.root {
            if plan.has_begun && !root.exists() {
                return Err(match self.only_seeds {
                    true => Before::Ends(End::Over(SeedingEnd::FilesGone)),
                    false => failures::folder_missing(root).into(),
                });
            }
            let proofs = self.hub.kept.proofs(self.id).await;
            let mut origins = plan.origins.clone();
            origins.note(&proofs);
            let resume = self.hub.kept.resume(self.id).await;
            let past = past(plan, self.info_hash, &resume, origins, proofs);
            return Ok((root.clone(), resume, past));
        }
        let mut folder = plan.search.folder.clone();
        let mut others = plan.search.others.clone();
        loop {
            let (metainfo, marks) = (metainfo.clone(), plan.marks.clone());
            let shared = self.shared.clone();
            let found = blocking(move || {
                place::find(&folder, metainfo.info(), &marks, &others, &shared.cancel)
            });
            let place = found.await??;
            let (root, resume) = (place.root.clone(), place.resume.clone());
            let origins = place.origins(&plan.marks);
            match self.ask(|reply| Step::Placed(place, reply)).await {
                Some(Taken::No) => {
                    let proofs = Proofs::new();
                    let past = past(plan, self.info_hash, &resume, origins, proofs);
                    return Ok((root, resume, past));
                }
                Some(Taken::Again(search)) => Search { folder, others } = search,
                Some(Taken::Stop) | None => return Err(STOPPED),
            }
        }
    }

    /// Looks at the places of all files before anything is written or sent,
    /// and has the actor save what is there: without that nobody would know
    /// after a crash what is the user's. Also a job that is complete can have
    /// lost a file to another one that has the same bytes.
    async fn settle(
        &self,
        metainfo: &Arc<Metainfo>,
        plan: &Plan,
        root: &Path,
        past: Past,
    ) -> Result<Past, Before> {
        let known = past.proofs.clone();
        let (metainfo, marks) = (metainfo.clone(), plan.marks.clone());
        let (root, shared) = (root.to_owned(), self.shared.clone());
        let only_seeds = self.only_seeds;
        let mending = match only_seeds {
            // Nothing of it is downloaded, so nothing is mended.
            true => Mending::Asks(Told::new()),
            false => plan.mending.clone(),
        };
        let settled = blocking(move || {
            let info = metainfo.info();
            if only_seeds && place::are_gone(&root, info, &marks) {
                return Err(Before::Ends(End::Over(SeedingEnd::FilesGone)));
            }
            let all: Vec<usize> = (0..info.files().len()).collect();
            let settled =
                place::settle(&root, info, &marks, &all, &past, &mending, &shared.cancel)?;
            Ok(Past {
                origins: settled.origins.into_iter().collect(),
                proofs: settled.proofs,
                ..past
            })
        });
        let past = settled.await??;
        // For those that go on sending, and there can be many at the start,
        // that is what is saved already.
        if !only_seeds || past.origins != plan.origins {
            let noted = self
                .ask(|reply| Step::Origins(past.origins.clone(), reply))
                .await;
            noted.ok_or(STOPPED)?;
        }
        if past.proofs != known {
            self.hub.kept.keep_proofs(self.id, &past.proofs).await;
        }
        Ok(past)
    }

    /// Opens the files, without making any but those that get bytes out of
    /// the side file. For a job that is complete they are looked at first: the
    /// session would download what is missing.
    async fn storage(
        &self,
        metainfo: &Arc<Metainfo>,
        plan: &Plan,
        root: PathBuf,
        past: Past,
    ) -> Result<Arc<DiskStorage>, Before> {
        let (id, generation) = (self.id, self.generation);
        let itx = self.itx.clone();
        // First of all what outlives a crash.
        let is_news = self.hub.kept.note_news(id, past.proofs.clone());
        let owners = Owners::new(past.origins.owners(), move |file, note| {
            if !is_news(file, Proof::of(note)) {
                return;
            }
            let step = match note {
                // Only a crash makes that worth knowing.
                Note::Making => return,
                Note::Made(_) => Step::Made(file),
                Note::Whole(_) => Step::Whole(vec![file]),
            };
            let _ = itx.send(Internal::Torrent(Event::Run {
                id,
                generation,
                step,
            }));
        });
        let (metainfo, marks) = (metainfo.clone(), plan.marks.clone());
        let (only_seeds, shared) = (self.only_seeds, self.shared.clone());
        blocking(move || {
            let info = metainfo.info();
            if !only_seeds {
                std::fs::create_dir_all(&root).map_err(|e| {
                    let words = format!("couldn't create {}: {e}", root.display());
                    Failure::disk((&e).into(), words)
                })?;
            }
            let storage = DiskStorage::open_among(&root, info, marks.selection(), owners);
            let storage = storage.map_err(|e| failures::of_storage(&e))?;
            if only_seeds {
                let checked = storage.resume(&past.saved, &mut |_| (), &shared.cancel);
                checked.map_err(|e| failures::of_storage(&e))?;
                if !place::is_complete(&storage) {
                    return Err(failures::damaged().into());
                }
            }
            Ok(Arc::new(storage))
        })
        .await?
    }

    /// Goes with the torrent until it stops, or is stopped.
    async fn mind(&mut self, joined: Joined) -> (End, Numbers) {
        let Joined { handle, storage } = joined;
        let mut watch = Watch::new(self.hub.config().no_peers_after);
        let mut saver = Saver {
            kept: self.hub.kept.clone(),
            id: self.id,
            files: self.files.clone(),
            handle: handle.clone(),
            storage: storage.clone(),
            saving: JoinSet::new(),
            again: false,
        };
        let mut is_complete = false;
        let mut saved = Instant::now();
        let mut tick = ticks();
        let mut end = loop {
            tokio::select! {
                () = raised(&mut self.stop) => break End::Stopped,
                Some(order) = self.orders.recv() => match order {
                    Order::Sequential(is_sequential) => {
                        let _ = handle.set_sequential(is_sequential).await;
                    }
                    Order::Limit(limit) => {
                        let _ = handle.set_seed_limit(limit).await;
                    }
                    Order::UploadSlots(slots) => {
                        let _ = handle.set_upload_slots(slots).await;
                    }
                    Order::Files { files, before, reply } => {
                        let set = handle.set_files(files).await;
                        // If all of it is there already it is told once more.
                        is_complete = false;
                        let _ = reply.send(set.map_err(|e| {
                            self.tell(Step::Refused(before));
                            CoreError::Failed(failures::of_session(&e))
                        }));
                    }
                },
                done = handle.downloaded(), if !is_complete => match done {
                    // What is told of it waits until nothing is sent any more.
                    Ok(()) if !self.hub.config().seeds => break End::Stopped,
                    Ok(()) => {
                        if let Err(failure) = self.complete(&handle, &storage).await {
                            break End::Failed(failure);
                        }
                        is_complete = true;
                        // After a crash nobody has to look at the files.
                        saver.save();
                        saved = Instant::now();
                    }
                    Err(Error::Stopped) => break End::Stopped,
                    Err(e) => break End::Failed(failures::of_session(&e)),
                },
                ended = handle.wait(), if is_complete => break match ended {
                    // Which limit it was is asked below.
                    Ok(()) | Err(Error::Stopped) => End::Stopped,
                    Err(e) => {
                        warn!(id = %self.id, "the torrent stopped sending: {e}");
                        End::Over(match failures::is_files_gone(&e) {
                            true => SeedingEnd::FilesGone,
                            false => SeedingEnd::Failed,
                        })
                    }
                },
                _ = tick.tick() => {
                    if !is_complete {
                        watch.look(&handle, &self.shared).await;
                    }
                    if saved.elapsed() >= SAVE {
                        saver.save();
                        saved = Instant::now();
                    }
                }
                Some(whole) = saver.saved() => self.tell(Step::Whole(whole)),
            }
        };
        let state = stopped(&handle, &self.shared).await;
        // Or an older state would take the place of the last one.
        saver.finish().await;
        match state {
            Ok(state) => self.hub.kept.keep_resume(self.id, state).await,
            // The one before is still there. What has changed since is read.
            Err(e) => warn!(id = %self.id, "the last state of the torrent isn't saved: {e}"),
        }
        // The last pieces can have come just before it was stopped, or while
        // it stopped.
        if end == End::Stopped
            && !is_complete
            && !self.shared.do_files_go()
            && handle.stats().is_complete
            && let Err(failure) = self.complete(&handle, &storage).await
        {
            return (End::Failed(failure), Numbers::of(&handle.stats()));
        }
        // The session alone knows this. The limit may be another one by now,
        // and somebody may have stopped the torrent while it ended: it says
        // goodbye to its trackers for a few seconds.
        if end == End::Stopped
            && let Some(enough) = handle.stats().enough
        {
            end = End::Over(match enough {
                Enough::Ratio => SeedingEnd::Ratio,
                Enough::Time => SeedingEnd::Time,
            });
        }
        (end, Numbers::of(&handle.stats()))
    }

    /// All pieces of the wanted files are there.
    async fn complete(
        &self,
        handle: &TorrentHandle,
        storage: &Arc<DiskStorage>,
    ) -> Result<(), Failure> {
        let disk = storage.clone();
        let made = blocking(move || disk.create_empty_files()).await?;
        made.map_err(|e| failures::of_storage(&e))?;
        self.shared.set_trouble(None);
        self.tell(Step::Complete(Numbers::of(&handle.stats()), storage.have()));
        Ok(())
    }
}

/// Has the session close the files of the torrent, and gives the state to
/// keep. What has not been written yet is written first, unless the files are
/// to go: that could take long on a slow disk, and for nothing. The user can
/// say so also while it is being written.
pub(crate) async fn stopped(handle: &TorrentHandle, shared: &Shared) -> Result<Vec<u8>, Error> {
    let mut files_go = shared.files_go.subscribe();
    tokio::select! {
        biased;
        () = raised(&mut files_go) => handle.discard().await,
        state = handle.stop() => state,
    }
}

/// Which files are there, and which are complete.
async fn look(files: Option<Files>) -> OnDisk {
    let Some(files) = files else {
        return OnDisk::default();
    };
    let look = blocking(move || {
        let have = files.storage.map(|storage| storage.have());
        place::on_disk(&files.root, files.metainfo.info(), have.as_ref())
    });
    look.await.unwrap_or_default()
}

/// Saves the state of a torrent that goes on, beside the task that goes with
/// it: the disk is waited for once for each file that was written to, and a
/// torrent can have thousands. Nobody is to wait for that to hear that it is
/// complete, or to have other files.
struct Saver {
    kept: Kept,
    id: JobId,
    files: Option<Files>,
    handle: TorrentHandle,
    storage: Arc<DiskStorage>,
    /// One at most, so that no state takes the place of a newer one. It ends
    /// with the task of the torrent.
    saving: JoinSet<Vec<usize>>,
    /// There is news since that one began.
    again: bool,
}

impl Saver {
    /// Begins to save how things are now, or does so after the save that is
    /// under way.
    fn save(&mut self) {
        if !self.saving.is_empty() {
            self.again = true;
            return;
        }
        let (kept, id, files) = (self.kept.clone(), self.id, self.files.clone());
        let (handle, storage) = (self.handle.clone(), self.storage.clone());
        self.saving.spawn(async move {
            // Before the state: then that says how they are for good, and any
            // change after it is the user's.
            let whole = look(files).await.whole;
            if let Ok(state) = handle.resume_state().await {
                keep_state(&kept, id, state, &storage).await;
            }
            whole
        });
    }

    /// Waits for the end of a save, and gives the files that are complete.
    /// `None` if there is none under way.
    async fn saved(&mut self) -> Option<Vec<usize>> {
        let saved = self.saving.join_next().await?;
        if std::mem::take(&mut self.again) {
            self.save();
        }
        let crashed = |e| error!(id = %self.id, "saving the state of a torrent crashed: {e}");
        Some(saved.map_err(crashed).unwrap_or_default())
    }

    /// Waits until nothing is saved any more. The torrent has stopped, and
    /// what it said last is still to be kept.
    async fn finish(mut self) {
        while self.saving.join_next().await.is_some() {}
    }
}

/// Keeps this state of a torrent that goes on, once the disk has all of the
/// pieces it names. A power failure would take those back that only the
/// system has, and then they would look as if somebody had changed them. If
/// the disk does not take them, the state before this one stays.
pub(crate) async fn keep_state(kept: &Kept, id: JobId, state: Vec<u8>, storage: &Arc<DiskStorage>) {
    let disk = storage.clone();
    #[cfg(test)]
    let flushes = kept.file_flushes.clone();
    let flush = move || {
        #[cfg(test)]
        let mut flushes = flushes.blocking_lock();
        #[cfg(test)]
        {
            *flushes += 1;
        }
        disk.sync()
    };
    match blocking(flush).await {
        Ok(Ok(())) => kept.keep_resume(id, state).await,
        Ok(Err(e)) => warn!(%id, "the state of the torrent isn't saved: {e}"),
        // That has been told.
        Err(_) => {}
    }
}

/// What the files were like when nobody had looked yet. `resume` is what the
/// session has saved, or the storage before there was a session.
fn past(plan: &Plan, info_hash: InfoHash, resume: &[u8], origins: Origins, proofs: Proofs) -> Past {
    Past {
        origins,
        proofs,
        saved: storage_state(resume, info_hash).unwrap_or(resume.to_vec()),
        is_last: !plan.was_cut_off,
    }
}

/// The peers a link names. One by its host is for the session to look up, and
/// it does that while it gets the details.
fn peers(magnet: &Magnet) -> Vec<SocketAddr> {
    let peers = magnet.peers().iter();
    peers.filter_map(|peer| peer.parse().ok()).collect()
}

fn ticks() -> tokio::time::Interval {
    let mut tick = interval(LOOK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick
}

/// Work that waits for the disk.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Failure> {
    tokio::task::spawn_blocking(work).await.map_err(|e| {
        error!("working with the files of a torrent crashed: {e}");
        Failure::new(FailureKind::Internal, CRASHED)
    })
}

/// Notices when nobody is there.
struct Watch {
    patience: Duration,
    alone_since: Option<Instant>,
}

impl Watch {
    fn new(patience: Duration) -> Self {
        Self {
            patience,
            alone_since: None,
        }
    }

    async fn look(&mut self, handle: &TorrentHandle, shared: &Shared) {
        let stats = handle.stats();
        let is_looking = matches!(
            stats.state,
            TorrentState::Downloading | TorrentState::GettingDetails(_)
        );
        if !is_looking || stats.peers > 0 {
            self.alone_since = None;
            shared.set_trouble(None);
            return;
        }
        let since = *self.alone_since.get_or_insert_with(Instant::now);
        let trackers = handle.trackers().await.unwrap_or_default();
        shared.set_trouble(if all_refuse(&trackers) {
            Some(TorrentTrouble::TrackersRefused)
        } else if since.elapsed() >= self.patience {
            Some(TorrentTrouble::NoPeers)
        } else {
            None
        });
    }
}
