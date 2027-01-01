//! Bringing one part to disk.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use allmedia_engine::{
    BoxFuture, DownloadRequest, Engine, EngineError, Outcome, ProbeInfo, Source, SourceRequest,
};
use allmedia_net::{NetError, RetryPolicy, StatusCode};
use allmedia_stream::{Cancel, Connections, ProgressFn, StreamError, Throttle};
use tokio::sync::watch;

use crate::{
    AssemblyOptions, PartError, PartRole, StreamFetch,
    folder::{WorkFolder, blocking},
    pieces,
    record::{Saved, StreamProgress},
    room::Space,
    shared::{Live, Shared, raised},
    throttle::SharedLimit,
};

/// How often a stream may ask for a fresh link without having got a single
/// piece with the last one.
const MAX_REFRESHES: u32 = 3;

/// How many runs in a row a server can turn away with 429 or 503, without a
/// time it can be asked again, before a file that comes in one piece is given
/// up. As many as in the engine, which repeats nothing of such a file here.
const MAX_REFUSALS: u32 = 3;

/// How long a stream that is given up has to leave its folder in order. That
/// takes a moment, unless the disk is slow, and whoever removes the folder
/// copes with a stream that has not left it.
const LET_GO: Duration = Duration::from_secs(1);

/// What the parts of one run share.
#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) engine: Engine,
    pub(crate) options: AssemblyOptions,
    pub(crate) folder: WorkFolder,
    pub(crate) shared: Arc<Shared>,
    /// What all parts share, if there is a limit for the whole.
    pub(crate) connections: Option<Connections>,
    pub(crate) roles: Vec<PartRole>,
    pub(crate) space: Arc<Space>,
}

