//! One run of one job, in its own task, and the messages it sends back to the
//! actor. The task never touches job state or the database itself.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use allmedia_assemble::{AssembleError, Assembly, AssemblyControl, DashStream, HlsStream, Phase};
use allmedia_engine::{
    DownloadControl, DownloadRequest, Engine, EngineError, FileCheck, ProbeInfo, Progress,
    RangeProgress, Segment, Source, SourceRequest, UrlSource,
};
use allmedia_extract::{ExtractError, Extractor, Generic, types::Playlist};
use allmedia_media::{Container, MediaError, StreamDesc, StreamKind};
use allmedia_net::Url;
use allmedia_settings::AskQuality;
use allmedia_store::JobId;
use allmedia_stream::{BoxFuture, StreamError, StreamRequest, aes::Aes128};
use allmedia_torrent::Metainfo;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
};
use tracing::{error, info, warn};

use crate::{
    Failure, FailureKind, JobRange,
    actor::{Goal, Ready, Tried},
    caught::{Caught, Decided},
    choice::Offer,
    cookies::Sent,
    failure::{Data, RunFailure, after_a_look},
    fresh::Judged,
    list::{became_list, choose_again, empty},
    media::{Download, Facts, Looked, Media, Part, Plan, stream_request},
    naming::{Place, part_path, work_path},
    pick::choice_gone,
    ranges::{held, job_ranges, share},
    saved::{Home, Kept, Saved},
    source::{NoFreshLink, PageLinks, PageSource},
    tools::{Kit, PartShape, containers_instead, finish as finish_as},
    torrents::{
        MOST_BYTES, failures, is_torrent_file,
        run::{Event, Step},
    },
};

/// How many names one run tries for its file. Each one but the last was free
/// when it was chosen, so more than one is rare.
const MOST_NAMES: usize = 20;

/// How often a run tries again to go on with the job's own partial file, if
/// something else has it locked, and how long it waits before each try.
const IN_USE_TRIES: u32 = 10;
const IN_USE_PAUSE: Duration = Duration::from_millis(500);

/// Messages from download tasks back to the actor.
pub(crate) enum Internal {
    /// Which of its links a job that was caught on a page goes for. Sent
    /// before anything else.
    Decided {
        id: JobId,
        generation: u64,
        decided: Decided,
    },
    /// The link was a page, and this is what it told: the title, the site,
    /// the format chosen. Sent before anything else, so a job that fails
    /// later (no format to download, a probe that is refused) still has its
    /// title.
    Learned {
        id: JobId,
        generation: u64,
        facts: Facts,
    },
    /// The page has been read and what it has is the user's to choose from
    /// ([`JobTask::ask`]). The run is over: no `Finished` follows.
    Offered {
        id: JobId,
        generation: u64,
        offer: Offer,
        /// How many items there are, if it is a list.
        list_len: Option<usize>,
    },
    /// The link has been looked at, and there is nothing to ask
    /// ([`JobTask::only_reads`]). The run is over: no `Finished` follows.
    Read {
        id: JobId,
        generation: u64,
        /// Filenames for what it leads to, the best first.
        names: Vec<String>,
        /// The size, if it is known already.
        total: Option<u64>,
        ready: Box<Ready>,
    },
    /// The link leads to several items, each of which is to be a job. The
    /// run is over: no `Finished` follows.
    List {
        id: JobId,
        generation: u64,
        list: Box<Playlist>,
    },
    /// What the user chose is not on the page ([`JobTask::chosen`]). The run
    /// is over: no `Finished` follows.
    ChoiceGone {
        id: JobId,
        generation: u64,
        failure: Failure,
    },
    /// The download is about to start; the actor decides where the file goes
    /// (it knows every other job's destination). `None` means "stop quietly".
    NeedDest {
        id: JobId,
        generation: u64,
        /// The size, if it is known already.
        total: Option<u64>,
        /// The data goes into a work folder, and the partial file only keeps
        /// the name.
        has_parts: bool,
        /// Filenames for it, the best first.
        names: Vec<String>,
        /// What there is of it already.
        kept: Option<Kept>,
        reply: oneshot::Sender<Option<Given>>,
    },
    /// Something else has got the destination since it was given out. The
    /// actor finds another one beside it. `None`: this is not the time, stop.
    DestTaken {
        id: JobId,
        generation: u64,
        /// Another program writes to the partial file there, and what the job
        /// had of its own is lost with that.
        is_in_use: bool,
        reply: oneshot::Sender<Result<Option<Place>, Failure>>,
    },
    /// The download runs. It comes again when a run starts its download
    /// again, under another name or with other links.
    Started {
        id: JobId,
        generation: u64,
        control: RunControl,
    },
    Finished {
        id: JobId,
        generation: u64,
        result: Result<Ended, RunFailure>,
    },
    /// The task panicked, so no `Finished` will come. Sent by the watcher
    /// that [`JobTask::spawn`] starts.
    Crashed { id: JobId, generation: u64 },
    /// From no run of a job: the page of a job that waits for a choice had to
    /// be read again for somebody who wants to see it, and that failed.
    CannotOffer {
        id: JobId,
        /// What the job had to offer then, to tell whether it still waits
        /// for the same.
        offer: Offer,
        failure: Failure,
        /// Whether a server has answered during that.
        was_answered: bool,
        /// Dropped once the job has failed.
        done: oneshot::Sender<()>,
    },
    /// About the torrents.
    Torrent(Event),
    /// From no run of a job: a server has said something to a look at a link.
    Answered,
    /// From no run of a job: what links lead to that may be for one that waits
    /// for a fresh link.
    Fresh(Judged),
    /// From no run of a job: what the database lacked has been written, or
    /// not.
    Tried(Tried),
}

