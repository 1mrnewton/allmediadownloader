use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU16, AtomicU64, Ordering},
    },
    time::Duration,
};

use allmedia_net::{Net, NetResponse, StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use tokio::{sync::watch, task::JoinHandle};
use tracing::{debug, info, warn};

use crate::{
    EngineError, ProbeInfo, Progress, RateLimiter, Segment, SegmentTable, Source, SourceRequest,
    file::PartFile,
    probe::{self, content_range_start},
    segments::SegmentIdx,
};

/// Tuning for one download.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Most connections to open for this file.
    pub connections: usize,
    /// Smallest range worth its own connection. Below this, splitting costs
    /// more (TCP/TLS setup) than it gains.
    pub min_split: u64,
    /// Bytes buffered per connection before each disk write.
    pub write_buffer: usize,
    /// Speed limit for this download alone (on top of the engine-wide one).
    pub limit: RateLimiter,
    /// Consecutive failures a connection tolerates before the download fails.
    pub max_retries: u32,
    /// Where partial data goes. Defaults to `<dest>.part`.
    pub part_path: Option<PathBuf>,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            connections: 8,
            min_split: 1024 * 1024,
            write_buffer: 256 * 1024,
            limit: RateLimiter::unlimited(),
            max_retries: 5,
            part_path: None,
        }
    }
}

/// Everything needed to continue a paused download later, even after the app
/// restarts. Store it however you like (it's `Serialize`); pass it back in
/// [`DownloadRequest::resume`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeState {
    pub total: u64,
    /// Validators from the original probe. If the server reports different
    /// ones on resume, the file changed and the download starts over.
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub segments: Vec<Segment>,
}

impl ResumeState {
    pub fn downloaded(&self) -> u64 {
        self.segments.iter().map(|s| s.downloaded).sum()
    }

    /// Same file on the server as when this state was saved?
    fn matches(&self, info: &ProbeInfo) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true, // a server that never sent one can't contradict us
        };
        info.total == Some(self.total)
            && same(&self.etag, &info.etag)
            && same(&self.last_modified, &info.last_modified)
    }
}

/// How a download ended, when it didn't fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed {
        path: PathBuf,
        bytes: u64,
    },
    /// Stopped by [`DownloadHandle::pause`]. `None` means the server doesn't
    /// support ranges, so the next attempt starts from zero.
    Paused(Option<ResumeState>),
}

/// One download to start.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub source: Arc<dyn Source>,
    /// Final path. The file is written to the part path and renamed here
    /// when complete (replacing any existing file).
    pub dest: PathBuf,
    pub options: DownloadOptions,
    pub resume: Option<ResumeState>,
    /// Skip the probe if you already ran [`Engine::probe`] for this source.
    pub probe: Option<ProbeInfo>,
}

impl DownloadRequest {
    pub fn new(source: Arc<dyn Source>, dest: impl Into<PathBuf>) -> Self {
        Self {
            source,
            dest: dest.into(),
            options: DownloadOptions::default(),
            resume: None,
            probe: None,
        }
    }

    fn part_path(&self) -> PathBuf {
        self.options.part_path.clone().unwrap_or_else(|| {
            let mut p = self.dest.clone().into_os_string();
            p.push(".part");
            p.into()
        })
    }
}

/// The accelerator. Cheap to clone; clones share the connection pool and the
/// engine-wide speed limit.
#[derive(Debug, Clone)]
pub struct Engine {
    net: Net,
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
    pub fn global_limit(&self) -> &RateLimiter {
        &self.global_limit
    }

    /// Size, range support and filename, without downloading the file.
    pub async fn probe(&self, source: &dyn Source) -> Result<ProbeInfo, EngineError> {
        let req = source.request().await?;
        probe::probe(&self.net, &req).await
    }

