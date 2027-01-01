//! When a download waits for the disk, and for how long.

use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(doc)]
use super::DownloadOptions;
use super::{shared::Shared, waits::stopped};
use crate::{error::PartFileGone, file::PartFile, watch::Watch};

/// After a sync the disk is left alone for so many times as long as that
/// took: other writes to the file may have to wait for it.
const SYNC_REST: u32 = 10;

/// But for no longer than this, unless [`DownloadOptions::sync_every`] says
/// so. What comes in meanwhile is lost if a slow disk is pulled out.
const LONGEST_REST: Duration = Duration::from_secs(10);

/// How long a disk has for the last sync of a download that was told to stop
/// until it counts as slow ([`patience`]).
const SLOW: Duration = Duration::from_secs(3);

/// How many times [`SLOW`] a download waits for that sync.
const PATIENCE: u32 = 20;

/// Has the disk take what was written to `file` so far, and notes it for the
/// resume state.
pub(super) async fn sync(shared: &Arc<Shared>, file: &PartFile) -> io::Result<()> {
    let (shared, file) = (shared.clone(), file.downgrade());
    let written = |shared: &Shared| shared.written().unwrap_or_default();
    // Its turn may come only after another sync, and by then nobody may want
    // it any more.
    let sync = move || match file.upgrade() {
        Some(file) => file.sync(),
        None => Err(io::ErrorKind::Interrupted.into()),
    };
    let work = move || shared.synced.sync(|| written(&shared), sync);
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

/// Syncs the file now and then for as long as the download runs, until that
/// fails or the file isn't there any more.
pub(super) async fn keep_synced(
    shared: &Arc<Shared>,
    file: &PartFile,
    every: Duration,
) -> io::Error {
    let mut watch = Watch::new(file, false);
    let mut wait = every;
    loop {
        tokio::time::sleep(wait).await;
        if watch.is_gone().await {
            return PartFileGone::error(file.path());
        }
        let began = Instant::now();
        if let Err(e) = sync(shared, file).await {
            return e;
        }
        wait = rest_after(began.elapsed(), every);
    }
}

/// How long to wait with the next sync when one `took` so long.
fn rest_after(took: Duration, every: Duration) -> Duration {
    every.max(took.saturating_mul(SYNC_REST).min(LONGEST_REST))
}

/// How long a download that was told to stop waits for the disk: this ends
/// when there is no use in it any more.
///
/// A disk that takes its time but has the partial file is slow, and what was
/// written to it counts. One that has gone has what was synced before. One
/// that doesn't answer may be either: some let nobody look at a file while it
/// is synced.
pub(super) async fn patience(shared: Arc<Shared>, mut watch: Watch) {
    stopped(&mut shared.signal.subscribe()).await;
    for _ in 0..PATIENCE {
        tokio::time::sleep(SLOW).await;
        match watch.is_in_place().await {
            Some(Ok(true)) => shared.synced.trust(),
            Some(_) => return shared.synced.distrust(),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_disk_rests_longer_but_not_for_ever() {
        let every = Duration::from_secs(2);
        let rest = |millis| rest_after(Duration::from_millis(millis), every).as_millis();
        assert_eq!(rest(5), 2000);
        assert_eq!(rest(500), 5000);
        assert_eq!(rest(4000), 10_000);
        assert_eq!(rest(60_000), 10_000);
        let seldom = Duration::from_secs(60);
        assert_eq!(rest_after(Duration::from_secs(4), seldom), seldom);
    }
}