/// The place that a run gets for its file.
#[derive(Debug)]
pub(crate) struct Given {
    pub(crate) place: Place,
    /// What was saved is in the partial file there: the run goes on with it,
    /// and has nothing if it doesn't.
    pub(crate) goes_on: bool,
}

/// How a run ended that didn't fail.
#[derive(Debug)]
pub(crate) enum Ended {
    /// The file is at its place.
    Completed {
        /// Not always where it was to be: the engine numbers a file whose
        /// name was taken in the meantime.
        path: PathBuf,
        bytes: u64,
    },
    /// Stopped by a pause. `None`: the next run starts from zero.
    Paused(Option<Saved>),
}

/// Status and pause of a run whose download has started.
pub(crate) struct RunControl {
    download: Running,
    /// What was told last: see [`RunControl::watch`].
    pub(crate) ranges: Option<Arc<[JobRange]>>,
    /// Raised to end a look for a fresh link, which the engine waits for
    /// without watching for a pause.
    stop: watch::Sender<bool>,
}

enum Running {
    /// One file, in the hands of the engine.
    File(DownloadControl),
    /// Parts that become one file.
    Parts(AssemblyControl),
}

impl RunControl {
    /// Asks the download to stop; `Finished` follows once it has.
    pub(crate) fn pause(&self) {
        // In this order: whoever sees the flag must find the pause too.
        match &self.download {
            Running::File(control) => control.pause(),
            Running::Parts(control) => control.pause(),
        }
        self.stop.send_replace(true);
    }

    /// The same for a job that is removed: nothing is kept, so no disk is
    /// waited for, not even by a download that was paused before.
    pub(crate) fn cancel(&self) {
        match &self.download {
            Running::File(control) => control.cancel(),
            Running::Parts(control) => control.cancel(),
        }
        self.stop.send_replace(true);
    }

    /// Of parts, the numbers of all together. The size of a stream is an
    /// estimate until its last piece is there.
    pub(crate) fn progress(&self) -> Progress {
        match &self.download {
            Running::File(control) => control.progress(),
            Running::Parts(control) => {
                let progress = control.progress();
                Progress {
                    downloaded: progress.downloaded,
                    total: progress.total,
                    connections: progress.connections,
                }
            }
        }
    }

    /// The progress and the ranges, which belong together. For telling: the
    /// ranges are only a new list if they have changed since the last call.
    pub(crate) fn watch(&mut self) -> (Progress, Option<Arc<[JobRange]>>) {
        let (mut progress, ranges) = match &self.download {
            Running::File(control) => {
                let progress = control.progress();
                let ranges = control.ranges().or_else(|| in_one_piece(&progress));
                (progress, ranges)
            }
            Running::Parts(control) => {
                let now = control.progress();
                let progress = Progress {
                    downloaded: now.downloaded,
                    total: now.total,
                    connections: now.connections,
                };
                (progress, now.ranges)
            }
        };
        let ranges = ranges.map(job_ranges);
        if let Some(ranges) = &ranges {
            // The number was read a moment before them.
            progress.downloaded = held(ranges);
        }
        share(&mut self.ranges, ranges);
        (progress, self.ranges.clone())
    }

    /// Everything is downloaded, and one file is being made of it.
    pub(crate) fn is_finishing(&self) -> bool {
        match &self.download {
            Running::File(_) => false,
            Running::Parts(control) => control.progress().phase == Phase::Finishing,
        }
    }

    /// Whether the data is in a work folder, and the partial file only keeps
    /// the name.
    pub(crate) fn has_parts(&self) -> bool {
        matches!(self.download, Running::Parts(_))
    }

    /// It was told to stop and only waits for a slow disk: what
    /// [`saved`](Self::saved) says has everything already.
    pub(crate) fn awaits_disk(&self) -> bool {
        match &self.download {
            Running::File(control) => control.awaits_disk(),
            Running::Parts(control) => control.awaits_disk(),
        }
    }

    /// What the next run can go on from, if this one ended now.
    pub(crate) fn saved(&self) -> Option<Saved> {
        match &self.download {
            Running::File(control) => control.resume_state().map(Saved::File),
            Running::Parts(control) => Some(Saved::Parts(control.resume_record())),
        }
    }
}

