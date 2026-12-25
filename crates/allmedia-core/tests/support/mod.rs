//! Shared by the core's end-to-end tests: a folder per test, a config for
//! fast tests, and waiting for a job to get somewhere.

#![allow(dead_code, clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

use allmedia_core::{CoreConfig, CoreHandle, JobId, JobState, JobView};
use allmedia_net::{NetConfig, RetryPolicy};
use allmedia_testkit::Server;

pub(crate) const KIB: usize = 1024;

/// A folder for one test, inside the build's `target/` folder so nothing is
/// written elsewhere on the machine. It is deleted when the test passes and
/// kept for a look when it fails.
pub(crate) struct TestDir(PathBuf);

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

pub(crate) fn temp_dir(name: &str) -> TestDir {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("core-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TestDir(dir)
}

pub(crate) fn config(dir: &Path) -> CoreConfig {
    let mut c = CoreConfig::new(dir.join("downloads"));
    c.connections = 4;
    c.progress_interval = Duration::from_millis(20);
    c.save_interval = Duration::from_millis(50);
    c.net = NetConfig {
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        ..NetConfig::default()
    };
    c
}

pub(crate) async fn job(core: &CoreHandle, id: JobId) -> JobView {
    core.list()
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
}

/// Polls until `f` holds for the job, or panics after 10 s.
pub(crate) async fn wait_for(
    core: &CoreHandle,
    id: JobId,
    what: &str,
    f: impl Fn(&JobView) -> bool,
) -> JobView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let j = job(core, id).await;
        if f(&j) {
            return j;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {j:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) fn is(state: JobState) -> impl Fn(&JobView) -> bool {
    move |j| j.state == state
}

/// Polls until `f` holds, or panics after 10 s.
pub(crate) async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Makes the server cut every download connection after 300 KiB. The engine
/// tries a cut connection again five times, so a connection whose piece of
/// the file is 2048 KiB or more saves some progress and never reaches the
/// end; the download would fail after about 15 s, past a test's own time
/// limit. A test can so catch a download part-way without depending on
/// timing. The cut is above the engine's write buffer (256 KiB), so every
/// try gets bytes to disk.
pub(crate) fn hold_back(server: &Server) {
    server.state.drop_after.store(300 * KIB, Ordering::SeqCst);
    server.state.drops_left.store(usize::MAX, Ordering::SeqCst);
}

/// Ends [`hold_back`]: connections run to the end again.
pub(crate) fn let_through(server: &Server) {
    server.state.drops_left.store(0, Ordering::SeqCst);
}

/// The first byte of a `Range` header value such as `bytes=100-199`.
pub(crate) fn range_start(range: &str) -> usize {
    let (start, _) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    start.parse().unwrap()
}

/// The ranges asked for since `from` (an earlier length of the server's
/// range log), without the one-byte probes.
pub(crate) fn ranges_since(server: &Server, from: usize) -> Vec<String> {
    server.state.range_log.lock().unwrap()[from..]
        .iter()
        .filter(|r| *r != "bytes=0-0")
        .cloned()
        .collect()
}
