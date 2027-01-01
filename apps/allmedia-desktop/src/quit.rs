//! Leaving the app without losing a download.
//!
//! There are four ways out: the Quit action, the window's close button, a
//! quit that comes from the system (the Dock, logging out), and a signal
//! ([`signals`]). All of them save through one [`LastSave`], and only the
//! first one does the work.

use std::{
    io,
    pin::pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use allmedia_core::{CoreError, CoreHandle};
use tokio::{
    runtime::Builder,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
};
use tracing::{error, info};

use crate::instance::Reception;

/// The longest a way out waits for the core. The core gives its downloads 5
/// seconds to stop, then saves what it has.
pub(crate) const QUIT_WAIT: Duration = Duration::from_secs(7);

/// The save that comes before the app ends.
#[derive(Debug)]
pub(crate) struct LastSave {
    core: CoreHandle,
    /// Where other processes hand links to the core.
    reception: Option<Reception>,
    wait: Duration,
    /// Set once the core has stopped, or was given up on.
    ended: OnceLock<Ended>,
}

/// How a last save has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// The core has stopped, and everything is saved.
    Saved,
    /// It has stopped, and says that something is not saved.
    NotSaved,
    /// It was given up on.
    GivenUp,
}

impl LastSave {
    /// `wait` is [`QUIT_WAIT`] everywhere but in tests.
    pub(crate) fn new(core: CoreHandle, wait: Duration) -> Self {
        Self {
            core,
            reception: None,
            wait,
            ended: OnceLock::new(),
        }
    }

    /// Closes `reception` before the core stops: a link that comes too late
    /// is refused, and never taken and then lost.
    pub(crate) fn closing(self, reception: Option<Reception>) -> Self {
        Self { reception, ..self }
    }

    /// Has the core pause every download, save and stop, and waits for that,
    /// blocking the thread. Says whether the core stopped in time.
    ///
    /// That is no promise that every download was saved: the core stops just
    /// the same when its database refuses the last writes, or when a download
    /// takes too long to end. It says so, and the log has its words. Whoever
    /// needs that promise calls [`LastSave::saves_everything`].
    ///
    /// Our own quit is followed by the system's hook, so this is called twice
    /// on most ways out. A call that comes while another one waits gets the
    /// answer with it; a later one gets it at once, also when the core was
    /// given up on: nobody waits twice.
    pub(crate) fn run(&self) -> bool {
        self.end() != Ended::GivenUp
    }

    /// The same, but says whether the core has stopped and everything is
    /// saved.
    pub(crate) fn saves_everything(&self) -> bool {
        self.end() == Ended::Saved
    }

    fn end(&self) -> Ended {
        *self.ended.get_or_init(|| {
            info!("quitting");
            if let Some(reception) = &self.reception {
                reception.close();
            }
            match wait_for(self.core.shutdown(), self.wait) {
                Some(Ok(())) => {
                    info!("the core has stopped");
                    Ended::Saved
                }
                Some(Err(e @ CoreError::NotSaved(_))) => {
                    error!("the core has stopped: {e}");
                    Ended::NotSaved
                }
                // It stops only when asked, and that was just now.
                Some(Err(e)) => {
                    error!("quitting without a last save: {e}");
                    Ended::GivenUp
                }
                None => {
                    error!(waited = ?self.wait, "quitting without waiting longer: the core has not stopped");
                    Ended::GivenUp
                }
            }
        })
    }
}

/// Listens for the signals that ask the process to end: a logout on Linux and
/// `kill` send one, and Ctrl+C in the terminal it was started from. Without
/// this they would end it on the spot. They keep coming for as long as the
/// process runs, so one that comes while the app saves does not cut that
/// short.
///
/// On a thread of its own: whoever gets them may be busy for a while.
pub(crate) fn signals() -> io::Result<UnboundedReceiver<Signal>> {
    let runtime = Builder::new_current_thread().enable_io().build()?;
    let (told, signals) = mpsc::unbounded_channel();
    let asked = {
        let _inside = runtime.enter();
        Asked::listen()?
    };
    thread::Builder::new()
        .name("allmedia-signals".into())
        .spawn(move || runtime.block_on(asked.tell(told)))?;
    Ok(signals)
}

/// What the signal was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Signal {
    /// Ctrl+C in the terminal.
    Interrupt,
    #[cfg(unix)]
    Terminate,
}

