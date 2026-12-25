//! One run of one job, in its own task, and the messages it sends back to the
//! actor. The task never touches job state or the database itself.

use std::{path::PathBuf, sync::Arc};

use allmedia_engine::{
    DownloadControl, DownloadRequest, Engine, Outcome, ProbeInfo, ResumeState, Source,
    SourceRequest, UrlSource,
};
use allmedia_store::JobId;
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
};
use tracing::error;

use crate::{media::Media, naming::part_path};

/// Messages from download tasks back to the actor.
pub(crate) enum Internal {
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
    /// The task panicked, so no `Finished` will come. Sent by the watcher
    /// that [`JobTask::spawn`] starts.
    Crashed { id: JobId, generation: u64 },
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
