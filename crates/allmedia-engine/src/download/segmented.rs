//! A download over several connections, from a server that sends ranges.

use std::sync::{Arc, atomic::Ordering};

#[cfg(doc)]
use allmedia_net::SendOptions;
use tokio::{sync::watch, task::JoinSet};
use tracing::{info, warn};

#[cfg(doc)]
use super::link::refresh;
use super::{
    DownloadOptions, DownloadRequest, Engine, Outcome,
    answer::{EtagTrust, FileMeta, strong_etag},
    disk::{keep_synced, patience, sync},
    finish::finish,
    link::{Current, Seat},
    partial::{Partial, discard, is_there, open_part_file},
    shared::{Shared, Signal},
    workers::Workers,
};
use crate::{
    EngineError, ProbeInfo, RateShare, SegmentTable, Source, SourceRequest, error::PartFileGone,
    file::PartFile, room, watch::Watch,
};

/// State shared by the connections of one segmented download.
pub(super) struct Ctx {
    pub(super) engine: Engine,
    pub(super) source: Arc<dyn Source>,
    pub(super) current: tokio::sync::Mutex<Current>,
    /// Whether the source is being asked for a fresh link ([`refresh`]).
    /// Until it is there, nobody has a use for a slot on the old link's
    /// host, and asking for the link may need one itself. So connections
    /// that hold or wait for a slot watch this and let go of it. Afterwards
    /// they wait where the download is then: a fresh link can be on another
    /// host.
    pub(super) refreshing: watch::Sender<bool>,
    /// The generation of the link in use, for [`Workers`].
    pub(super) generation: watch::Sender<u64>,
    pub(super) file: PartFile,
    pub(super) shared: Arc<Shared>,
    pub(super) options: DownloadOptions,
    /// This download's part of the engine-wide speed limit.
    pub(super) global: RateShare,
    /// The size of the file.
    pub(super) total: u64,
    /// Whether ranges are fetched at the same time, so that each needs a
    /// connection of its own ([`SendOptions::file_part`]). Not for a file
    /// that is too small to be split: it can use the connection that is open
    /// from the probe.
    pub(super) side_by_side: bool,
}

pub(super) async fn run_segmented(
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
