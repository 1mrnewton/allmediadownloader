//! Bringing one part to disk.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use allmedia_engine::{
    BoxFuture, DownloadRequest, Engine, EngineError, Outcome, Source, SourceRequest,
};
use allmedia_stream::{Cancel, ProgressFn, StreamError, Throttle};
use tokio::sync::watch;

use crate::{
    AssemblyOptions, PartError, StreamFetch,
    folder::{WorkFolder, blocking},
    pieces,
    record::{Saved, StreamProgress},
    shared::{Live, Shared, raised},
    throttle::SharedLimit,
};

/// How often a stream may ask for a fresh link without having got a single
/// piece with the last one.
const MAX_REFRESHES: u32 = 3;

/// How long a stream's folder may be held by a fetch that is ending. A fetch
/// waits two seconds by itself before it says that the folder is busy.
const LONGEST_BUSY: Duration = Duration::from_secs(5);
const BUSY_AGAIN: Duration = Duration::from_millis(100);

/// What the parts of one run share.
#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) engine: Engine,
    pub(crate) options: AssemblyOptions,
    pub(crate) folder: WorkFolder,
    pub(crate) shared: Arc<Shared>,
}

impl Run {
    /// Downloads the file part at `index`. `Ok` when it is complete, and
    /// when it was stopped; the part's state tells which.
    pub(crate) async fn file(
        &self,
        index: usize,
        source: Arc<dyn Source>,
    ) -> Result<(), PartError> {
        let dest = self.folder.file(index);
        let saved = self.shared.saved(index);
        // A complete file that no longer counts must not be taken for this
        // one when the run is cut off.
        remove(&dest).await.map_err(EngineError::Io)?;

        let (paused, seen) = watch::channel(false);
        let source = Arc::new(Stoppable {
            inner: source,
            last: Mutex::new(None),
            paused: seen,
        });
        // The engine does not look at a pause while it asks what the file
        // is, and a server can take its time over that. So it is asked here.
        let probe = tokio::select! {
            biased;
            () = self.shared.halted() => return Ok(()),
            probe = self.engine.probe(&*source) => probe?,
        };
        let mut request = DownloadRequest::new(source, dest);
        request.options = self.options.files.clone();
        request.options.part_path = None;
        request.probe = Some(probe);
        request.resume = match saved {
            Saved::File(state) => Some(state),
            _ => None,
        };

        let handle = self.engine.start(request);
        let control = handle.control();
        self.shared.moves(index, Live::File(control.clone()));
        let ended = handle.wait();
        tokio::pin!(ended);
        let ended = tokio::select! {
            ended = &mut ended => ended,
            () = self.shared.halted() => {
                control.pause();
                // In this order: a look for a fresh link that ends now must
                // find the engine paused.
                paused.send_replace(true);
                ended.await
            }
        };
        match ended {
            Ok(Outcome::Completed { bytes, .. }) => {
                self.shared.stand(index, Saved::Complete { bytes });
                Ok(())
            }
            Ok(Outcome::Paused(state)) => {
                let saved = state.map_or(Saved::Nothing, Saved::File);
                self.shared.stand(index, saved);
                Ok(())
            }
            Err(error) => {
                self.shared.stand_here(index);
                Err(error.into())
            }
        }
    }

