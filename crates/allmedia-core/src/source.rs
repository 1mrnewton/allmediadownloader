//! Where the bytes of a job come from when its link is a page: download
//! links that can be found again when they stop working.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use allmedia_engine::{BoxFuture, EngineError, Source, SourceRequest};
use allmedia_net::shown;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::{
    Failure,
    media::{Media, Plan},
};

/// How long links that were found for one part of a download count as fresh
/// for the other. The parts of a video expire together; one that expires
/// later is worth another look.
const FRESH: Duration = Duration::from_secs(60);

/// Resolves once `flag` is raised, or can't be any more because its owner
/// is gone.
pub(crate) async fn raised(flag: &mut watch::Receiver<bool>) {
    let _ = flag.wait_for(|up| *up).await.map(|_| ());
}

/// The download links an extractor found on a page: one for each part of
/// the download, and so mostly just one.
///
/// Such links are signed and stop working after a while. When the server
/// refuses one, the page is extracted again and the same formats are looked
/// up in what it offers now. One look brings fresh links for all parts.
/// Whoever downloads a part checks that the new link leads to the same bytes
/// before it goes on.
#[derive(Debug)]
pub(crate) struct PageLinks {
    media: Media,
    /// The link the user added.
    link: SourceRequest,
    /// The job's selector and the formats this run chose.
    plan: Plan,
    current: Mutex<Links>,
    /// Why no fresh links could be found. Who downloads only knows "the link
    /// expired"; the job's task reads the reason here.
    failure: Mutex<Option<Failure>>,
    /// Held by the one that looks at the page.
    looking: tokio::sync::Mutex<()>,
    /// Raised when the download is told to stop.
    stop: watch::Receiver<bool>,
}

#[derive(Debug)]
struct Links {
    /// By part.
    requests: Vec<SourceRequest>,
    /// How often the page was looked at again.
    look: u64,
    /// The look each part last got its link from.
    given: Vec<u64>,
    /// When the last look was over.
    found: Instant,
}

/// The page has no link for this part any more, or could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoFreshLink;

impl PageLinks {
    /// `first` are the requests the run's own extraction found, by part.
    pub(crate) fn new(
        media: Media,
        link: SourceRequest,
        plan: Plan,
        first: Vec<SourceRequest>,
        stop: watch::Receiver<bool>,
    ) -> Self {
        Self {
            media,
            link,
            plan,
            current: Mutex::new(Links {
                given: vec![0; first.len()],
                requests: first,
                look: 0,
                found: Instant::now(),
            }),
            failure: Mutex::default(),
            looking: tokio::sync::Mutex::default(),
            stop,
        }
    }

    fn links(&self) -> MutexGuard<'_, Links> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn failure(&self) -> MutexGuard<'_, Option<Failure>> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Why there was no fresh link, if one was asked for and there was none.
    pub(crate) fn take_failure(&self) -> Option<Failure> {
        self.failure().take()
    }

    /// The link of part `index` as it was found last.
    fn request(&self, index: usize) -> Option<SourceRequest> {
        let mut links = self.links();
        let look = links.look;
        *links.given.get_mut(index)? = look;
        links.requests.get(index).cloned()
    }

    /// The link another part's look found a moment ago, if this part has not
    /// had it yet.
    fn news(&self, index: usize) -> Option<SourceRequest> {
        let is_new = {
            let links = self.links();
            *links.given.get(index)? < links.look && links.found.elapsed() < FRESH
        };
        is_new.then(|| self.request(index)).flatten()
    }

    /// A fresh link for part `index`, whose last one was refused.
    pub(crate) async fn refresh(&self, index: usize) -> Result<SourceRequest, NoFreshLink> {
        let mut stop = self.stop.clone();
        let found = tokio::select! {
            biased;
            // The engine does not look at a pause while it waits here, and a
            // site can take minutes to give up. With the old link it goes on
            // to its next request, sees the pause before it sends anything,
            // and ends as paused.
            () = raised(&mut stop) => None,
            found = self.look(index) => Some(found?),
        };
        found.or_else(|| self.request(index)).ok_or(NoFreshLink)
    }

    async fn look(&self, index: usize) -> Result<SourceRequest, NoFreshLink> {
        let _one_at_a_time = self.looking.lock().await;
        // Every connection of every part finds its link expired and asks in
        // its turn. One "no" from the page is the answer for all of them.
        if self.failure().is_some() {
            return Err(NoFreshLink);
        }
        if let Some(request) = self.news(index) {
            return Ok(request);
        }
        info!(page = %shown(&self.link.url), "the download link expired; looking at the page again");
        let looked = self.media.resolve(&self.link, &self.plan, false).await;
        let failure = match looked.download {
            Ok(found) => {
                let requests = found.into_requests();
                let mut links = self.links();
                if requests.len() == links.requests.len() {
                    links.requests = requests;
                    links.look += 1;
                    links.found = Instant::now();
                    drop(links);
                    return self.request(index).ok_or(NoFreshLink);
                }
                // The same formats are the same parts, so this is a page
                // that has become something else.
                Failure::from(EngineError::LinkExpired)
            }
            // A direct link to a media file is its own page, and a page can
            // go the way of its links. Either way what the user has is a
            // link that no longer works, not a server that is broken.
            Err(_) if looked.refused => EngineError::LinkExpired.into(),
            Err(failure) => failure,
        };
        warn!(page = %shown(&self.link.url), kind = ?failure.kind, "no fresh link: {failure}");
        *self.failure() = Some(failure);
        Err(NoFreshLink)
    }
}

/// One part of [`PageLinks`], for the engine.
#[derive(Debug)]
pub(crate) struct PageSource {
    links: Arc<PageLinks>,
    index: usize,
}

impl PageSource {
    pub(crate) fn new(links: Arc<PageLinks>, index: usize) -> Self {
        Self { links, index }
    }
}

impl Source for PageSource {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let request = self.links.request(self.index);
        Box::pin(async move { request.ok_or(EngineError::LinkExpired) })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async move {
            let fresh = self.links.refresh(self.index).await;
            fresh.map_err(|NoFreshLink| EngineError::LinkExpired)
        })
    }
}
