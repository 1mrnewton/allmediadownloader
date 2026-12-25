//! Where the bytes of a job come from when its link is a page: a download
//! link that can be found again when it stops working.

use std::sync::{Arc, Mutex, MutexGuard};

use allmedia_engine::{BoxFuture, EngineError, Source, SourceRequest};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::{
    Failure,
    media::{Media, Plan},
};

/// Why a [`PageSource`] could not find a fresh link. The engine only knows
/// "the link expired"; the job's task reads the reason here.
pub(crate) type RefreshFailure = Arc<Mutex<Option<Failure>>>;

/// Resolves once `flag` is raised, or can't be any more because its owner
/// is gone.
pub(crate) async fn raised(flag: &mut watch::Receiver<bool>) {
    let _ = flag.wait_for(|up| *up).await.map(|_| ());
}

/// The download link an extractor found on a page.
///
/// Such links are signed and stop working after a while. When the server
/// refuses one, the engine asks for a fresh one: the page is extracted
/// again and the same format is looked up in what it offers now. The engine
/// checks that the new link is the same file before it goes on.
#[derive(Debug)]
pub(crate) struct PageSource {
    media: Media,
    /// The link the user added.
    link: SourceRequest,
    /// The job's selector and the format this run chose.
    plan: Plan,
    current: Mutex<SourceRequest>,
    failure: RefreshFailure,
    /// Raised when the download is told to stop.
    stop: watch::Receiver<bool>,
}

impl PageSource {
    /// `first` is the request the run's own extraction found.
    pub(crate) fn new(
        media: Media,
        link: SourceRequest,
        plan: Plan,
        first: SourceRequest,
        failure: RefreshFailure,
        stop: watch::Receiver<bool>,
    ) -> Self {
        Self {
            media,
            link,
            plan,
            current: Mutex::new(first),
            failure,
            stop,
        }
    }

    fn current(&self) -> MutexGuard<'_, SourceRequest> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn failure(&self) -> MutexGuard<'_, Option<Failure>> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Source for PageSource {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let request = self.current().clone();
        Box::pin(async move { Ok(request) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async move {
            // Every connection finds the link expired and asks in its turn.
            // One "no" from the page is the answer for all of them.
            if self.failure().is_some() {
                return Err(EngineError::LinkExpired);
            }
            info!(page = %self.link.url, "the download link expired; looking at the page again");
            let mut stop = self.stop.clone();
            let looked = tokio::select! {
                biased;
                // The engine does not look at a pause while it waits here,
                // and a site can take minutes to give up. With the old link
                // it goes on to its next request, sees the pause before it
                // sends anything, and ends as paused.
                () = raised(&mut stop) => return Ok(self.current().clone()),
                looked = self.media.resolve(&self.link, &self.plan) => looked,
            };
            match looked.download {
                Ok(found) => {
                    self.current().clone_from(&found.request);
                    Ok(found.request)
                }
                Err(failure) => {
                    // A direct link to a media file is its own page, and a
                    // page can go the way of its links. Either way what the
                    // user has is a link that no longer works, not a server
                    // that is broken.
                    let failure = if looked.refused {
                        Failure::from(EngineError::LinkExpired)
                    } else {
                        failure
                    };
                    warn!(page = %self.link.url, kind = ?failure.kind, "no fresh link: {failure}");
                    *self.failure() = Some(failure);
                    Err(EngineError::LinkExpired)
                }
            }
        })
    }
}