    /// Fetches the stream part at `index`; see [`Run::file`].
    pub(crate) async fn stream(
        &self,
        index: usize,
        stream: Arc<dyn StreamFetch>,
    ) -> Result<(), PartError> {
        let folder = self.folder.stream(index);
        let failed = |error| StreamError::Io {
            path: folder.clone(),
            source: error,
        };
        let forget = {
            let folder = folder.clone();
            blocking(move || pieces::forget(&folder)).await
        };
        forget.and_then(|done| done).map_err(failed)?;

        let limits = &self.options.files.limit;
        // One share for the whole part, given back when it ends.
        let throttle: Arc<dyn Throttle> =
            Arc::new(SharedLimit::new(self.engine.global_limit(), limits));
        let mut options = self.options.streams.clone();
        let parallel = options.parallel.max(1);
        options.throttle = Some(throttle);
        options.progress = Some(ProgressFn::new({
            let shared = Arc::clone(&self.shared);
            move |now: allmedia_stream::Progress| {
                let now = StreamProgress {
                    bytes: now.bytes,
                    pieces: now.pieces_done,
                    pieces_total: now.pieces_total,
                };
                shared.moves(index, Live::Stream { now, parallel });
            }
        }));

        let ended = self.fetch(index, &*stream, &folder, options).await;
        // The fetch is over, whatever came of it, and reports no more.
        self.shared.stand_here(index);
        let Some(fetched) = ended? else {
            return Ok(());
        };
        let listed = {
            let folder = folder.clone();
            blocking(move || pieces::save(&folder, &fetched)).await
        };
        let bytes = listed.and_then(|bytes| bytes).map_err(failed)?;
        self.shared.stand(index, Saved::Complete { bytes });
        Ok(())
    }

    /// Fetches until every piece is there, with fresh links where the old
    /// ones run out. `None` when it was stopped.
    async fn fetch(
        &self,
        index: usize,
        stream: &dyn StreamFetch,
        folder: &Path,
        options: allmedia_stream::FetchOptions,
    ) -> Result<Option<allmedia_stream::Fetched>, StreamError> {
        let mut busy_since = None;
        let mut refreshes = 0;
        let mut pieces_then = self.shared.pieces(index);
        loop {
            let mut options = options.clone();
            let cancel = Cancel::new();
            options.cancel = cancel.clone();
            let fetch = stream.fetch(folder, options);
            tokio::pin!(fetch);
            let (result, stopped) = tokio::select! {
                result = &mut fetch => (result, false),
                () = self.shared.halted() => {
                    cancel.cancel();
                    (fetch.await, true)
                }
            };
            let error = match result {
                Ok(fetched) => return Ok(Some(fetched)),
                Err(StreamError::Cancelled) if stopped => return Ok(None),
                Err(error) => error,
            };
            match error {
                StreamError::Busy { .. } => {
                    let since = *busy_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= LONGEST_BUSY {
                        return Err(error);
                    }
                    tokio::select! {
                        () = self.shared.halted() => return Ok(None),
                        () = tokio::time::sleep(BUSY_AGAIN) => {}
                    }
                }
                StreamError::Expired { .. } => {
                    let pieces = self.shared.pieces(index);
                    if pieces > pieces_then {
                        refreshes = 0;
                    }
                    pieces_then = pieces;
                    if refreshes >= MAX_REFRESHES {
                        return Err(error);
                    }
                    refreshes += 1;
                    let fresh = tokio::select! {
                        biased;
                        () = self.shared.halted() => return Ok(None),
                        fresh = stream.refresh() => fresh,
                    };
                    match fresh {
                        Ok(()) => {}
                        Err(none) if none.is_expired() => return Err(error),
                        Err(other) => return Err(other),
                    }
                }
                error => return Err(error),
            }
        }
    }
}

async fn remove(path: &Path) -> std::io::Result<()> {
    let path = path.to_owned();
    let removed = blocking(move || std::fs::remove_file(path)).await?;
    match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// A part's source, which does not keep a pause waiting.
///
/// The engine waits for a request and for a fresh link without looking at a
/// pause. After one it gets the request it had, and sees the pause before it
/// sends anything.
#[derive(Debug)]
struct Stoppable {
    inner: Arc<dyn Source>,
    /// The request the engine has.
    last: Mutex<Option<SourceRequest>>,
    paused: watch::Receiver<bool>,
}

impl Stoppable {
    async fn unless_paused(
        &self,
        ask: BoxFuture<'_, Result<SourceRequest, EngineError>>,
    ) -> Result<SourceRequest, EngineError> {
        let had = || {
            let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            last.clone().ok_or(EngineError::LinkExpired)
        };
        let request = tokio::select! {
            biased;
            () = raised(self.paused.clone()) => return had(),
            request = ask => request?,
        };
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(request.clone());
        Ok(request)
    }
}

impl Source for Stoppable {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(self.unless_paused(self.inner.request()))
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(self.unless_paused(self.inner.refresh()))
    }
}
