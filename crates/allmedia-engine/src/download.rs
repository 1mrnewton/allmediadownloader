mod answer;
mod control;
mod disk;
mod finish;
mod link;
mod options;
mod partial;
mod resume;
mod segment;
mod shared;
mod single;
mod waits;
mod workers;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[cfg(doc)]
use allmedia_net::SendOptions;
use allmedia_net::{Net, shown};
use tokio::{sync::watch, task::JoinSet};
use tracing::{info, warn};

use self::answer::{EtagTrust, FileMeta, strong_etag};
use self::disk::{keep_synced, patience, sync};
use self::finish::finish;
#[cfg(doc)]
use self::link::refresh;
use self::link::{Current, Seat};
use self::partial::{Partial, discard, is_there, open_part_file};
use self::shared::{Shared, Signal, UNKNOWN};
use self::single::run_single;
use self::waits::stopped;
use self::workers::Workers;
use crate::{
    EngineError, ProbeInfo, RateLimiter, RateShare, SegmentTable, Source, SourceRequest,
    error::PartFileGone, file::PartFile, limits::Limits, probe, room, synced::Synced,
    traffic::Traffic, watch::Watch,
};

pub use control::{DownloadControl, DownloadHandle};
pub use options::{DownloadOptions, DownloadRequest, FileCheck, Outcome};
pub use resume::ResumeState;

/// The accelerator. Cheap to clone; clones share the connection pool and the
/// engine-wide speed limit.
#[derive(Debug, Clone)]
pub struct Engine {
    pub(crate) net: Net,
    global_limit: RateLimiter,
}

impl Engine {
    pub fn new(net: Net) -> Self {
        Self {
            net,
            global_limit: RateLimiter::unlimited(),
        }
    }

    /// Speed limit shared by every download of this engine. Change it live
    /// with [`RateLimiter::set_rate`].
    ///
    /// It is divided evenly between the downloads that are running: one on
    /// a single connection gets as much as one on eight, and what a
    /// download doesn't use goes to the others. Together they stay on the
    /// limit.
    pub fn global_limit(&self) -> &RateLimiter {
        &self.global_limit
    }

    /// Size, range support and filename, without downloading the file.
    ///
    /// If the server refuses with a 403 it is asked again after 0.5, 1 and 2
    /// seconds, because it may allow one connection only and still count the
    /// last one. So a link that is really dead takes 3.5 seconds. A 429 or
    /// 503 is repeated by [`Net`] as its [`RetryPolicy`] says: by default
    /// with the same waits, or those the server asks for in `Retry-After`, up
    /// to 30 seconds each. One that asks for more is not asked again:
    /// [`EngineError::RateLimited`]. Drop the future to stop waiting.
    ///
    /// [`RetryPolicy`]: allmedia_net::RetryPolicy
    pub async fn probe(&self, source: &dyn Source) -> Result<ProbeInfo, EngineError> {
        let req = source.request().await?;
        let probed = probe::probe(&self.net, &req).await;
        probed.map_err(|e| e.into_ending(&self.net))
    }

    /// Starts a download in the background. Needs a tokio runtime.
    pub fn start(&self, request: DownloadRequest) -> DownloadHandle {
        let (stop_tx, _) = watch::channel(Signal::Run);
        let shared = Arc::new(Shared {
            table: Mutex::new(None),
            meta: Mutex::new(None),
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(UNKNOWN),
            traffic: Traffic::default(),
            limits: Limits::default(),
            signal: stop_tx,
            claimable: watch::Sender::new(true),
            marks: Mutex::default(),
            synced: Synced::default(),
        });
        let (engine, of_run) = (self.clone(), shared.clone());
        let task = tokio::spawn(async move {
            let net = engine.net.clone();
            let ended = run(engine, request, of_run).await;
            ended.map_err(|e| e.into_ending(&net))
        });
        DownloadHandle { shared, task }
    }
}

/// How long a disk has to delete a file that nobody needs any more, until the
/// download ends without knowing.
const CLEAN_UP: Duration = Duration::from_secs(1);