/// How many of `all` connections each of `parts` takes if it is a file, for as
/// long as it downloads. `None` stands for a part that is complete.
///
/// Sound is a small part of a video, and has a small part of them.
fn shares(all: usize, parts: &[Option<PartRole>]) -> Vec<usize> {
    let wants = parts.iter().flatten().count();
    let quarter = (all / 4).max(1);
    let share = |part: &Option<PartRole>| match part {
        None => 0,
        Some(_) if wants == 1 => all,
        Some(PartRole::Sound) => quarter,
        Some(PartRole::Video) => all.saturating_sub(quarter * (wants - 1)).max(1),
    };
    parts.iter().map(share).collect()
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
            probe = self.probe(&*source) => probe?,
        };
        if probe.packed.is_some() {
            return Err(packed().into());
        }
        let mut request = DownloadRequest::new(source, dest.clone());
        request.options = self.options.files.clone();
        request.options.part_path = None;
        // Without ranges the engine downloads on one connection, and does not
        // look at a pause while it waits to try again. So it tries once, and
        // the wait is here. It starts from zero each time either way.
        let retries = if probe.segmentable() {
            0
        } else {
            std::mem::take(&mut request.options.max_retries)
        };
        request.probe = Some(probe);
        request.resume = match saved {
            Saved::File(state) => Some(state),
            _ => None,
        };

        // Its size is known, and what it has to wait for can take long.
        let _taken = match &self.connections {
            Some(all) => {
                let share = self.share(index, all.most());
                request.options.connections = share;
                let total = request.probe.as_ref().and_then(|probe| probe.total);
                self.shared.moves(index, Live::Waiting { total });
                let taken = tokio::select! {
                    biased;
                    () = self.shared.halted() => None,
                    taken = all.take(share) => Some(taken),
                };
                if taken.is_none() {
                    self.shared.stand_here(index);
                    return Ok(());
                }
                taken
            }
            None => None,
        };

        let (mut failures, mut refusals) = (0, 0);
        let ended = loop {
            match self.download(index, request.clone(), &paused).await {
                Err(error) if failures < retries && is_transient(&error) => {
                    let refused = refusal(&error);
                    refusals = refused.map_or(0, |_| refusals + 1);
                    if refusals >= MAX_REFUSALS {
                        break Err(error);
                    }
                    failures += 1;
                    self.shared.stand(index, Saved::Nothing);
                    let wait = retry_wait(self.options.files.retry_delay, failures)
                        .max(refused.unwrap_or_default());
                    tokio::select! {
                        biased;
                        () = self.shared.halted() => return Ok(()),
                        () = tokio::time::sleep(wait) => {}
                    }
                }
                ended => break ended,
            }
        };
        match ended {
            // Packed after all, which the probe didn't say.
            Ok(Outcome::Completed { path, .. }) if path != dest => {
                self.shared.stand(index, Saved::Nothing);
                remove(&path).await.map_err(EngineError::Io)?;
                Err(packed().into())
            }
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

    /// See [`shares`]. A part that is complete by now leaves its own to the
    /// others.
    fn share(&self, index: usize, all: usize) -> usize {
        let missing = self.shared.incomplete();
        let role = |(index, role): (usize, &PartRole)| missing.contains(&index).then_some(*role);
        let parts: Vec<_> = self.roles.iter().enumerate().map(role).collect();
        shares(all, &parts)[index].max(1)
    }

    /// Asks what the file is, in its turn.
    async fn probe(&self, source: &dyn Source) -> Result<ProbeInfo, EngineError> {
        let _taken = match &self.connections {
            Some(all) => Some(all.take(1).await),
            None => None,
        };
        self.engine.probe(source).await
    }

    /// Has the engine download a file part, until it ends or is stopped.
    /// `paused` is raised once the engine is paused.
    async fn download(
        &self,
        index: usize,
        request: DownloadRequest,
        paused: &watch::Sender<bool>,
    ) -> Result<Outcome, EngineError> {
        let handle = self.engine.start(request);
        let control = handle.control();
        self.shared.moves(index, Live::File(control.clone()));
        let ended = handle.wait();
        tokio::pin!(ended);
        tokio::select! {
            ended = &mut ended => ended,
            () = self.shared.halted() => {
                control.pause();
                // In this order: an engine that gets its request now must
                // find itself paused.
                paused.send_replace(true);
                tokio::select! {
                    biased;
                    () = self.shared.dropped() => {
                        control.cancel();
                        ended.await
                    }
                    ended = &mut ended => ended,
                }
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
        if let Some(all) = &self.connections {
            options.parallel = all.most();
            options.connections = Some(all.clone());
        }
        options.throttle = Some(throttle);
        options.sync_every = self.options.files.sync_every;
        options.room = Some(Arc::new(self.space.of_part(index)));
        options.progress = Some(ProgressFn::new({
            let shared = Arc::clone(&self.shared);
            move |now: allmedia_stream::Progress| {
                let live = Live::Stream {
                    now: StreamProgress {
                        bytes: now.bytes,
                        pieces: now.pieces_done,
                        pieces_total: now.pieces_total,
                        total: now.total,
                    },
                    kept: now.kept,
                    estimated: now.estimated,
                    active: now.active,
                };
                shared.moves(index, live);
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
                    let given_up = async {
                        self.shared.dropped().await;
                        tokio::time::sleep(LET_GO).await;
                    };
                    tokio::select! {
                        result = &mut fetch => (result, true),
                        () = given_up => return Ok(None),
                    }
                }
            };
            let error = match result {
                Ok(fetched) => return Ok(Some(fetched)),
                Err(StreamError::Cancelled) if stopped => return Ok(None),
                Err(error) => error,
            };
            match error {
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

/// Whether the same request may go better in a moment, as the engine sees it.
fn is_transient(error: &EngineError) -> bool {
    match error {
        EngineError::Net(NetError::Transport(_)) => true,
        EngineError::Net(error) => error.status().is_some_and(RetryPolicy::is_retryable_status),
        // Mostly a connection that broke in the middle of the file.
        EngineError::Protocol(_) => true,
        // One that has named a time is not asked before it.
        EngineError::RateLimited { wait, .. } => wait.is_none(),
        _ => false,
    }
}

/// How long a server that turned a request away with 429 or 503 wants to wait,
/// if that is what went wrong. Zero if it doesn't say.
fn refusal(error: &EngineError) -> Option<Duration> {
    let (EngineError::Net(answer) | EngineError::RateLimited { answer, .. }) = error else {
        return None;
    };
    let is_refusal = matches!(
        answer.status(),
        Some(StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE)
    );
    is_refusal.then(|| answer.retry_after().unwrap_or_default())
}

/// The wait before retry number `failures`, as in the engine: it doubles
/// with every failure, up to 32 times `base`.
fn retry_wait(base: Duration, failures: u32) -> Duration {
    base.saturating_mul(1 << (failures.clamp(1, 6) - 1))
}

async fn remove(path: &Path) -> std::io::Result<()> {
    let path = path.to_owned();
    let removed = blocking(move || std::fs::remove_file(path)).await?;
    match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The server packed a part on its own, which the media backends can't read.
fn packed() -> EngineError {
    EngineError::Protocol("the server sends this part packed, though it was asked not to".into())
}

/// A part's source, which does not keep a pause waiting.
///
/// The engine starts by asking for the request, and that is the one wait in
/// which it does not look at a pause. After a pause it gets the request the
/// source gave before, and sees the pause before it sends anything.
#[derive(Debug)]
struct Stoppable {
    inner: Arc<dyn Source>,
    /// The latest request of the source.
    last: Mutex<Option<SourceRequest>>,
    paused: watch::Receiver<bool>,
}

impl Stoppable {
    async fn request_or_last(&self) -> Result<SourceRequest, EngineError> {
        let last = || self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let request = tokio::select! {
            biased;
            () = raised(self.paused.clone()) => {
                return last().clone().ok_or(EngineError::LinkExpired);
            }
            request = self.inner.request() => request?,
        };
        *last() = Some(request.clone());
        Ok(request)
    }
}

impl Source for Stoppable {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(self.request_or_last())
    }

    /// The engine stops waiting for this by itself.
    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        self.inner.refresh()
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::Url;

    use super::*;

    #[test]
    fn the_parts_of_a_download_share_its_connections() {
        use PartRole::{Sound, Video};
        let of = |all, parts: &[Option<PartRole>]| shares(all, parts);
        assert_eq!(of(8, &[Some(Video)]), [8]);
        assert_eq!(of(8, &[Some(Video), Some(Sound)]), [6, 2]);
        assert_eq!(of(2, &[Some(Video), Some(Sound)]), [1, 1]);
        // In turn.
        assert_eq!(of(1, &[Some(Video), Some(Sound)]), [1, 1]);
        // One that is complete needs none.
        assert_eq!(of(8, &[None, Some(Sound)]), [0, 8]);
    }

    #[test]
    fn a_stream_waits_for_a_server_as_long_as_a_file_does() {
        let options = AssemblyOptions::default();
        let waited = |delay: Duration, retries: u32| -> Duration {
            (1..=retries).map(|times| retry_wait(delay, times)).sum()
        };
        let (file, stream) = (options.files, options.streams);
        let file = waited(file.retry_delay, file.max_retries);
        let stream = waited(stream.retry_delay, stream.piece_retries);
        assert!(stream >= file, "{stream:?} and {file:?}");
        assert!(stream < file * 2, "{stream:?} and {file:?}");
    }

    #[test]
    fn only_what_can_get_better_is_tried_again() {
        let status = |code| {
            EngineError::Net(NetError::Status {
                status: StatusCode::from_u16(code).expect("a status"),
                url: Box::new(Url::parse("https://cdn.example/v.mp4").expect("a url")),
                retry_after: None,
            })
        };
        assert!(is_transient(&status(503)));
        for (wait, is_again) in [(None, true), (Some(Duration::from_secs(60)), false)] {
            let EngineError::Net(answer) = status(429) else {
                unreachable!("made above");
            };
            let limited = EngineError::RateLimited { wait, answer };
            assert_eq!(is_transient(&limited), is_again);
            assert_eq!(refusal(&limited), Some(Duration::ZERO));
        }
        assert_eq!(refusal(&status(500)), None);
        assert!(is_transient(&EngineError::Protocol("cut short".into())));
        assert!(!is_transient(&status(404)));
        assert!(!is_transient(&EngineError::LinkExpired));
        assert!(!is_transient(&EngineError::Io(std::io::Error::other(
            "full"
        ))));
    }

    #[test]
    fn the_wait_doubles_up_to_a_limit() {
        let base = Duration::from_millis(500);
        let waits = [1, 2, 3, 6, 7, 100].map(|failures| retry_wait(base, failures).as_millis());
        assert_eq!(waits, [500, 1000, 2000, 16_000, 16_000, 16_000]);
        assert_eq!(retry_wait(Duration::MAX, 9), Duration::MAX);
    }
}
