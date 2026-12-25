//! Running the program: one process at a time, with its three pipes, and a
//! way to end it from another thread.
//!
//! Each pipe has a thread. stdout and stderr are read all the time, or a
//! program with much to say would wait for ever on a full pipe; stdin is
//! written while they are read, for the same reason. The caller's thread
//! sleeps until the process ends or is stopped.

use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use crate::log::read_lines;

/// How long the pipes may stay open after the process has ended. They close
/// with it, unless it started a process of its own that holds them.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// How long a killed process gets to disappear before nobody waits for it
/// any more. It takes this long only when the system itself is stuck.
const LAST_BREATH: Duration = Duration::from_secs(5);

/// How often a process whose output is still open is asked whether it has
/// ended all the same. Its output closing says so at once; this is for one
/// whose pipes are held by another process.
const ASK_ANYWAY: Duration = Duration::from_millis(200);

/// Held while a process is started. On macOS a pipe is open to every
/// process that is started in the moment before it is marked as private, so
/// two starts at once could leave one program holding the other's input
/// open, which would then never end.
static STARTING: Mutex<()> = Mutex::new(());

/// What goes into the program's standard input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Feed {
    Nothing,
    Text(Vec<u8>),
    /// Files, end to end. Their names never reach the command line, so there
    /// can be any number of them.
    Files(Vec<PathBuf>),
}

/// How the feeding went.
#[derive(Debug)]
pub(crate) enum Fed {
    All,
    /// The program closed its input before the end.
    Unread,
    Failed(PathBuf, io::Error),
}

/// How a process ended.
#[derive(Debug)]
pub(crate) enum Ended {
    Exited(ExitStatus, Fed),
    Stopped,
    TimedOut,
}

/// Who listens to a process. Each is called on a thread of its own.
pub(crate) struct Listeners {
    pub(crate) stdout: Box<dyn FnMut(&str) + Send>,
    pub(crate) stderr: Box<dyn FnMut(&str) + Send>,
    /// Bytes fed so far.
    pub(crate) fed: Box<dyn FnMut(u64) + Send>,
}

/// Ends the current process, whichever it is, and keeps new ones from
/// starting.
#[derive(Debug, Default)]
pub(crate) struct Stopper {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct State {
    stopped: bool,
    /// Set once the output is being put in its place; from then on it is
    /// too late to stop.
    committed: bool,
    child: Option<Child>,
    /// Counts processes, so that a thread left over from an earlier one is
    /// not taken for the current one's.
    run: u64,
    stdout_open: bool,
    stderr_open: bool,
    fed: Option<Fed>,
}

impl Stopper {
    /// Every change is complete in itself, so a poisoned lock still guards a
    /// sound value.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn stop(&self) {
        let mut state = self.state();
        if state.committed {
            return;
        }
        state.stopped = true;
        if let Some(child) = &mut state.child {
            // It may have ended by itself, which is as good.
            let _ = child.kill();
        }
        drop(state);
        self.changed.notify_all();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// Claims the right to finish. `false` when it was stopped first.
    pub(crate) fn commit(&self) -> bool {
        let mut state = self.state();
        state.committed = !state.stopped;
        state.committed
    }

    fn update(&self, run: u64, change: impl FnOnce(&mut State)) {
        let mut state = self.state();
        if state.run == run {
            change(&mut state);
        }
        drop(state);
        self.changed.notify_all();
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>, at_most: Duration) -> MutexGuard<'a, State> {
        self.changed
            .wait_timeout(state, at_most)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

/// Runs the program to its end. The error is the system's, for a program
/// that could not be started.
pub(crate) fn run(
    program: &Path,
    args: &[OsString],
    feed: Feed,
    listeners: Listeners,
    stopper: &Arc<Stopper>,
    limit: Option<Duration>,
) -> io::Result<Ended> {
    if stopper.is_stopped() {
        return Ok(Ended::Stopped);
    }
    let deadline = limit.map(|limit| Instant::now() + limit);
    let mut child = {
        let _alone = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        command(program, args, &feed).spawn()?
    };
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());

    let run = {
        let mut state = stopper.state();
        state.run += 1;
        state.stdout_open = stdout.is_some();
        state.stderr_open = stderr.is_some();
        state.fed = stdin.is_none().then_some(Fed::All);
        if state.stopped {
            let _ = child.kill();
        }
        state.child = Some(child);
        state.run
    };
    // From here on the process has to be waited for, whatever happens.
    let reaper = Reaper(stopper);