    /// Starts a download in the background. Needs a tokio runtime.
    pub fn start(&self, request: DownloadRequest) -> DownloadHandle {
        let (stop_tx, _) = watch::channel(Signal::Run);
        let shared = Arc::new(Shared {
            table: Mutex::new(None),
            meta: Mutex::new(None),
            downloaded: AtomicU64::new(0),
            total: AtomicU64::new(UNKNOWN),
            active: AtomicU16::new(0),
            signal: stop_tx,
        });
        let task = tokio::spawn(run(self.clone(), request, shared.clone()));
        DownloadHandle { shared, task }
    }
}

/// Control and status for a running download.
#[derive(Debug)]
pub struct DownloadHandle {
    shared: Arc<Shared>,
    task: JoinHandle<Result<Outcome, EngineError>>,
}

impl DownloadHandle {
    /// A cloneable remote for this download: progress, pause and resume
    /// state, usable while another task awaits [`DownloadHandle::wait`].
    pub fn control(&self) -> DownloadControl {
        DownloadControl {
            shared: self.shared.clone(),
        }
    }

    pub fn progress(&self) -> Progress {
        self.control().progress()
    }

    /// See [`DownloadControl::resume_state`].
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// See [`DownloadControl::pause`].
    pub fn pause(&self) {
        self.control().pause();
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Waits for the download to finish, pause or fail.
    pub async fn wait(self) -> Result<Outcome, EngineError> {
        self.task
            .await
            .map_err(|e| EngineError::Io(std::io::Error::other(e)))?
    }
}

/// Progress and pause for a running download, without owning it.
#[derive(Debug, Clone)]
pub struct DownloadControl {
    shared: Arc<Shared>,
}

impl DownloadControl {
    pub fn progress(&self) -> Progress {
        let total = self.shared.total.load(Ordering::Relaxed);
        Progress {
            downloaded: self.shared.downloaded.load(Ordering::Relaxed),
            total: (total != UNKNOWN).then_some(total),
            connections: self.shared.active.load(Ordering::Relaxed),
        }
    }

    /// The current resume state, for saving periodically while the download
    /// runs (so a crash loses at most a few seconds). `None` until the probe
    /// is done, or if the server doesn't support ranges.
    pub fn resume_state(&self) -> Option<ResumeState> {
        self.shared.resume_state()
    }

    /// Asks every connection to stop after flushing what it has. The download
    /// then ends with [`Outcome::Paused`].
    pub fn pause(&self) {
        self.shared.signal.send_replace(Signal::Pause);
    }
}

const UNKNOWN: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Run,
    Pause,
    /// Another connection failed for good; stop without saving more.
    Abort,
}

#[derive(Debug, Clone)]
struct FileMeta {
    total: u64,
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(Debug)]
struct Shared {
    table: Mutex<Option<SegmentTable>>,
    /// Size and validators from the probe, for building a `ResumeState`.
    meta: Mutex<Option<FileMeta>>,
    /// Bytes written to disk.
    downloaded: AtomicU64,
    total: AtomicU64,
    active: AtomicU16,
    signal: watch::Sender<Signal>,
}

impl Shared {
    fn table(&self) -> MutexGuard<'_, Option<SegmentTable>> {
        self.table.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_table<R>(&self, f: impl FnOnce(&mut SegmentTable) -> R) -> R {
        let mut guard = self.table();
        f(guard
            .as_mut()
            .expect("segment table is set before workers start"))
    }

    fn resume_state(&self) -> Option<ResumeState> {
        let meta = self.meta.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let FileMeta {
            total,
            etag,
            last_modified,
        } = meta?;
        let segments = self.table().as_ref()?.segments();
        Some(ResumeState {
            total,
            etag,
            last_modified,
            segments,
        })
    }

    fn signal(&self) -> Signal {
        *self.signal.borrow()
    }
}

/// Counts a connection as active for as long as it's alive.
struct ActiveGuard<'a>(&'a AtomicU16);

