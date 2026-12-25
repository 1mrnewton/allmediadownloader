//! Shared by the integration tests: a way to run a future to its end
//! without an async runtime, a folder to write in, and a program to stand
//! in for ffmpeg.

#![allow(dead_code)] // each test file uses its own part

pub(crate) mod media;

use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use allmedia_media_ffmpeg::{Discovery, FfmpegBackend};

/// How long a test may wait for anything before it is counted as hung.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// Wakes by unparking the thread that waits.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future to its end on this thread. Panics when it takes longer
/// than [`PATIENCE`], so a lost wake fails a test and does not hang it.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    match poll_for(future, PATIENCE) {
        Ok(output) => output,
        Err(_) => panic!("the future did not finish in time"),
    }
}

/// Polls a future for this long and then drops it.
pub(crate) fn poll_for<F: Future>(future: F, time: Duration) -> Result<F::Output, Dropped> {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    let deadline = Instant::now() + time;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return Ok(output);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Dropped);
        }
        thread::park_timeout(left);
    }
}

#[derive(Debug)]
pub(crate) struct Dropped;

/// Waits until something is so, or panics.
#[track_caller]
pub(crate) fn wait_until(what: &str, so: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !so() {
        assert!(Instant::now() < deadline, "{what}: not in time");
        thread::sleep(Duration::from_millis(2));
    }
}

/// An empty folder under the build's own temporary folder, made new for
/// each call with the same name.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("allmedia-media-ffmpeg")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("clear the scratch folder");
    }
    fs::create_dir_all(&dir).expect("make the scratch folder");
    dir
}

/// The names in a folder, sorted.
pub(crate) fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("list the folder")
        .map(|entry| {
            let name = entry.expect("an entry").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

/// A stand-in for ffmpeg, in a folder of its own.
pub(crate) struct StandIn {
    pub(crate) folder: PathBuf,
}

impl StandIn {
    /// Puts the program into `folder`. `behaviour` is explained in the
    /// program's own source.
    pub(crate) fn new(folder: PathBuf, behaviour: &str) -> Self {
        fs::create_dir_all(&folder).expect("a folder for the stand-in");
        let stand_in = Self { folder };
        let built = env!("CARGO_BIN_EXE_ffmpeg-stand-in");
        // Linux does not start a program that is open for writing anywhere
        // ("text file busy"), and a copy can still be, in a child process
        // that another thread is starting at that moment. Nobody writes to a
        // link. macOS is the other way round: it kills some programs at
        // launch when tests link to one and start it at the same time.
        let linked = cfg!(target_os = "linux") && fs::hard_link(built, stand_in.program()).is_ok();
        if !linked {
            fs::copy(built, stand_in.program()).expect("copy the stand-in");
        }
        stand_in.behave(behaviour);
        stand_in
    }

    pub(crate) fn program(&self) -> PathBuf {
        self.folder
            .join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX))
    }

    pub(crate) fn behave(&self, behaviour: &str) {
        fs::write(self.folder.join("behaviour"), behaviour).expect("say how to behave");
    }

    /// The arguments of every start so far.
    pub(crate) fn starts(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.folder.join("starts"))
            .unwrap_or_default()
            .lines()
            .map(|line| line.split('\u{1f}').map(str::to_owned).collect())
            .collect()
    }

    /// Whether it has hung since the last look, and goes on doing so.
    pub(crate) fn is_alive(&self) -> bool {
        let beat = || fs::metadata(self.folder.join("beat")).map_or(0, |meta| meta.len());
        let before = beat();
        thread::sleep(Duration::from_millis(300));
        beat() > before
    }

    pub(crate) fn has_hung(&self) -> bool {
        self.folder.join("beat").exists()
    }

    /// A search that finds this and nothing else.
    pub(crate) fn discovery(&self) -> Discovery {
        nowhere().with_program(self.program())
    }

    pub(crate) fn backend(&self) -> FfmpegBackend {
        self.discovery().run()
    }
}

/// A search with no place to look in.
pub(crate) fn nowhere() -> Discovery {
    Discovery::new().with_search_path(None).with_folders(vec![])
}