#[cfg(unix)]
struct Asked {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Asked {
    fn listen() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    async fn tell(mut self, told: UnboundedSender<Signal>) {
        loop {
            let signal = tokio::select! {
                Some(()) = self.interrupt.recv() => Signal::Interrupt,
                Some(()) = self.terminate.recv() => Signal::Terminate,
                else => return,
            };
            // Nobody listens any more once the app is about to end.
            let _ = told.send(signal);
        }
    }
}

/// Windows sends none to an app without a terminal. This is for one that was
/// started from there.
#[cfg(windows)]
struct Asked(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Asked {
    fn listen() -> io::Result<Self> {
        tokio::signal::windows::ctrl_c().map(Self)
    }

    async fn tell(mut self, told: UnboundedSender<Signal>) {
        while self.0.recv().await.is_some() {
            let _ = told.send(Signal::Interrupt);
        }
    }
}

/// Polls a future on this thread until it is done, or gives up on it after
/// `wait`. Good for futures that need no runtime under them, like the answers
/// of the core, which runs on threads of its own.
pub(crate) fn wait_for<T>(future: impl Future<Output = T>, wait: Duration) -> Option<T> {
    struct Unpark(Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let until = Instant::now() + wait;
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return Some(value);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        // May return early for no reason; then the loop goes round again.
        thread::park_timeout(left);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        fs,
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
    };

    use allmedia_core::{AddRequest, Core, CoreConfig, CoreEvent, JobState, Registry};
    use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};
    use allmedia_testkit::{Server, ServerConfig, serve};
    use tokio::runtime::Runtime;

    use super::*;
    #[cfg(unix)]
    use crate::{
        Start,
        instance::{self, Place},
        paths::Paths,
    };
    use crate::{
        start_core,
        testing::{Folders, PATIENCE, only_job, wait_until},
    };
    #[cfg(unix)]
    use allmedia_ipc::{Endpoint, Link};
    #[cfg(unix)]
    use std::{
        env,
        io::{BufRead, BufReader},
        path::PathBuf,
        process::{Child, Command, Stdio},
    };

    const MIB: usize = 1024 * 1024;
    /// Longer than any test lasts.
    const AN_HOUR: Duration = Duration::from_secs(60 * 60);

    /// The answer of [`LastSave::run`], and the save itself for the next way
    /// out. On a thread of its own, so that a save that waits for ever fails
    /// the test instead of holding it up.
    fn run(last_save: LastSave) -> (bool, LastSave) {
        let (answer, answered) = mpsc::channel();
        thread::spawn(move || {
            // Nobody listens any more once the test has failed.
            let _ = answer.send((last_save.run(), last_save));
        });
        // Twice the most that a save is given here, but for the hour.
        answered
            .recv_timeout(2 * PATIENCE)
            .expect("the way out still waits for the core")
    }

    /// The way out that follows another one. It has an hour for the core, so
    /// that it answers at all shows that it did not wait.
    fn run_again(last_save: LastSave) -> bool {
        let wait = AN_HOUR;
        run(LastSave { wait, ..last_save }).0
    }

    /// The bytes a `Range` header such as `bytes=100-199` asks for.
    fn asked(range: &str) -> (usize, usize) {
        let (start, end) = range
            .strip_prefix("bytes=")
            .and_then(|r| r.split_once('-'))
            .unwrap();
        (start.parse().unwrap(), end.parse().unwrap())
    }

    /// How many bytes are in at least one of the ranges. Two may overlap: a
    /// connection that is done takes over the end of a slower one's.
    fn covered(mut ranges: Vec<(usize, usize)>) -> usize {
        ranges.sort_unstable();
        let mut next = 0;
        let mut bytes = 0;
        for (start, end) in ranges {
            let start = start.max(next);
            bytes += (end + 1).saturating_sub(start);
            next = next.max(end + 1);
        }
        bytes
    }

    #[test]
    fn a_download_goes_on_after_quitting_in_the_middle_of_it() {
        const LEN: usize = 16 * MIB;
        let server_runtime = Runtime::new().unwrap();
        // 16 KiB every 50 ms on each of the 8 connections: over 6 seconds for
        // the whole file.
        let server = server_runtime.block_on(serve(ServerConfig {
            chunk_delay: Duration::from_millis(50),
            ..ServerConfig::new(LEN)
        }));
        let folders = Folders::new("quit");
        let core = start_core(&folders.0.paths()).unwrap();
        let mut events = core.subscribe();
        wait_for(core.add(AddRequest::new(server.url())), PATIENCE)
            .unwrap()
            .unwrap();
        let seen = loop {
            let event = wait_for(events.recv(), PATIENCE).unwrap().unwrap();
            if let CoreEvent::Progress(jobs) = event
                && let Some(job) = jobs.iter().find(|job| job.downloaded >= MIB as u64)
            {
                break job.downloaded;
            }
        };

        // Our own quit, then the system's hook.
        let (stopped, last_save) = run(LastSave::new(core.clone(), PATIENCE));
        assert!(stopped && last_save.saves_everything());
        assert!(run_again(last_save));
        drop(core);

        goes_on(&server, &folders, seen);
    }

    /// Starts the app again after a way out in the middle of a download of the
    /// server's file, of which at least `seen` bytes were there. It has to go
    /// on where it was.
    fn goes_on(server: &Server, folders: &Folders, seen: u64) {
        let len = server.body.len();
        server.state.chunk_delay_ms.store(0, Ordering::SeqCst);
        let ranges_before = server.state.range_log.lock().unwrap().len();
        let core = start_core(&folders.0.paths()).unwrap();
        let found = only_job(&core);
        assert!(!matches!(found.state, JobState::Paused), "{found:?}");
        let kept = usize::try_from(found.downloaded).unwrap();
        assert!(found.downloaded >= seen, "{kept} kept of {seen}");
        assert!(kept < len, "it was done before the quit");

        wait_until("the download to end", || {
            let job = only_job(&core);
            assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
            job.state == JobState::Completed
        });
        let done = only_job(&core);
        // Not `assert_eq`: it would print 16 MiB twice.
        assert!(fs::read(done.dest.unwrap()).unwrap() == *server.body);

        // The server was asked for what was missing at the quit, and for
        // nothing that was there.
        let log = server.state.range_log.lock().unwrap();
        let ranges: Vec<_> = log[ranges_before..]
            .iter()
            .filter(|range| *range != "bytes=0-0")
            .map(|range| asked(range))
            .collect();
        assert_eq!(covered(ranges.clone()), len - kept, "{ranges:?}");
        assert!(LastSave::new(core, PATIENCE).run());
    }

    /// The link for [`the_app_in_a_process_of_its_own`].
    #[cfg(unix)]
    const LINK: &str = "ALLMEDIA_TEST_LINK";

    /// Killed with the test that started it.
    #[cfg(unix)]
    struct Process(Child);

    #[cfg(unix)]
    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The app as `main` starts it, without a window, until a signal ends it.
    /// Not a test: the next one runs it in a process of its own.
    #[cfg(unix)]
    #[test]
    #[ignore = "it is the app for the test of the signals"]
    fn the_app_in_a_process_of_its_own() {
        let Ok(link) = env::var(LINK) else {
            return;
        };
        let paths = Paths::detect();
        let start = Start::new(&paths, vec![Link::new(link)]).unwrap();
        let mut signals = start.signals.unwrap();
        let running = start.app.unwrap().serve(&paths);
        wait_for(instance::add_each(&running.core, running.links), PATIENCE).unwrap();
        let mut events = running.core.subscribe();
        loop {
            let event = wait_for(events.recv(), PATIENCE).unwrap().unwrap();
            if let CoreEvent::Progress(jobs) = event
                && let Some(job) = jobs.iter().find(|job| job.downloaded >= MIB as u64)
            {
                println!("\nhas {}", job.downloaded);
                break;
            }
        }
        let signal = wait_for(signals.recv(), PATIENCE).unwrap().unwrap();
        println!("\ntold {signal:?}");
        assert!(running.last_save.run());
    }

    /// What is in the folder where the processes of the app meet.
    #[cfg(unix)]
    fn meeting_point(folders: &Folders) -> Vec<PathBuf> {
        let folder = folders.0.data.join("ipc");
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn a_signal_in_the_middle_of_a_download_saves_like_a_quit() {
        const LEN: usize = 16 * MIB;
        const APP: &str = "quit::tests::the_app_in_a_process_of_its_own";
        // What a clean quit leaves behind.
        let quit = Folders::new("clean");
        let start = Endpoint::make_data_folder(&quit.0.data)
            .map(|()| instance::take_place(&quit.0.data, &[]));
        let Ok(Place::App(Ok(claimed))) = start else {
            panic!("not the app");
        };
        let core = start_core(&quit.0.paths()).unwrap();
        let (reception, _tasks) = claimed.serve(core.clone());
        assert!(LastSave::new(core, PATIENCE).closing(Some(reception)).run());
        let clean = meeting_point(&quit);

        let server_runtime = Runtime::new().unwrap();
        for (signal, name) in [("TERM", "Terminate"), ("INT", "Interrupt")] {
            let server = server_runtime.block_on(serve(ServerConfig {
                chunk_delay: Duration::from_millis(50),
                ..ServerConfig::new(LEN)
            }));
            let folders = Folders::new(&format!("sig{signal}"));
            let app = Command::new(env::current_exe().unwrap())
                .args([APP, "--exact", "--ignored", "--nocapture"])
                // On the main thread, like the app.
                .arg("--test-threads=1")
                .env(LINK, server.url().as_str())
                .env("ALLMEDIA_DATA_DIR", &folders.0.data)
                .env("ALLMEDIA_DOWNLOAD_DIR", &folders.0.downloads)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut app = Process(app);
            let mut said = BufReader::new(app.0.stdout.take().unwrap()).lines();
            let mut says = |what: &str| {
                let line = said.by_ref().map(Result::unwrap);
                line.filter_map(|line| line.strip_prefix(what).map(str::to_owned))
                    .next()
                    .unwrap_or_else(|| panic!("the app ended before it said {what:?}"))
            };
            let seen = says("has ").parse().unwrap();
            assert_ne!(meeting_point(&folders), clean, "nobody can reach the app");
            let pid = app.0.id().to_string();
            let sent = Command::new("kill").args(["-s", signal, &pid]).status();
            assert!(sent.unwrap().success());
            assert_eq!(says("told "), name);
            // By itself and with a success, not by the signal.
            assert!(app.0.wait().unwrap().success());
            assert_eq!(meeting_point(&folders), clean);
            goes_on(&server, &folders, seen);
        }
    }

    /// Stands in for a core that hangs: it holds on to the thread it is
    /// called on until it is let go.
    struct Stuck {
        holding: Arc<AtomicUsize>,
        let_go: Arc<AtomicBool>,
    }

    impl Extractor for Stuck {
        fn id(&self) -> &'static str {
            "stuck"
        }

        fn matches(&self, _: &Url) -> bool {
            true
        }

        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            _: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            self.holding.fetch_add(1, Ordering::SeqCst);
            while !self.let_go.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            Box::pin(async { Err(ExtractError::NotFound) })
        }
    }