impl<'a> ActiveGuard<'a> {
    fn new(counter: &'a AtomicU16) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn run(
    engine: Engine,
    request: DownloadRequest,
    shared: Arc<Shared>,
) -> Result<Outcome, EngineError> {
    let req = request.source.request().await?;
    let info = match request.probe.clone() {
        Some(info) => info,
        None => probe::probe(&engine.net, &req).await?,
    };
    if let Some(total) = info.total {
        shared.total.store(total, Ordering::Relaxed);
    }
    info!(url = %info.url, total = ?info.total, ranges = info.ranges, "download starting");

    if info.segmentable() {
        run_segmented(&engine, &request, req, &info, &shared).await
    } else {
        run_single(&engine, &request, req, &info, &shared).await
    }
}

// ---------------------------------------------------------------------------
// Segmented (multi-connection) downloads
// ---------------------------------------------------------------------------

/// State shared by the connections of one segmented download.
struct Ctx {
    engine: Engine,
    source: Arc<dyn Source>,
    current: tokio::sync::Mutex<Current>,
    file: PartFile,
    shared: Arc<Shared>,
    options: DownloadOptions,
}

/// The request connections use now. `generation` goes up on each refresh,
/// so several connections hitting the same expired link refresh it once.
struct Current {
    req: SourceRequest,
    url: Url,
    generation: u64,
    refreshes: u32,
}

const MAX_REFRESHES: u32 = 3;

enum SegmentEnd {
    /// This segment has nothing left (finished, or its end moved by a steal).
    Done,
    /// Paused or aborted.
    Stopped,
    /// The server refused another connection (429/503) while others are
    /// still downloading. This connection steps aside; the rest carry on and
    /// take over its range.
    Yield,
}

enum FetchError {
    Expired { generation: u64 },
    Other(EngineError),
}

impl From<EngineError> for FetchError {
    fn from(e: EngineError) -> Self {
        Self::Other(e)
    }
}

async fn run_segmented(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    shared: &Arc<Shared>,
) -> Result<Outcome, EngineError> {
    let total = info.total.expect("segmentable implies a known size");
    let opts = &request.options;

    let part_path = request.part_path();
    let resumed = request
        .resume
        .as_ref()
        .filter(|r| {
            let ok = r.matches(info);
            if !ok {
                info!("file changed on the server since the pause; starting over");
            }
            ok
        })
        .filter(|_| {
            // The saved segments describe bytes in the part file. If that
            // file is gone or isn't the full length any more, they describe
            // nothing: opening it again would create zeros where data is
            // claimed to be.
            let ok = part_file_is_intact(&part_path, total);
            if !ok {
                warn!(
                    path = %part_path.display(),
                    "partial file is missing or was cut short; starting over"
                );
            }
            ok
        });
    let table = match resumed {
        Some(r) => SegmentTable::from_segments(&r.segments, opts.min_split),
        None => SegmentTable::plan(total, opts.connections, opts.min_split),
    };
    let file = PartFile::open(&part_path, resumed.is_none())?;
    file.set_len(total)?;

    shared
        .downloaded
        .store(table.downloaded(), Ordering::Relaxed);
    *shared.table() = Some(table);
    *shared.meta.lock().unwrap_or_else(|e| e.into_inner()) = Some(FileMeta {
        total,
        etag: info.etag.clone(),
        last_modified: info.last_modified.clone(),
    });

    let ctx = Arc::new(Ctx {
        engine: engine.clone(),
        source: request.source.clone(),
        current: tokio::sync::Mutex::new(Current {
            req,
            url: info.url.clone(),
            generation: 0,
            refreshes: 0,
        }),
        file: file.clone(),
        shared: shared.clone(),
        options: opts.clone(),
    });

    let workers: Vec<_> = (0..opts.connections.max(1))
        .map(|id| tokio::spawn(worker(ctx.clone(), id)))
        .collect();
    let mut first_error = None;
    for w in workers {
        let result = w
            .await
            .unwrap_or_else(|e| Err(EngineError::Io(std::io::Error::other(e))));
        if let Err(e) = result {
            first_error.get_or_insert(e);
        }
    }
    drop(ctx);

    if let Some(e) = first_error {
        return Err(e);
    }
    let complete = shared.with_table(|t| t.is_complete());
    if !complete {
        // Every worker stopped without error but bytes are missing: paused.
        return Ok(Outcome::Paused(shared.resume_state()));
    }

    file.finish(request.dest.clone()).await?;
    info!(path = %request.dest.display(), bytes = total, "download complete");
    Ok(Outcome::Completed {
        path: request.dest.clone(),
        bytes: total,
    })
}

/// A resume may only trust its saved segments if the part file they were
/// written to is still there at its full, preallocated length.
fn part_file_is_intact(path: &std::path::Path, total: u64) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == total)
}

