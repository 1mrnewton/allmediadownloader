//! Where the bytes of a job come from when its link is a page: a download
//! link that can be found again when it stops working.

use std::sync::{Arc, Mutex};

use allmedia_engine::{BoxFuture, EngineError, Source, SourceRequest};
use tracing::{info, warn};

use crate::{
    Failure,
    media::{Media, Plan},
};

/// Why a [`PageSource`] could not find a fresh link. The engine only knows
/// "the link expired"; the job's task reads the reason here.
pub(crate) type RefreshFailure = Arc<Mutex<Option<Failure>>>;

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
}

impl PageSource {
    /// `first` is the request the run's own extraction found.
    pub(crate) fn new(
        media: Media,
        link: SourceRequest,
        plan: Plan,
        first: SourceRequest,
        failure: RefreshFailure,
    ) -> Self {
        Self {
            media,
            link,
            plan,
            current: Mutex::new(first),
            failure,
        }
    }
}

impl Source for PageSource {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let request = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Box::pin(async move { Ok(request) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async move {
            info!(page = %self.link.url, "the download link expired; looking at the page again");
            match self.media.resolve(&self.link, &self.plan).await.download {
                Ok(found) => {
                    let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
                    current.clone_from(&found.request);
                    Ok(found.request)
                }
                Err(failure) => {
                    warn!(page = %self.link.url, kind = ?failure.kind, "no fresh link: {failure}");
                    *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(failure);
                    Err(EngineError::LinkExpired)
                }
            }
        })
    }
}