    #[test]
    fn a_core_that_never_answers_is_given_up_on() {
        const WAIT: Duration = Duration::from_secs(1);
        let folders = Folders::new("stuck");
        let holding = Arc::new(AtomicUsize::new(0));
        let let_go = Arc::new(AtomicBool::new(false));
        let mut extractors = Registry::new();
        extractors.add(Stuck {
            holding: holding.clone(),
            let_go: let_go.clone(),
        });
        let core = Core::start(CoreConfig {
            extractors,
            ..CoreConfig::new(&folders.0.downloads)
        })
        .unwrap();
        // The core has two threads. Two jobs take both.
        for n in 0..2 {
            let link = AddRequest::new(format!("http://127.0.0.1:9/{n}"));
            let _ = wait_for(core.add(link), WAIT);
        }
        wait_until("the core to be stuck", || {
            holding.load(Ordering::SeqCst) == 2
        });

        // Nobody has let go of the core, so any answer means giving up on it.
        let started = Instant::now();
        let (stopped, last_save) = run(LastSave::new(core, WAIT));
        assert!(!stopped);
        assert!(started.elapsed() >= WAIT, "the core did not get its time");
        // The system's hook that follows does not wait all over again.
        assert!(!run_again(last_save));
        let_go.store(true, Ordering::SeqCst);
    }

