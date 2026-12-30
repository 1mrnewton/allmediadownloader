//! Shared by the core's end-to-end tests: a folder per test, a config for
//! fast tests, and waiting for a job to get somewhere.

#![allow(dead_code, clippy::unwrap_used)]

pub(crate) mod av;
pub(crate) mod clock;
pub(crate) mod torrents;
pub(crate) mod warnings;

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_core::{CoreConfig, CoreHandle, FailureKind, JobId, JobState, JobView, MediaRouter};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Url,
    types::{Format, FormatKind, Headers, MediaInfo, Playlist, PlaylistEntry, Protocol},
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_net::{NetConfig, RetryPolicy};
use allmedia_testkit::Server;

pub(crate) const KIB: usize = 1024;

/// How long a test waits for what is sure to come. Only a test that fails
/// takes so long: a busy machine needs seconds for what is otherwise done in
/// a moment.
pub(crate) const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// A folder for one test, inside the build's `target/` folder so nothing is
/// written elsewhere on the machine. It is deleted when the test ends,
/// whether it passed or failed.
pub(crate) struct TestDir(PathBuf);

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // After a failure the core may still be running and put a file into
        // a folder that is being emptied.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.0) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return,
            }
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
    c.connections = Some(4);
    // Every file in one folder, at any time. `timetable.rs` turns it on.
    c.timetable = false;
    c.progress_interval = Duration::from_millis(20);
    c.save_interval = Duration::from_millis(50);
    // Torrents stay on this machine: no other address, and no DHT.
    c.torrents.ip = Ipv4Addr::LOCALHOST.into();
    c.torrents.port = Some(0);
    c.torrents.dht = Some(false);
    // What a test sees must not depend on an ffmpeg that is installed.
    c.media = Some(MediaRouter::new(vec![Arc::new(CutlassBackend::new())]));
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

/// Polls until `f` holds for the job, or panics after [`LONGEST_WAIT`].
pub(crate) async fn wait_for(
    core: &CoreHandle,
    id: JobId,
    what: &str,
    f: impl Fn(&JobView) -> bool,
) -> JobView {
    let deadline = tokio::time::Instant::now() + LONGEST_WAIT;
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

/// Polls until `f` holds for the list of all jobs, or panics after
/// [`LONGEST_WAIT`].
pub(crate) async fn wait_for_list(
    core: &CoreHandle,
    what: &str,
    f: impl Fn(&[JobView]) -> bool,
) -> Vec<JobView> {
    let deadline = tokio::time::Instant::now() + LONGEST_WAIT;
    loop {
        let jobs = core.list().await.unwrap();
        if f(&jobs) {
            return jobs;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}: {jobs:#?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) fn is(state: JobState) -> impl Fn(&JobView) -> bool {
    move |j| j.state == state
}

/// Copies a folder with everything in it, over what is there.
pub(crate) fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Polls until `f` holds, or panics after [`LONGEST_WAIT`].
pub(crate) async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + LONGEST_WAIT;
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
/// end; the download fails after about 15 s. Before that a test can catch it
/// part-way. The cut is above the engine's write buffer (256 KiB), so every
/// try gets bytes to disk. [`Server::hold`] has no such end.
pub(crate) fn hold_back(server: &Server) {
    server.state.drop_after.store(300 * KIB, Ordering::SeqCst);
    server.state.drops_left.store(usize::MAX, Ordering::SeqCst);
}

/// Ends [`hold_back`]: connections run to the end again.
pub(crate) fn let_through(server: &Server) {
    server.state.drops_left.store(0, Ordering::SeqCst);
}

/// Gives a database the setting `max_active`, which the triggers of those in
/// `fixtures` look for: from here on it takes what they refused. The core has
/// it open meanwhile, and is not told.
pub(crate) fn make_room(cfg: &CoreConfig) {
    let db = rusqlite::Connection::open(cfg.database.as_deref().unwrap()).unwrap();
    let made = "INSERT INTO settings (key, value) VALUES ('max_active', '3')";
    db.execute(made, []).unwrap();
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

/// Waits for the job to fail and returns it with the words of its failure.
pub(crate) async fn wait_for_failure(core: &CoreHandle, id: JobId) -> (JobView, String) {
    let failed = wait_for(core, id, "failure", |j| {
        matches!(j.state, JobState::Failed { .. })
    })
    .await;
    let JobState::Failed { reason } = failed.state.clone() else {
        unreachable!()
    };
    (failed, reason)
}

/// Waits for the job to fail and checks the kind; the words must be there
/// too. Returns the words.
pub(crate) async fn expect_failure(core: &CoreHandle, id: JobId, kind: FailureKind) -> String {
    let (failed, reason) = wait_for_failure(core, id).await;
    assert_eq!(failed.details.failure, Some(kind), "{reason}");
    assert!(reason.contains(' '), "words for a person: {reason:?}");
    reason
}

type Answer = Box<dyn Fn(&Url) -> Result<Extraction, ExtractError> + Send + Sync>;

/// Stands in for a site: every link whose path starts with `/watch/` is one
/// of its pages. The test says what a page answers, and can change that
/// while the core runs. Clones share the answer.
#[derive(Clone)]
pub(crate) struct Site {
    answer: Arc<Mutex<Answer>>,
    extractions: Arc<AtomicUsize>,
    silent: Arc<AtomicBool>,
}

impl Site {
    pub(crate) const ID: &'static str = "testsite";

    pub(crate) fn new(
        answer: impl Fn(&Url) -> Result<Extraction, ExtractError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            answer: Arc::new(Mutex::new(Box::new(answer))),
            extractions: Arc::default(),
            silent: Arc::default(),
        }
    }

    /// What the site's pages answer from now on.
    pub(crate) fn set(
        &self,
        answer: impl Fn(&Url) -> Result<Extraction, ExtractError> + Send + Sync + 'static,
    ) {
        *self.answer.lock().unwrap() = Box::new(answer);
    }

    /// While `on`, a look at a page never gets an answer, like a site that
    /// has stopped responding. Looks that began meanwhile stay unanswered.
    pub(crate) fn go_silent(&self, on: bool) {
        self.silent.store(on, Ordering::SeqCst);
    }

    /// How often a page of the site was looked at.
    pub(crate) fn extractions(&self) -> usize {
        self.extractions.load(Ordering::SeqCst)
    }

    /// This site, with the generic extractor for every other link.
    pub(crate) fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        registry.add(self.clone());
        registry.set_fallback(Generic);
        registry
    }
}

impl Extractor for Site {
    fn id(&self) -> &'static str {
        Self::ID
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/watch/")
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            self.extractions.fetch_add(1, Ordering::SeqCst);
            if self.silent.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            (self.answer.lock().unwrap())(url)
        })
    }
}