    let Listeners {
        stdout: mut on_stdout,
        stderr: mut on_stderr,
        fed: on_fed,
    } = listeners;
    if let Some(pipe) = stdout {
        spawn(stopper, move |stopper| {
            read_lines(pipe, |line| on_stdout(line));
            stopper.update(run, |state| state.stdout_open = false);
        })?;
    }
    if let Some(pipe) = stderr {
        spawn(stopper, move |stopper| {
            read_lines(pipe, |line| on_stderr(line));
            stopper.update(run, |state| state.stderr_open = false);
        })?;
    }
    if let Some(pipe) = stdin {
        spawn(stopper, move |stopper| {
            let fed = give(pipe, feed, on_fed);
            stopper.update(run, |state| state.fed = Some(fed));
        })?;
    }

    let mut state = stopper.state();
    let mut pause = Duration::from_millis(1);
    let status = loop {
        if let Some(child) = &mut state.child
            && let Some(status) = child.try_wait()?
        {
            state.child = None;
            break status;
        }
        let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if state.stopped || left == Some(Duration::ZERO) {
            let ended = if state.stopped {
                Ended::Stopped
            } else {
                Ended::TimedOut
            };
            drop(state);
            drop(reaper);
            return Ok(ended);
        }
        // The program closes its output when it ends, which wakes this
        // thread. One that has closed it and goes on is asked more often.
        let next = if state.stdout_open {
            ASK_ANYWAY
        } else {
            pause = (pause * 2).min(Duration::from_millis(50));
            pause
        };
        state = stopper.wait(state, left.map_or(next, |left| left.min(next)));
    };

    let last = Instant::now() + LAST_WORDS;
    while state.stderr_open || state.stdout_open || state.fed.is_none() {
        let left = last.saturating_duration_since(Instant::now());
        if left.is_zero() || state.stopped {
            break;
        }
        state = stopper.wait(state, left);
    }
    if state.stopped {
        return Ok(Ended::Stopped);
    }
    let fed = state.fed.take().unwrap_or(Fed::Unread);
    Ok(Ended::Exited(status, fed))
}

/// Makes sure that the process is gone when a run is over, however it is
/// over.
struct Reaper<'a>(&'a Arc<Stopper>);

impl Drop for Reaper<'_> {
    fn drop(&mut self) {
        let Some(mut child) = self.0.state().child.take() else {
            return;
        };
        let _ = child.kill();
        let last = Instant::now() + LAST_BREATH;
        while Instant::now() < last {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        // Someone still has to collect it when it does end.
        let _ = thread::Builder::new().spawn(move || child.wait());
    }
}

fn spawn(stopper: &Arc<Stopper>, work: impl FnOnce(&Stopper) + Send + 'static) -> io::Result<()> {
    let stopper = Arc::clone(stopper);
    thread::Builder::new()
        .name("allmedia-ffmpeg-pipe".into())
        .spawn(move || work(&stopper))
        .map(drop)
}

fn command(program: &Path, args: &[OsString], feed: &Feed) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(match feed {
            Feed::Nothing => Stdio::null(),
            Feed::Text(_) | Feed::Files(_) => Stdio::piped(),
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Would write a report of every run into the current folder.
        .env_remove("FFREPORT")
        // Colour codes have no place in an error message.
        .env_remove("AV_LOG_FORCE_COLOR")
        .env("AV_LOG_FORCE_NOCOLOR", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashes up over a desktop app.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Writes everything into the program's input and closes it.
fn give(mut pipe: ChildStdin, feed: Feed, mut on_fed: Box<dyn FnMut(u64) + Send>) -> Fed {
    let files = match feed {
        Feed::Nothing => return Fed::All,
        Feed::Text(text) => {
            return match pipe.write_all(&text) {
                Ok(()) => Fed::All,
                Err(_) => Fed::Unread,
            };
        }
        Feed::Files(files) => files,
    };
    let mut buffer = vec![0; 256 * 1024];
    let mut all = 0;
    for path in files {
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) => return Fed::Failed(path, error),
        };
        loop {
            let read = match file.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Fed::Failed(path, error),
            };
            // The program is gone, or wants no more. How it ends says why.
            if pipe.write_all(&buffer[..read]).is_err() {
                return Fed::Unread;
            }
            all += read as u64;
            on_fed(all);
        }
    }
    Fed::All
}