    #[test]
    fn two_ways_out_at_once_share_one_save() {
        let folders = Folders::new("twice");
        let last_save = LastSave::new(start_core(&folders.0.paths()).unwrap(), PATIENCE);
        // The core stops for the first of them. The other must not take a
        // core that is gone for a loss.
        thread::scope(|scope| {
            let ways: Vec<_> = (0..4).map(|_| scope.spawn(|| last_save.run())).collect();
            assert!(ways.into_iter().all(|way| way.join().unwrap()));
        });
    }

    #[test]
    fn a_core_that_stopped_by_itself_is_reported() {
        let folders = Folders::new("gone");
        let core = start_core(&folders.0.paths()).unwrap();
        wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
        let last_save = LastSave::new(core, QUIT_WAIT);
        assert!(!last_save.run() && !last_save.saves_everything());
    }

    /// Takes new downloads and refuses every change to one, like a disk that
    /// has run full.
    pub(crate) const REFUSES_CHANGES: &[u8] =
        include_bytes!("../../../crates/allmedia-core/tests/fixtures/refuses-changes.sqlite3");

    #[test]
    fn a_core_that_could_not_save_everything_has_stopped_all_the_same() {
        let server_runtime = Runtime::new().unwrap();
        let server = server_runtime.block_on(serve(ServerConfig::new(1024)));
        let folders = Folders::new("full-disk");
        fs::write(folders.0.data.join("downloads.sqlite3"), REFUSES_CHANGES).unwrap();
        let core = start_core(&folders.0.paths()).unwrap();
        wait_for(core.add(AddRequest::new(server.url())), PATIENCE)
            .unwrap()
            .unwrap();
        wait_until("the download to end", || {
            only_job(&core).state == JobState::Completed
        });

        let last_save = LastSave::new(core.clone(), PATIENCE);
        assert!(last_save.run());
        assert!(!last_save.saves_everything());
        assert!(matches!(
            wait_for(core.shutdown(), PATIENCE),
            Some(Err(CoreError::Shutdown))
        ));
    }
}