async fn worker(ctx: Arc<Ctx>, id: usize) -> Result<(), EngineError> {
    loop {
        if ctx.shared.signal() != Signal::Run {
            return Ok(());
        }
        let Some(idx) = ctx.shared.with_table(|t| t.claim(id)) else {
            return Ok(()); // nothing left worth taking
        };
        let result = drive_segment(&ctx, idx).await;
        ctx.shared.with_table(|t| t.release(idx));
        match result {
            Ok(SegmentEnd::Done) => {}
            Ok(SegmentEnd::Stopped) => return Ok(()),
            Ok(SegmentEnd::Yield) => {
                info!(
                    worker = id,
                    "server limits connections; continuing with fewer"
                );
                return Ok(());
            }
            Err(e) => {
                ctx.shared.signal.send_replace(Signal::Abort);
                return Err(e);
            }
        }
    }
}

/// Downloads one segment to the end, retrying transient failures and
/// refreshing an expired link.
async fn drive_segment(ctx: &Ctx, idx: SegmentIdx) -> Result<SegmentEnd, EngineError> {
    let mut failures = 0;
    loop {
        match fetch_segment(ctx, idx).await {
            Ok(end) => return Ok(end),
            Err(FetchError::Expired { generation }) => refresh(ctx, generation).await?,
            // Like IDM: if the server caps connections per client, use fewer
            // instead of failing. Only when another connection is making
            // progress; otherwise this is the only way forward, so retry.
            Err(FetchError::Other(e))
                if e.is_overloaded() && ctx.shared.active.load(Ordering::Relaxed) > 0 =>
            {
                return Ok(SegmentEnd::Yield);
            }
            Err(FetchError::Other(e)) if e.is_transient() && failures < ctx.options.max_retries => {
                failures += 1;
                let wait = Duration::from_millis(500) * 2u32.pow(failures.min(6) - 1);
                warn!(segment = idx, error = %e, failures, "connection failed, retrying");
                if wait_or_stop(ctx, wait).await {
                    return Ok(SegmentEnd::Stopped);
                }
            }
            Err(FetchError::Other(e)) => return Err(e),
        }
    }
}

/// Resolves once the download is paused or aborted. Drops the watch guard
/// immediately so the future stays `Send`.
async fn stopped(rx: &mut watch::Receiver<Signal>) {
    let _ = rx.wait_for(|s| *s != Signal::Run).await.map(|_| ());
}

/// Sleeps, but wakes early on pause/abort. Returns `true` if stopped.
async fn wait_or_stop(ctx: &Ctx, wait: Duration) -> bool {
    let mut rx = ctx.shared.signal.subscribe();
    tokio::select! {
        _ = tokio::time::sleep(wait) => false,
        _ = stopped(&mut rx) => true,
    }
}

async fn refresh(ctx: &Ctx, seen: u64) -> Result<(), EngineError> {
    let mut cur = ctx.current.lock().await;
    if cur.generation != seen {
        return Ok(()); // another connection already refreshed it
    }
    if cur.refreshes >= MAX_REFRESHES {
        return Err(EngineError::LinkExpired);
    }
    info!("download link expired; asking the source for a fresh one");
    let fresh = ctx.source.refresh().await?;
    cur.url = fresh.url.clone();
    cur.req = fresh;
    cur.generation += 1;
    cur.refreshes += 1;
    Ok(())
}