/// A page of [`Site`] with these formats.
pub(crate) fn media(page: &Url, title: &str, formats: Vec<Format>) -> MediaInfo {
    MediaInfo {
        extractor: Site::ID.into(),
        id: "1".into(),
        title: title.into(),
        webpage_url: page.clone(),
        uploader: None,
        description: None,
        timestamp: None,
        duration_ms: None,
        thumbnails: Vec::new(),
        formats,
        subtitles: Vec::new(),
        http_headers: Headers::new(),
        drm: false,
        is_live: false,
        left_out: vec![],
    }
}

/// [`media`] as an extractor's answer.
pub(crate) fn page(
    page: &Url,
    title: &str,
    formats: Vec<Format>,
) -> Result<Extraction, ExtractError> {
    Ok(Extraction::Media(Box::new(media(page, title, formats))))
}

/// A list with these entries, as an extractor's answer.
pub(crate) fn list(
    page: &Url,
    title: Option<&str>,
    entries: Vec<PlaylistEntry>,
) -> Result<Extraction, ExtractError> {
    Ok(Extraction::Playlist(Playlist {
        extractor: Site::ID.into(),
        id: "list".into(),
        title: title.map(str::to_owned),
        webpage_url: page.clone(),
        entries,
        left_out: vec![],
    }))
}

/// An entry of a [`list`] that is a link.
pub(crate) fn link(url: &Url) -> PlaylistEntry {
    PlaylistEntry::link(url.clone())
}

/// An entry of a [`list`] that comes with its media.
pub(crate) fn whole(info: MediaInfo) -> PlaylistEntry {
    PlaylistEntry::Media(Box::new(info))
}

/// An MP4 file with video and sound, `height` pixels high, at `url`.
pub(crate) fn mp4(id: &str, height: u32, url: Url) -> Format {
    Format {
        id: id.into(),
        kind: FormatKind::Muxed,
        protocol: Protocol::Http,
        url,
        track: None,
        ext: "mp4".into(),
        vcodec: None,
        acodec: None,
        width: Some(height * 16 / 9),
        height: Some(height),
        fps: None,
        tbr_kbps: None,
        filesize: None,
        language: None,
        note: None,
        http_headers: Headers::new(),
    }
}
