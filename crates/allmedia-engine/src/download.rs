//! The engine, and a download from the first look at its file to its end.
//!
//! [`run`] looks at the file and at what an earlier run has left of it, and
//! hands over to one of two: [`segmented`] for a server that sends ranges, and
//! [`single`] for one that doesn't.

mod answer;
mod control;
mod disk;
mod finish;
mod link;
mod options;
mod partial;
mod resume;
mod segment;
mod segmented;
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

use allmedia_net::{Net, shown};
use tokio::sync::watch;
use tracing::info;

use self::{
    partial::Partial,
    segmented::run_segmented,
    shared::{Shared, Signal, UNKNOWN},
    single::run_single,
    waits::stopped,
};
use crate::{
    EngineError, ProbeInfo, RateLimiter, Source, file::PartFile, limits::Limits, probe,
    synced::Synced, traffic::Traffic,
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

#[cfg(test)]
mod tests;
