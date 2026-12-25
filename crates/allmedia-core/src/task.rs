//! One run of one job, in its own task, and the messages it sends back to the
//! actor. The task never touches job state or the database itself.

use std::{path::PathBuf, sync::Arc};

use allmedia_engine::{
    DownloadControl, DownloadRequest, Engine, EngineError, Outcome, ProbeInfo, Progress,
    ResumeState, Source, SourceRequest, UrlSource,
};
use allmedia_extract::types::MediaInfo;
use allmedia_store::JobId;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::AbortHandle,
};
use tracing::error;

use crate::{
    Failure, FailureKind,
    media::{Download, Facts, Looked, Media, Plan, can_choose, choice_gone},
    naming::part_path,
    source::{PageSource, RefreshFailure},
};

/// Messages from download tasks back to the actor.
pub(crate) enum Internal {
    /// The link was a page, and this is what it told: the title, the site,
    /// the format chosen. Sent before anything else, so a job that fails
    /// later (no format to download, a probe that is refused) still has its
    /// title.
    Learned {
        id: JobId,
        generation: u64,
        facts: Facts,
    },
    /// The page has been read and its media is the user's to choose from
    /// ([`JobTask::ask`]). The run is over: no `Finished` follows.
    Offered {
        id: JobId,
        generation: u64,
        info: Box<MediaInfo>,
    },
    /// What the user chose is not on the page ([`JobTask::chosen`]). The run
    /// is over: no `Finished` follows.
    ChoiceGone {
        id: JobId,
        generation: u64,
        failure: Failure,
    },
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
        control: RunControl,
    },
    Finished {
        id: JobId,
        generation: u64,
        result: Result<Outcome, Failure>,
    },
    /// The task panicked, so no `Finished` will come. Sent by the watcher
    /// that [`JobTask::spawn`] starts.
    Crashed { id: JobId, generation: u64 },
}

/// Status and pause of a run whose download has started.
pub(crate) struct RunControl {
    download: DownloadControl,
    /// Raised to end a look for a fresh link, which the engine waits for
    /// without watching for a pause.
    stop: watch::Sender<bool>,
}

impl RunControl {
    /// Asks the download to stop; `Finished` follows once it has.
    pub(crate) fn pause(&self) {
        // In this order: whoever sees the flag must find the pause too.
        self.download.pause();
        self.stop.send_replace(true);
    }

    pub(crate) fn progress(&self) -> Progress {
        self.download.progress()
    }

    pub(crate) fn resume_state(&self) -> Option<ResumeState> {
        self.download.resume_state()
    }
}

/// One download's life: find the media, probe, get a destination, download.
pub(crate) struct JobTask {
    pub(crate) id: JobId,
    pub(crate) generation: u64,
    pub(crate) engine: Engine,
    pub(crate) media: Media,
    pub(crate) itx: mpsc::UnboundedSender<Internal>,
    /// The link the user added.
    pub(crate) link: SourceRequest,
    /// How the job chooses its format.
    pub(crate) plan: Plan,
    /// Stop once a media has been found, so that the user can choose its
    /// format.
    pub(crate) ask: bool,
    /// The user chose what `plan` says, and no run has begun a file with it.
    /// The choice may have been made without knowing what the page offers.
    pub(crate) chosen: bool,
    pub(crate) connections: usize,
    pub(crate) resume: Option<ResumeState>,
}

impl JobTask {
    /// Runs the job in a task of its own and returns the handle that aborts
    /// it (safe only until the engine has been started).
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

    async fn run(self) {
        let (id, generation) = (self.id, self.generation);
        let finish = |result| {
            let _ = self.itx.send(Internal::Finished {
                id,
                generation,
                result,
            });
        };

        let Looked {
            mut facts,
            media,
            download,
            ..
        } = self.media.resolve(&self.link, &self.plan).await;
        // If no format can be downloaded there is nothing to ask, and the
        // job fails below with the reason.
        let choosable = media.filter(|info| can_choose(info).is_ok());
        let has_others = choosable.is_some();
        let offered = choosable.filter(|_| self.ask);
        if offered.is_some()
            && let Some(facts) = &mut facts
        {
            // What the selector would take is not the user's choice.
            facts.format = None;
        }
        // An ordinary file has nothing to tell, and its link is all there
        // is. What was found on a page can be found there again when the
        // link stops working; the format is the one this run chose.
        let again = facts.as_ref().map(|facts| Plan {
            selector: self.plan.selector.clone(),
            remembered: facts.format.clone(),
        });
        if let Some(facts) = facts {
            let _ = self.itx.send(Internal::Learned {
                id,
                generation,
                facts,
            });
        }
        if let Some(info) = offered {
            let _ = self.itx.send(Internal::Offered {
                id,
                generation,
                info,
            });
            return;
        }
        let Download { request, name } = match download {
            Ok(download) => download,
            // Another choice may work where this one does not. A page that
            // offers nothing, or could not be read, says so itself.
            Err(e) if self.chosen && (has_others || e.kind == FailureKind::FormatGone) => {
                let _ = self.itx.send(Internal::ChoiceGone {
                    id,
                    generation,
                    failure: choice_gone(e),
                });
                return;
            }
            Err(e) => return finish(Err(e)),
        };
        let no_fresh_link = RefreshFailure::default();
        let (stop, stopped) = watch::channel(false);
        let source: Arc<dyn Source> = match again {
            None => Arc::new(UrlSource(request)),
            Some(plan) => Arc::new(PageSource::new(
                self.media.clone(),
                self.link.clone(),
                plan,
                request,
                no_fresh_link.clone(),
                stopped,
            )),
        };
        let probe = match self.engine.probe(&*source).await {
            Ok(p) => p,
            Err(e) => return finish(Err(e.into())),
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
            control: RunControl {
                download: handle.control(),
                stop,
            },
        });
        finish(handle.wait().await.map_err(|e| {
            // The engine only says that the link expired; the source knows
            // why there was no other.
            let why = match e {
                EngineError::LinkExpired => no_fresh_link
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                _ => None,
            };
            why.unwrap_or_else(|| Failure::from(e))
        }));
    }
}