async fn run(
    engine: Engine,
    request: DownloadRequest,
    shared: Arc<Shared>,
) -> Result<Outcome, EngineError> {
    let look = async {
        let req = request.source.request().await?;
        let info = match request.probe.clone() {
            Some(info) => info,
            None => probe::probe(&engine.net, &req).await?,
        };
        Ok::<_, EngineError>((req, info))
    };
    let mut signal = shared.signal.subscribe();
    let (req, info) = tokio::select! {
        biased;
        // Nothing was done yet: what there was to resume is still there.
        _ = stopped(&mut signal) => {
            let resume = request.resume.filter(|_| !shared.is_cancelled());
            return Ok(Outcome::Paused(resume));
        }
        found = look => found?,
    };
    if let Some(total) = info.total {
        shared.total.store(total, Ordering::Relaxed);
    }
    info!(
        url = %shown(&info.url),
        total = info.total,
        ranges = info.ranges,
        "download starting"
    );

    let Some(mut partial) = Partial::find(&request, &info, &shared).await? else {
        return Ok(Outcome::Paused(None));
    };
    let path = partial.path.clone();
    let is_beside = partial.beside().is_some();
    let mut held = partial.file.take();
    let ended = if info.segmentable() {
        run_segmented(&engine, &request, req, &info, partial, &shared, &mut held).await
    } else {
        run_single(&engine, &request, req, &info, &path, &shared, &mut held).await
    };
    if shared.is_cancelled() && !matches!(ended, Ok(Outcome::Completed { .. })) {
        // Nobody but this download knows a path beside the one it was given,
        // so nobody else could delete the file. Only one that is open can be
        // told from another one at its path. It is not unlocked: a write can
        // still be under way, and the lock goes when that is done.
        if let Some(file) = held.filter(|_| is_beside) {
            let delete = tokio::task::spawn_blocking(move || file.delete());
            let _ = tokio::time::timeout(CLEAN_UP, delete).await;
        }
        return Ok(Outcome::Paused(None));
    }
    if let Some(file) = held {
        // It is empty if there is nothing to go on with.
        if is_beside {
            let delete = file.blocking(PartFile::delete_if_empty);
            if tokio::time::timeout(CLEAN_UP, delete).await.is_err() {
                // Still locked, so that nobody begins to write to it before
                // the disk has got that far.
                return ended;
            }
        }
        file.unlock().await;
    }
    ended
}

// ---------------------------------------------------------------------------
// Segmented (multi-connection) downloads
// ---------------------------------------------------------------------------

/// State shared by the connections of one segmented download.
struct Ctx {
    engine: Engine,
    source: Arc<dyn Source>,
    current: tokio::sync::Mutex<Current>,
    /// Whether the source is being asked for a fresh link ([`refresh`]).
    /// Until it is there, nobody has a use for a slot on the old link's
    /// host, and asking for the link may need one itself. So connections
    /// that hold or wait for a slot watch this and let go of it. Afterwards
    /// they wait where the download is then: a fresh link can be on another
    /// host.
    refreshing: watch::Sender<bool>,
    /// The generation of the link in use, for [`Workers`].
    generation: watch::Sender<u64>,
    file: PartFile,
    shared: Arc<Shared>,
    options: DownloadOptions,
    /// This download's part of the engine-wide speed limit.
    global: RateShare,
    /// The size of the file.
    total: u64,
    /// Whether ranges are fetched at the same time, so that each needs a
    /// connection of its own ([`SendOptions::file_part`]). Not for a file
    /// that is too small to be split: it can use the connection that is open
    /// from the probe.
    side_by_side: bool,
}