/// The one range of a file from a server that sends it only as a whole.
fn in_one_piece(progress: &Progress) -> Option<Vec<RangeProgress>> {
    let end = progress.total?.checked_sub(1)?;
    let is_receiving = progress.connections > 0;
    // Before the server has answered, nothing is known.
    (is_receiving || progress.downloaded > 0).then(|| {
        vec![RangeProgress {
            segment: Segment {
                start: 0,
                end,
                downloaded: progress.downloaded,
            },
            is_receiving,
        }]
    })
}

/// What is known of the links of a download before the run that downloads it
/// asks their servers.
pub(crate) enum Told {
    /// They were found a moment ago.
    Nothing,
    /// That was a while ago. They may have stopped working since.
    Before,
    /// The server of the only one has said this, a moment ago.
    Now(Box<ProbeInfo>),
}

/// One download's life: find the media, get a destination, download.
pub(crate) struct JobTask {
    pub(crate) id: JobId,
    pub(crate) generation: u64,
    pub(crate) engine: Engine,
    pub(crate) media: Media,
    pub(crate) itx: mpsc::UnboundedSender<Internal>,
    /// The link the user added.
    pub(crate) link: SourceRequest,
    /// Whose cookies were sent with it.
    pub(crate) sent: Sent,
    /// The page it was caught on, until [`JobTask::look`] has settled what
    /// that means for the job.
    pub(crate) caught: Option<Caught>,
    /// How the job chooses its format.
    pub(crate) plan: Plan,
    /// Whether to stop once a media or a list has been found, so that the
    /// user can choose its format or its items.
    pub(crate) ask: AskQuality,
    /// The user chose what `plan` says, and no run has begun a file with it.
    /// The choice may have been made without knowing what the page offers.
    pub(crate) chosen: bool,
    /// The user chose items of a list, not a format.
    pub(crate) chose_items: bool,
    /// What a list behind the link is to the job.
    pub(crate) lists: Lists,
    pub(crate) connections: usize,
    /// If the link leads to a torrent file, the torrent is wanted, and not
    /// the file.
    pub(crate) opens_torrents: bool,
    /// See [`crate::CoreConfig::save_interval`].
    pub(crate) sync_every: Duration,
    /// See [`crate::Waits::retry`].
    pub(crate) retry_delay: Option<Duration>,
    pub(crate) resume: Option<Saved>,
    /// Where its file was to go in an earlier run.
    pub(crate) dest: Option<PathBuf>,
    /// To stop when it is known what there is to download.
    pub(crate) only_reads: bool,
    /// What such a run has found a while ago. Nothing is read then.
    pub(crate) ready: Option<Box<Ready>>,
}

/// What a job does whose link turns out to lead to several items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lists {
    /// It makes way for one job for each.
    Expand,
    /// It fails: whoever added it wants one download or none.
    Refuse,
    /// It fails: it has begun a file, and that is not on a list.
    HasFile,
}

impl JobTask {
    /// Runs the job in a task of its own and returns the handle that aborts
    /// it (safe only until the download has been started).
    ///
    /// A panic ends the task without a `Finished`, and the job would hold its
    /// queue slot for ever. So a second task waits for the first and reports
    /// a panic as `Crashed`. An abort is not reported: whoever aborted the
    /// task has already dealt with the job.
    pub(crate) fn spawn(self) -> AbortHandle {
        let (id, generation, itx) = (self.id, self.generation, self.itx.clone());
        let task = tokio::spawn(self.run());
        let abort = task.abort_handle();
        tokio::spawn(async move {
            if let Err(e) = task.await
                && e.is_panic()
            {
                error!(%id, "download task crashed: {e}");
                let _ = itx.send(Internal::Crashed { id, generation });
            }
        });
        abort
    }

    async fn run(mut self) {
        let ended = match self.take_over().await {
            Some((goal, told)) => self.download(goal, told).await,
            None => match self.read().await {
                Ok(Some(goal)) if self.only_reads => self.tell_what_was_read(goal).await,
                Ok(Some(goal)) => self.download(goal, Told::Nothing).await,
                Ok(None) => Ok(None),
                Err(failure) => Err(failure.into()),
            },
        };
        if let Some(result) = ended.transpose() {
            let _ = self.itx.send(Internal::Finished {
                id: self.id,
                generation: self.generation,
                result,
            });
        }
    }

    /// What a run that only read has found, to begin where that one ended. The
    /// media backends are those of now: the user may have set another ffmpeg
    /// since. `None`: there is nothing of the kind, or with these it would be
    /// another file, or none. Then the link is looked at again.
    async fn take_over(&mut self) -> Option<(Goal, Told)> {
        let mut ready = *self.ready.take()?;
        let tools = self.media.tools().clone();
        if let Download::Parts { parts, .. } = &ready.goal.download {
            let shapes: Vec<PartShape> = parts.iter().map(|part| part.shape.clone()).collect();
            let now = tools.kit().await.container_for(&shapes);
            let then = ready.media.tools().kit().await.container_for(&shapes);
            if now.ok() != then.ok() {
                return None;
            }
        }
        ready.media.set_tools(tools);
        (self.link, self.sent, self.media) = (ready.link, ready.sent, ready.media);
        self.plan.item = ready.item;
        Some((ready.goal, ready.told))
    }