async fn fetch_segment(ctx: &Ctx, idx: SegmentIdx) -> Result<SegmentEnd, FetchError> {
    let seg = ctx.shared.with_table(|t| t.segment(idx));
    if seg.is_done() {
        return Ok(SegmentEnd::Done);
    }
    let (req, url, generation) = {
        let cur = ctx.current.lock().await;
        (cur.req.clone(), cur.url.clone(), cur.generation)
    };

    let net = &ctx.engine.net;
    let range = seg.range_header();
    // Connecting, TLS and the HTTP layer's own retries can take a while, so
    // pause must be able to interrupt them, not only the body transfer.
    let mut signal = ctx.shared.signal.subscribe();
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(SegmentEnd::Stopped),
        sent = net.send_builder(probe::build(net, &req, &url, Some(&range))) => sent,
    };
    let mut res = match sent {
        Ok(res) => res,
        Err(e) if e.is_link_expired() => return Err(FetchError::Expired { generation }),
        Err(e) => return Err(EngineError::Net(e).into()),
    };
    check_partial(&res, seg.cursor())?;
    debug!(segment = idx, %range, "connection open");

    let _active = ActiveGuard::new(&ctx.shared.active);
    let mut buf = Vec::with_capacity(ctx.options.write_buffer);
    loop {
        let chunk = tokio::select! {
            biased;
            _ = stopped(&mut signal) => {
                flush(ctx, idx, &mut buf).await?;
                return Ok(SegmentEnd::Stopped);
            }
            chunk = res.chunk() => chunk.map_err(EngineError::Net)?,
        };
        let Some(chunk) = chunk else {
            let reached_end = flush(ctx, idx, &mut buf).await?;
            if reached_end || ctx.shared.with_table(|t| t.segment(idx).is_done()) {
                return Ok(SegmentEnd::Done);
            }
            return Err(
                EngineError::protocol("connection closed before the range was complete").into(),
            );
        };

        let n = chunk.len() as u64;
        ctx.engine.global_limit.consume(n).await;
        ctx.options.limit.consume(n).await;
        buf.extend_from_slice(&chunk);
        if buf.len() >= ctx.options.write_buffer && flush(ctx, idx, &mut buf).await? {
            return Ok(SegmentEnd::Done);
        }
    }
}

/// Writes the buffer at the segment's cursor. Returns `true` when the
/// segment is finished (possibly because a steal moved its end forward of
/// the data we had).
async fn flush(ctx: &Ctx, idx: SegmentIdx, buf: &mut Vec<u8>) -> Result<bool, EngineError> {
    if buf.is_empty() {
        return Ok(ctx.shared.with_table(|t| t.segment(idx).is_done()));
    }
    let want = buf.len() as u64;
    let (offset, len) = ctx.shared.with_table(|t| t.reserve(idx, want));
    if len > 0 {
        let data = buf[..len as usize].to_vec();
        if let Err(e) = ctx.file.write_at(offset, data).await {
            ctx.shared.with_table(|t| t.release(idx));
            return Err(e.into());
        }
        ctx.shared.with_table(|t| t.commit(idx, len));
        ctx.shared.downloaded.fetch_add(len, Ordering::Relaxed);
    }
    buf.clear();
    Ok(len < want || ctx.shared.with_table(|t| t.segment(idx).is_done()))
}