async fn run_segmented(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    partial: Partial,
    shared: &Arc<Shared>,
    // The partial file, for as long as it has to be locked.
    held: &mut Option<PartFile>,
) -> Result<Outcome, EngineError> {
    let total = info.total.expect("segmentable implies a known size");
    let opts = &request.options;

    let part_path = &partial.path;
    let resumed = partial.resumed.as_ref();
    let table = match resumed {
        Some(r) => SegmentTable::from_segments(&r.segments, opts.min_split),
        None => SegmentTable::plan(total, opts.connections, opts.min_split),
    };
    let missing = total.saturating_sub(table.downloaded());
    let look = async {
        room::check(part_path.clone(), total, missing).await?;
        Ok::<_, EngineError>(is_there(part_path).await)
    };
    // One that is there already was reserved for this download, or is its
    // own from an earlier run.
    let Some(reserved) = shared.unless_cancelled(look).await else {
        return Ok(Outcome::Paused(None));
    };
    let reserved = reserved?;
    let file = match held {
        Some(file) => file.clone(),
        // Or it is there and couldn't be opened to look at it. Then the error
        // says why.
        None => held.insert(open_part_file(part_path).await?).clone(),
    };
    let is_new = resumed.is_none();
    let make_room = file.blocking(move |file| {
        if is_new {
            file.clear()?;
        }
        file.set_len(total)
    });
    let Some(has_room) = shared.unless_cancelled(make_room).await else {
        return Ok(Outcome::Paused(None));
    };
    if let Err(e) = has_room {
        // A disk without sparse files can turn out to be full here.
        let e = room::write_error(e, part_path, missing);
        if is_new {
            discard(shared, held, reserved);
        }
        return Err(e);
    }

    shared
        .downloaded
        .store(table.downloaded(), Ordering::Relaxed);
    let marks = resumed.map(|r| r.marks.clone()).unwrap_or_default();
    *shared.marks() = marks.clone();
    shared.synced.begin(table.segments(), marks);
    *shared.table() = Some(table);
    let meta = FileMeta {
        partial: partial.beside(),
        ..FileMeta::new(total, info, resumed)
    };
    let etag_varies = meta.trust == EtagTrust::Useless;
    *shared.meta.lock().unwrap_or_else(|e| e.into_inner()) = Some(meta);

    shared.limits.ask(&info.url);
    let ctx = Arc::new(Ctx {
        engine: engine.clone(),
        source: request.source.clone(),
        current: tokio::sync::Mutex::new(Current {
            req,
            url: info.url.clone(),
            left_origin: info.left_origin,
            cookies: info.cookies.clone(),
            generation: 0,
            refreshes: 0,
            if_range: info
                .etag
                .as_deref()
                .filter(|_| !etag_varies)
                .and_then(strong_etag)
                .map(str::to_owned),
            seat: Arc::new(Seat::take(&engine.net, &info.url)?),
        }),
        refreshing: watch::Sender::new(false),
        generation: watch::Sender::new(0),
        file: file.clone(),
        shared: shared.clone(),
        options: opts.clone(),
        global: engine.global_limit.share(),
        total,
        side_by_side: opts.connections > 1 && missing / 2 >= opts.min_split,
    });

    let mut workers = Workers {
        ctx: ctx.clone(),
        running: JoinSet::new(),
        next_id: 0,
    };
    // By itself, so that it counts also while a connection waits to write.
    let mut waiting = JoinSet::new();
    waiting.spawn(patience(shared.clone(), Watch::new(&file, false)));
    let mut broken = None;
    let fetched = {
        let fetch = workers.fetch();
        tokio::pin!(fetch);
        loop {
            tokio::select! {
                fetched = &mut fetch => break fetched,
                e = keep_synced(shared, &file, opts.sync_every), if broken.is_none() => {
                    // What comes now would be lost too.
                    shared.abort();
                    broken = Some(e);
                }
            }
        }
    };
    drop(workers);
    drop(ctx);

    let disk_failed = |e| {
        let written = shared.downloaded.load(Ordering::Relaxed);
        room::write_error(e, part_path, total.saturating_sub(written))
    };
    // From here on the file is closed as soon as this returns, if no write or
    // sync is under way.
    if shared.is_cancelled() {
        return Ok(Outcome::Paused(None));
    }
    if !matches!(fetched, Ok(true)) {
        shared.abort();
        // Nobody writes any more. A process that quits now, or a next run,
        // doesn't have to wait for the last sync.
        file.unlock().await;
        if let Err(EngineError::Io(_) | EngineError::DiskFull { .. }) = fetched {
            shared.synced.distrust();
        }
        // This one has everything. If it fails, the state says less. A file
        // that is not there any more needs none.
        if !broken.as_ref().is_some_and(PartFileGone::is_in) {
            tokio::select! {
                biased;
                synced = sync(shared, &file) => if let Err(e) = synced {
                    warn!(path = %part_path.display(), "couldn't sync: {e}");
                },
                () = shared.cancelled() => {}
                _ = waiting.join_next() => {
                    warn!(path = %part_path.display(), "not waiting for the disk any longer");
                }
            }
        }
        fetched?;
        return match broken {
            Some(e) if shared.signal() != Signal::Pause => Err(disk_failed(e)),
            _ => Ok(Outcome::Paused(shared.resume_state())),
        };
    }
    tokio::select! {
        biased;
        synced = sync(shared, &file) => synced.map_err(disk_failed)?,
        () = shared.cancelled() => return Ok(Outcome::Paused(None)),
    }
    let path = finish(request, file, held, info.packed).await?;
    info!(path = %path.display(), bytes = total, "download complete");
    Ok(Outcome::Completed { path, bytes: total })
}

#[cfg(test)]
mod tests;