    /// Looks at the link. `Ok(None)`: the actor was told what becomes of the
    /// job, which has nothing to download now.
    async fn read(&mut self) -> Result<Option<Goal>, Failure> {
        let (id, generation) = (self.id, self.generation);
        let asks_all = self.ask == AskQuality::Always;
        let looked = self.look(!asks_all).await;
        let Looked {
            mut facts,
            media,
            list,
            download,
            ..
        } = looked;
        // If no format can be downloaded there is nothing to ask, and the
        // job fails below with the reason.
        let choosable = match media {
            Some(info) => self.media.can_choose(&info).await.is_ok().then_some(info),
            None => None,
        };
        let has_others = choosable.is_some();
        let offered = choosable.filter(|_| asks_all);
        if offered.is_some()
            && let Some(facts) = &mut facts
        {
            // What the selector would take is not the user's choice.
            (facts.format, facts.size) = (None, None);
        }
        // An ordinary file has nothing to tell, and its link is all there
        // is. What was found on a page can be found there again when the
        // link stops working; the format is the one this run chose.
        let again = facts.as_ref().map(|facts| Plan {
            selector: self.plan.selector.clone(),
            remembered: facts.format.clone(),
            item: self.plan.item.clone(),
        });
        // Of every other site the look asks for a page, or for something
        // else that is not the file.
        let was_asked = facts
            .as_ref()
            .is_none_or(|facts| facts.site == Generic.id());
        if let Some(facts) = facts {
            let _ = self.itx.send(Internal::Learned {
                id,
                generation,
                facts,
            });
        }
        if let Some(list) = list {
            self.found_list(list, download.err());
            return Ok(None);
        }
        if let Some(info) = offered {
            let _ = self.itx.send(Internal::Offered {
                id,
                generation,
                offer: Offer::media(*info),
                list_len: None,
            });
            return Ok(None);
        }
        if self.chose_items && download.is_ok() {
            self.choice_gone(choose_again("the link is not a list any more"));
            return Ok(None);
        }
        let download = match download {
            Ok(download) => download,
            // Another choice may work where this one does not. A page that
            // offers nothing, or could not be read, says so itself.
            Err(e) if self.chosen && (has_others || e.kind == FailureKind::FormatGone) => {
                self.choice_gone(choice_gone(e));
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let is_seen = was_asked
            && matches!(&download, Download::File { request, .. } if request.url == self.link.url);
        Ok(Some(Goal {
            download,
            again,
            is_seen,
        }))
    }

    /// The end of a run that only reads: what it has found is for a later one,
    /// which has a place for it. Of a file, its server tells the name and the
    /// size. `Ok(None)`: the actor knows all about it.
    async fn tell_what_was_read(&self, goal: Goal) -> Result<Option<Ended>, RunFailure> {
        let (probe, names) = match &goal.download {
            Download::File { request, name, .. } => {
                let source = UrlSource(request.clone());
                let is_page = goal.again.is_some();
                let Some(probe) = self.probe(&source, goal.is_seen, is_page).await? else {
                    return Ok(None);
                };
                let names = self.media.names(name.clone(), &probe.filename);
                (Some(probe), names)
            }
            Download::Parts { name, .. } => (None, vec![name.clone()]),
        };
        let total = probe.as_ref().and_then(|probe| probe.total);
        let told = probe.map_or(Told::Nothing, |probe| Told::Now(Box::new(probe)));
        let _ = self.itx.send(Internal::Read {
            id: self.id,
            generation: self.generation,
            names,
            total,
            ready: Box::new(Ready {
                link: self.link.clone(),
                sent: self.sent.clone(),
                media: self.media.clone(),
                item: self.plan.item.clone(),
                goal,
                told,
            }),
        });
        Ok(None)
    }

    /// Downloads what was found. `Ok(None)`: the actor has already dealt with
    /// the job.
    async fn download(&self, goal: Goal, told: Told) -> Result<Option<Ended>, RunFailure> {
        let (again, is_seen) = (goal.again, goal.is_seen);
        match goal.download {
            Download::File {
                request,
                name,
                is_media,
            } => {
                self.run_file(request, name, again, is_seen, is_media, told)
                    .await
            }
            Download::Parts {
                parts,
                container,
                name,
            } => self.run_parts(parts, container, name, again, told).await,
        }
    }

    fn choice_gone(&self, failure: Failure) {
        let _ = self.itx.send(Internal::ChoiceGone {
            id: self.id,
            generation: self.generation,
            failure,
        });
    }

    /// The link leads to several items. `refusal` is the failure of a job
    /// that can't do anything with that.
    fn found_list(&self, list: Box<Playlist>, refusal: Option<Failure>) {
        let (id, generation) = (self.id, self.generation);
        let failure = match (self.lists, refusal) {
            (Lists::HasFile, _) => Some(became_list(&list)),
            _ if list.entries.is_empty() => Some(empty()),
            (Lists::Refuse, refusal) => refusal,
            (Lists::Expand, _) => None,
        };
        let message = if let Some(failure) = failure {
            Internal::Finished {
                id,
                generation,
                result: Err(failure.into()),
            }
        } else if self.ask != AskQuality::Never {
            Internal::Offered {
                id,
                generation,
                list_len: Some(list.entries.len()),
                offer: Offer::list(*list),
            }
        } else if self.chosen && !self.chose_items {
            // They took a format of one media, not of all of these.
            return self.choice_gone(choose_again("the link is a list of items now"));
        } else {
            Internal::List {
                id,
                generation,
                list,
            }
        };
        let _ = self.itx.send(message);
    }

    /// Asks the actor where the file goes. `None`: the actor has already
    /// dealt with this job (paused, removed, failed to create the folder,
    /// shutting down).
    async fn destination(
        &self,
        names: Vec<String>,
        total: Option<u64>,
        has_parts: bool,
        kept: Option<Kept>,
    ) -> Option<Given> {
        let (reply, answer) = oneshot::channel();
        let asked = self.itx.send(Internal::NeedDest {
            id: self.id,
            generation: self.generation,
            total,
            has_parts,
            names,
            kept,
            reply,
        });
        asked.ok()?;
        answer.await.ok()?
    }

    /// Looks at the partial file of an earlier run.
    async fn kept(&self) -> Option<Kept> {
        let (saved, part) = (self.resume.clone()?, part_path(self.dest.as_deref()?));
        let look = move || Kept::look(&saved, &part);
        tokio::task::spawn_blocking(look).await.ok().flatten()
    }

    /// Asks the actor for another place, because there is a file at the one
    /// it gave out, or the partial file there is in use. `None`: the job is to
    /// stop.
    async fn other_destination(&self, is_in_use: bool) -> Result<Option<Place>, Failure> {
        let (reply, answer) = oneshot::channel();
        // An actor that is gone answers nothing.
        let _ = self.itx.send(Internal::DestTaken {
            id: self.id,
            generation: self.generation,
            is_in_use,
            reply,
        });
        answer.await.unwrap_or(Ok(None))
    }

    fn started(&self, download: Running, stop: watch::Sender<bool>) {
        let _ = self.itx.send(Internal::Started {
            id: self.id,
            generation: self.generation,
            control: RunControl {
                download,
                ranges: None,
                stop,
            },
        });
    }

    /// Links that can be found again on the job's page, with `plan`.
    fn page_links(
        &self,
        plan: Plan,
        first: Vec<SourceRequest>,
        stopped: watch::Receiver<bool>,
    ) -> Arc<PageLinks> {
        let (media, link) = (self.media.clone(), self.link.clone());
        Arc::new(PageLinks::new(media, link, plan, first, stopped))
    }

    /// Downloads one file and leaves it as it is. `is_seen`: the look at the
    /// job's link asked for this file, and got it. `is_media`: it is not kept
    /// if it is protected. `told`: what its server has said. `Ok(None)`: the
    /// actor has already dealt with the job.
    async fn run_file(
        &self,
        request: SourceRequest,
        name: Option<String>,
        again: Option<Plan>,
        is_seen: bool,
        is_media: bool,
        told: Told,
    ) -> Result<Option<Ended>, RunFailure> {
        let (stop, stopped) = watch::channel(false);
        let mut ends = stopped.clone();
        let links = again.map(|plan| self.page_links(plan, vec![request.clone()], stopped));
        let source: Arc<dyn Source> = match &links {
            None => Arc::new(UrlSource(request)),
            Some(links) => Arc::new(PageSource::new(links.clone(), 0)),
        };
        let was_before = matches!(told, Told::Before);
        let mut probe = match told {
            Told::Now(probe) => Ok(Some(*probe)),
            Told::Nothing | Told::Before => self.probe(&*source, is_seen, links.is_some()).await,
        };
        if let (Err(failed), Some(links)) = (&probe, &links)
            && was_before
            && is_refused(&failed.failure)
        {
            // The engine finds another link only for what it has begun.
            if links.refresh(0).await.is_ok() {
                probe = self.probe(&*source, false, true).await;
            } else if let Some(why) = links.take_failure() {
                probe = probe.map_err(|failed| failed.because(why));
            }
        }
        let Some(probe) = probe? else {
            return Ok(None);
        };
        let names = self.media.names(name, &probe.filename);
        let kept = self.kept().await;
        let given = self.destination(names, probe.total, false, kept).await;
        let Some(mut given) = given else {
            return Ok(None);
        };

        let (mut names_left, mut tries_left) = (MOST_NAMES, IN_USE_TRIES);
        let ended = loop {
            let Place { dest, replace } = given.place.clone();
            let part = part_path(&dest);
            let mut request = DownloadRequest::new(source.clone(), dest);
            request.options.connections = self.connections;
            request.options.sync_every = self.sync_every;
            if let Some(delay) = self.retry_delay {
                request.options.retry_delay = delay;
            }
            request.options.part_path = Some(part);
            request.options.replace = replace;
            request.options.check = is_media.then(|| FileCheck::new(not_protected));
            // Without this the engine begins anew in the file. With it, it
            // would leave one that has something else by now, and make another
            // that nobody here knows of.
            request.resume = match &self.resume {
                Some(Saved::File(state)) if given.goes_on => Some(state.clone()),
                _ => None,
            };
            request.probe = Some(probe.clone());
            let resume = request.resume.clone();
            let handle = self.engine.start(request);
            self.started(Running::File(handle.control()), stop.clone());
            let ended = handle.wait().await;
            let Err(EngineError::PartialInUse(path)) = &ended else {
                break ended;
            };
            let stopped = || Ok(Some(Ended::Paused(resume.clone().map(Saved::File))));
            // An earlier run of the job itself can still have it, while a slow
            // disk is busy with it. That is worth a little patience.
            if given.goes_on && tries_left > 0 {
                tries_left -= 1;
                let is_stopped = ends.wait_for(|is_stopped| *is_stopped);
                if tokio::time::timeout(IN_USE_PAUSE, is_stopped).await.is_ok() {
                    return stopped();
                }
                continue;
            }
            if names_left == 0 {
                break ended;
            }
            names_left -= 1;
            info!(id = %self.id, "another download writes to {}", path.display());
            let Some(place) = self.other_destination(true).await? else {
                return stopped();
            };
            given = Given {
                place,
                goes_on: false,
            };
        };
        match ended {
            Ok(allmedia_engine::Outcome::Completed { path, bytes }) => {
                Ok(Some(Ended::Completed { path, bytes }))
            }
            Ok(allmedia_engine::Outcome::Paused(state)) => {
                Ok(Some(Ended::Paused(state.map(Saved::File))))
            }
            Err(EngineError::Rejected(mark)) => {
                info!(id = %self.id, mark, "the file is protected, so it is not kept");
                Err(Failure::from(ExtractError::Drm).into())
            }
            Err(e) => {
                // The engine only says that the link expired; the source
                // knows why there was no other.
                let why = match (&e, &links) {
                    (EngineError::LinkExpired, Some(links)) => links.take_failure(),
                    _ => None,
                };
                let were_refused = self.sent.were_refused(&e);
                let mut failed = RunFailure::from(e);
                failed.failure.facts.cookies_sent = were_refused;
                Err(match why {
                    Some(why) => failed.because(why),
                    None => failed,
                })
            }
        }
    }

    /// Asks the server of a file about it. `is_seen`: see
    /// [`JobTask::run_file`]. `Ok(None)`: it was a torrent file, and the actor
    /// has what it says. One that is a media on a page is not looked at for
    /// that.
    async fn probe(
        &self,
        source: &dyn Source,
        is_seen: bool,
        is_of_page: bool,
    ) -> Result<Option<ProbeInfo>, RunFailure> {
        let probe = match self.engine.probe(source).await {
            Ok(probe) => probe,
            Err(e) => {
                let were_refused = self.sent.were_refused(&e);
                let mut failed = match is_seen {
                    true => after_a_look(e).into(),
                    false => RunFailure::from(e),
                };
                failed.failure.facts.cookies_sent = were_refused;
                return Err(failed);
            }
        };
        let kind = probe.content_type.as_deref();
        if self.opens_torrents && !is_of_page && is_torrent_file(&probe.filename, kind) {
            self.open_torrent().await?;
            return Ok(None);
        }
        Ok(Some(probe))
    }

    /// Reads the torrent file behind the link, and leaves the job to the
    /// actor.
    async fn open_torrent(&self) -> Result<(), Failure> {
        let bytes = self.media.fetch(&self.link, MOST_BYTES).await?;
        let bytes = bytes.ok_or_else(failures::too_large)?;
        let metainfo = Metainfo::from_bytes(&bytes).map_err(|e| failures::unreadable(&e))?;
        let _ = self.itx.send(Internal::Torrent(Event::Run {
            id: self.id,
            generation: self.generation,
            step: Step::Found(Box::new(metainfo)),
        }));
        Ok(())
    }

    /// Downloads `parts` into the job's work folder and has them made one
    /// file. `told`: what is known of their links. `Ok(None)`: the actor has
    /// already dealt with the job.
    async fn run_parts(
        &self,
        parts: Vec<Part>,
        container: Container,
        name: String,
        again: Option<Plan>,
        told: Told,
    ) -> Result<Option<Ended>, RunFailure> {
        let kept = self.kept().await;
        let given = self.destination(vec![name], None, true, kept).await;
        let Some(Place { dest, replace }) = given.map(|given| given.place) else {
            return Ok(None);
        };
        let home = Home::of(&dest);
        let kit = self.media.tools().kit().await;
        let (stop, stopped) = watch::channel(false);
        let is_stopped = stopped.clone();
        let plan = again.unwrap_or_else(|| self.plan.clone());
        let first = parts.iter().map(|part| part.request.clone()).collect();
        let links = self.page_links(plan, first, stopped);

        let how = finish_as(parts.len(), container);
        let guessed = parts.iter().any(|part| part.shape.is_guess);
        let shapes: Vec<PartShape> = parts.iter().map(|part| part.shape.clone()).collect();
        let kinds = |part: &Part| part.shape.streams.iter().map(StreamDesc::kind).collect();
        let said: Vec<Vec<StreamKind>> = parts.iter().map(kinds).collect();
        let inputs = inputs(self.id, kit, &links, parts)?;
        let work = work_path(&dest, self.id);
        let mut assembly = Assembly::new(inputs, how, dest, work.clone());
        assembly.options.connections = Some(self.connections);
        assembly.options.files.sync_every = self.sync_every;
        if let Some(delay) = self.retry_delay {
            assembly.options.files.retry_delay = delay;
            assembly.options.streams.retry_delay = delay;
        }
        assembly.options.guessed = guessed;
        assembly.options.other_containers = containers_instead(&shapes);
        assembly.options.overwrite = replace;
        // The actor removes the folder once it has stored the success.
        assembly.options.keep_note = true;
        let mut resume = match &self.resume {
            // Without the folder it describes nothing, and a run that ended
            // before it noticed would hand it on.
            Some(Saved::Parts(record)) if work.exists() => Some(record.clone()),
            Some(_) | None => None,
        };
        let mut names_left = MOST_NAMES;
        let mut may_be_old = matches!(told, Told::Before);
        let error = loop {
            let handle = kit.assembler.start(assembly.clone(), resume.take());
            let control = handle.control();
            self.started(Running::Parts(control.clone()), stop.clone());
            match handle.wait().await {
                Ok(allmedia_assemble::Outcome::Completed { path, bytes }) => {
                    return Ok(Some(Ended::Completed { path, bytes }));
                }
                Ok(allmedia_assemble::Outcome::Paused(record)) => {
                    return Ok(Some(Ended::Paused(Some(Saved::Parts(record)))));
                }
                // The parts are as good for a file with another name.
                Err(AssembleError::DestinationExists { path }) if names_left > 0 => {
                    names_left -= 1;
                    info!(id = %self.id, "there is a file at {} by now", path.display());
                    let record = control.resume_record();
                    let Some(Place { dest, replace }) = self.other_destination(false).await? else {
                        return Ok(Some(Ended::Paused(Some(Saved::Parts(record)))));
                    };
                    assembly.dest = dest;
                    assembly.options.overwrite = replace;
                    resume = Some(record);
                }
                // The engine finds another link only for what it has begun.
                // One look brings fresh ones for all parts.
                Err(e) if may_be_old && e.is_expired() => {
                    may_be_old = false;
                    let index = e.part().map_or(0, |part| part.index);
                    if links.refresh(index).await.is_err() {
                        break e;
                    }
                    let record = control.resume_record();
                    if *is_stopped.borrow() {
                        return Ok(Some(Ended::Paused(Some(Saved::Parts(record)))));
                    }
                    resume = Some(record);
                }
                Err(e) => break e,
            }
        };
        let why = match &error {
            e if e.is_expired() => links.take_failure(),
            AssembleError::Unsupported(_) => Some(kit.why_not(&shapes)),
            // Found out only from the media: the site had not said, or had
            // said something else.
            AssembleError::Finish { part, cause } => {
                let part = part.map(|part| part.index);
                let said = part.map_or(&[][..], |part| &said[part]);
                let holds = for_another_tool(cause, said, guessed);
                let why = holds.and_then(|holds| kit.why_unfit(&assembly, part, holds));
                if why.is_some() {
                    warn!(id = %self.id, "needs ffmpeg: {cause}");
                }
                why
            }
            _ => None,
        };
        let were_refused = self.sent.were_refused(&error);
        let mut failed = RunFailure::from(error);
        failed.failure.facts.cookies_sent = were_refused;
        if let Some(why) = why {
            failed = failed.because(why);
        }
        // The work folder is beside the file.
        if !home.is_some_and(|home| home.is_still(&work)) {
            // On a disk that was pulled out, maybe, with all that is in it.
            // The actor keeps the record for when it is back.
            return Err(failed);
        }
        if failed.data == Data::Kept && !work.exists() {
            failed.data = Data::Gone;
        }
        // One part that is lost costs the others too: the numbers are those
        // of all together, and nobody could tell what they still mean.
        if failed.data != Data::Kept {
            if let Err(e) = allmedia_assemble::discard(&work).await {
                warn!(id = %self.id, "couldn't delete the unusable parts: {e}");
            }
            // The file that keeps the name has none of the data.
            failed.data = Data::Useless;
        }
        Err(failed)
    }
}

/// The `parts` of job `id` as an assembly takes them, with their bytes from
/// `links`.
pub(crate) fn inputs(
    id: JobId,
    kit: &Kit,
    links: &Arc<PageLinks>,
    parts: Vec<Part>,
) -> Result<Vec<allmedia_assemble::Part>, Failure> {
    // The tracks of one manifest are parts that share it.
    let mut manifests = Vec::new();
    let parts = parts.into_iter().enumerate();
    parts
        .map(|(index, part)| input(id, kit, links, index, part, &mut manifests))
        .collect()
}

/// Part `index` of the download, with its bytes from `links`.
fn input(
    id: JobId,
    kit: &Kit,
    links: &Arc<PageLinks>,
    index: usize,
    part: Part,
    manifests: &mut Vec<(Url, Arc<DashStream>)>,
) -> Result<allmedia_assemble::Part, Failure> {
    let streams = part.shape.streams;
    if !part.shape.is_stream {
        let source = PageSource::new(links.clone(), index);
        return Ok(allmedia_assemble::Part::file(Arc::new(source), streams));
    }
    // Works for any track of a manifest: what it gives is the link of the
    // manifest.
    let links = links.clone();
    let refresh = move || -> BoxFuture<'static, Result<StreamRequest, StreamError>> {
        let links = links.clone();
        Box::pin(async move {
            let fresh = links.refresh(index).await.map(stream_request);
            fresh.map_err(|NoFreshLink| StreamError::Expired {
                piece: None,
                status: 403,
                answer: None,
            })
        })
    };
    // The pieces of a stream are known by this and by their names, so
    // that they still count under a link that was signed anew.
    let what = format!("job {id}, format {}", part.format);
    if let Some(track) = part.track {
        let url = part.request.url.clone();
        let known = manifests.iter().find(|(of, _)| *of == url);
        let stream = match known {
            Some((_, stream)) => stream.clone(),
            None => {
                let request = stream_request(part.request).identity(what);
                let mut stream = DashStream::new(kit.net.clone(), request).refresh_with(refresh);
                if let Some(manifest) = track.manifest {
                    stream = stream.with_manifest(manifest);
                }
                let stream = Arc::new(stream);
                manifests.push((url, stream.clone()));
                stream
            }
        };
        let track = stream.track(track.id);
        return Ok(allmedia_assemble::Part::stream(Arc::new(track), streams));
    }
    let request = stream_request(part.request).identity(what);
    let aes = Aes128::new(kit.net.clone(), &request)?;
    let stream = HlsStream::new(kit.net.clone(), request)
        .refresh_with(refresh)
        .with_bandwidth(part.bandwidth)
        .decrypt_with(Arc::new(aes));
    Ok(allmedia_assemble::Part::stream(Arc::new(stream), streams))
}

/// Whether a server takes a link for one that has stopped working.
fn is_refused(failure: &Failure) -> bool {
    let status = failure.facts.status;
    failure.kind == FailureKind::LinkExpired || matches!(status, Some(401 | 403 | 410))
}

/// Looks at a video or audio that is a file as it came, for a page need not
/// say that it is protected. A media backend looks at everything it makes a
/// file of, but this one goes past it. Nobody can play one that is protected.
/// The error is the mark it is known by.
fn not_protected(file: &Path) -> Result<(), String> {
    allmedia_media_ffmpeg::protection(file).map_or(Ok(()), Err)
}

/// What is in the part this error is about, if a tool that knows more formats
/// may be able to do something with it. The part was `said` to have these
/// streams. If one of them is not there at all, none can, unless it was
/// `guessed`.
fn for_another_tool<'a>(
    error: &'a MediaError,
    said: &[StreamKind],
    guessed: bool,
) -> Option<&'a [StreamDesc]> {
    let MediaError::InputUnfit { holds, .. } = error else {
        return None;
    };
    let is_there = |kind: &StreamKind| holds.iter().any(|held| held.kind() == *kind);
    let is_worth_a_try =
        holds.is_empty() || said.iter().all(is_there) || (guessed && said.iter().any(is_there));
    is_worth_a_try.then_some(holds)
}

#[cfg(test)]
mod tests {
    use allmedia_media::{AudioCodec, VideoCodec};

    use super::*;

    #[test]
    fn another_tool_helps_only_when_there_is_something_to_work_with() {
        let (video, sound) = (StreamKind::Video, StreamKind::Audio);
        let vp9 = || StreamDesc::video(VideoCodec::Vp9);
        let opus = || StreamDesc::audio(AudioCodec::Opus);
        let helps = |holds: Vec<StreamDesc>, said: &[StreamKind], guessed| {
            for_another_tool(&MediaError::unfit("/v", "odd", holds), said, guessed).is_some()
        };
        assert!(helps(vec![vp9(), opus()], &[video, sound], false));
        assert!(helps(vec![], &[video], false), "nobody looked that far");
        assert!(!helps(vec![vp9()], &[video, sound], false));
        assert!(helps(vec![vp9()], &[video, sound], true));
        assert!(helps(vec![opus()], &[video, sound], true));
        assert!(!helps(vec![vp9()], &[sound], true));
        let damaged = MediaError::unreadable("/v", "it is cut short");
        assert!(for_another_tool(&damaged, &[video], true).is_none());
    }
}