/// A range response must be `206` and start exactly where we asked.
fn check_partial(res: &NetResponse, expected_start: u64) -> Result<(), EngineError> {
    if res.status() != StatusCode::PARTIAL_CONTENT {
        return Err(EngineError::protocol(format!(
            "expected 206 Partial Content for a range request, got {}",
            res.status()
        )));
    }
    let start = res
        .headers()
        .get(header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(content_range_start);
    if start != Some(expected_start) {
        return Err(EngineError::protocol(format!(
            "server sent range starting at {start:?}, asked for {expected_start}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Single-connection downloads (no ranges, or unknown size)
// ---------------------------------------------------------------------------

async fn run_single(
    engine: &Engine,
    request: &DownloadRequest,
    req: SourceRequest,
    info: &ProbeInfo,
    shared: &Arc<Shared>,
) -> Result<Outcome, EngineError> {
    let opts = &request.options;
    let part_path = request.part_path();
    let mut failures = 0;
    loop {
        match single_attempt(engine, request, &req, info, shared, &part_path).await {
            Ok(outcome) => return Ok(outcome),
            Err(e) if e.is_transient() && failures < opts.max_retries => {
                // No ranges: the only way to retry is from the start.
                failures += 1;
                warn!(error = %e, failures, "download failed, restarting from zero");
                shared.downloaded.store(0, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(500) * 2u32.pow(failures.min(6) - 1))
                    .await;
            }
            Err(e) => return Err(e),
        }
    }
}

async fn single_attempt(
    engine: &Engine,
    request: &DownloadRequest,
    req: &SourceRequest,
    info: &ProbeInfo,
    shared: &Arc<Shared>,
    part_path: &std::path::Path,
) -> Result<Outcome, EngineError> {
    let net = &engine.net;
    let mut signal = shared.signal.subscribe();
    let sent = tokio::select! {
        biased;
        _ = stopped(&mut signal) => return Ok(Outcome::Paused(None)),
        sent = net.send_builder(probe::build(net, req, &info.url, None)) => sent,
    };
    let mut res = sent.map_err(|e| {
        // No `Source::refresh` here: without ranges there's nothing to
        // continue, so an expired link just fails this attempt.
        if e.is_link_expired() {
            EngineError::LinkExpired
        } else {
            EngineError::Net(e)
        }
    })?;
    if let Some(total) = res.content_length() {
        shared.total.store(total, Ordering::Relaxed);
    }

    let file = PartFile::open(part_path, true)?;
    let _active = ActiveGuard::new(&shared.active);
    let mut offset = 0u64;
    let mut buf = Vec::with_capacity(request.options.write_buffer);
    loop {
        let chunk = tokio::select! {
            biased;
            _ = stopped(&mut signal) => {
                drop(file);
                let _ = std::fs::remove_file(part_path);
                return Ok(Outcome::Paused(None));
            }
            chunk = res.chunk() => chunk.map_err(EngineError::Net)?,
        };
        match chunk {
            Some(chunk) => {
                let n = chunk.len() as u64;
                engine.global_limit.consume(n).await;
                request.options.limit.consume(n).await;
                buf.extend_from_slice(&chunk);
                if buf.len() >= request.options.write_buffer {
                    let len = buf.len() as u64;
                    file.write_at(offset, std::mem::take(&mut buf)).await?;
                    offset += len;
                    shared.downloaded.store(offset, Ordering::Relaxed);
                }
            }
            None => {
                if !buf.is_empty() {
                    let len = buf.len() as u64;
                    file.write_at(offset, std::mem::take(&mut buf)).await?;
                    offset += len;
                    shared.downloaded.store(offset, Ordering::Relaxed);
                }
                break;
            }
        }
    }

    let expected = shared.total.load(Ordering::Relaxed);
    if expected != UNKNOWN && offset != expected {
        return Err(EngineError::protocol(format!(
            "got {offset} bytes, server promised {expected}"
        )));
    }
    shared.total.store(offset, Ordering::Relaxed);
    file.finish(request.dest.clone()).await?;
    info!(path = %request.dest.display(), bytes = offset, "download complete");
    Ok(Outcome::Completed {
        path: request.dest.clone(),
        bytes: offset,
    })
}
