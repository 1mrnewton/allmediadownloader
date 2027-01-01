//! The native host, started to put its manifest where a browser looks for it,
//! or to take it away again. Its README has the commands and the exit codes.

use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use tracing::{info, warn};

use super::Browser;

/// The program beside this one.
const PROGRAM: &str = if cfg!(windows) {
    "allmedia-native-host.exe"
} else {
    "allmedia-native-host"
};
/// How long it may take. It writes one small file.
const LIMIT: Duration = Duration::from_secs(10);
/// How long it may still take once nobody wants it any more. It is not stopped
/// at once: in the middle of its work it would leave a part of a file.
const LAST: Duration = Duration::from_secs(1);
/// Its exit code when an entry of another program is in the way.
const TAKEN: i32 = 3;
/// More of its words than this nobody wants to know.
const MAX_WORDS: u64 = 16 * 1024;

/// Why the native host did not do it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The program is not there.
    Missing,
    /// This entry is there already, of another program. It was left as it is.
    Taken(String),
    /// It gave no answer in time, and was stopped.
    Silent,
    /// Anything else. The log has what it said.
    Failed,
}

/// Tells the native host's work that nobody waits for it any more.
#[derive(Clone, Debug, Default)]
pub(crate) struct Stop(Arc<AtomicBool>);

impl Stop {
    pub(crate) fn raise(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn is_raised(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// How the native host is started.
#[derive(Clone, Debug)]
pub(crate) struct Host {
    program: PathBuf,
    /// Stands in for the user's home folder.
    root: Option<PathBuf>,
    limit: Duration,
}

impl Host {
    /// The one in this folder. With a `root` it writes there, and not where
    /// the browsers of this computer look.
    pub(crate) fn beside(programs: &Path, root: Option<&Path>) -> Self {
        Self {
            program: programs.join(PROGRAM),
            root: root.map(Path::to_owned),
            limit: LIMIT,
        }
    }

    /// Lets this extension of a browser start the native host. Takes as long
    /// as the program does, or not much longer than until `stop`.
    pub(crate) fn install(&self, browser: Browser, id: &str, stop: &Stop) -> Result<(), Failure> {
        self.run("install", browser, &["--id", id], stop)
    }

    /// Takes that back.
    pub(crate) fn uninstall(&self, browser: Browser) -> Result<(), Failure> {
        self.run("uninstall", browser, &[], &Stop::default())
    }

    /// The same for somebody who does not wait for it.
    pub(crate) fn take_back(&self, browser: Browser) -> Result<(), Failure> {
        let stop = Stop::default();
        stop.raise();
        self.run("uninstall", browser, &[], &stop)
    }

    fn run(
        &self,
        command: &str,
        browser: Browser,
        more: &[&str],
        stop: &Stop,
    ) -> Result<(), Failure> {
        let mut args: Vec<OsString> = vec![command.into(), "--browser".into()];
        args.push(browser.word().into());
        args.extend(more.iter().map(OsString::from));
        if let Some(root) = &self.root {
            args.extend(["--root".into(), root.into()]);
        }
        let done = self.answer(&args, stop);
        match &done {
            Ok(()) => info!(command, browser = browser.word(), "the native host did it"),
            Err(failure) => {
                warn!(
                    command,
                    browser = browser.word(),
                    ?failure,
                    "the native host did not"
                );
            }
        }
        done
    }

    fn answer(&self, args: &[OsString], stop: &Stop) -> Result<(), Failure> {
        if !self.program.is_file() {
            return Err(Failure::Missing);
        }
        let output = match output(&self.program, args, self.limit, stop) {
            Ok(Some(output)) => output,
            Ok(None) => return Err(Failure::Silent),
            Err(e) => {
                warn!("the native host can't be started: {e}");
                return Err(Failure::Failed);
            }
        };
        if output.status.success() {
            return Ok(());
        }
        let entry = output.said.lines().next().unwrap_or_default().trim();
        if output.status.code() == Some(TAKEN) && !entry.is_empty() {
            return Err(Failure::Taken(entry.to_owned()));
        }
        warn!(status = %output.status, "the native host said: {}", output.problem.trim());
        Err(Failure::Failed)
    }
}

struct Output {
    status: ExitStatus,
    said: String,
    problem: String,
}

/// Runs a program to its end. `None` if that takes longer than `limit`, or
/// than [`LAST`] after `stop`: then it is stopped.
fn output(
    program: &Path,
    args: &[impl AsRef<OsStr>],
    limit: Duration,
    stop: &Stop,
) -> io::Result<Option<Output>> {
    let mut until = Instant::now() + limit;
    let mut is_last = false;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let said = child.stdout.take().map(words_of);
    let problem = child.stderr.take().map(words_of);
    loop {
        if let Some(status) = child.try_wait()? {
            // It has ended. Only a program that it has started could still
            // hold its output open, and nobody waits for that.
            let rest = until.saturating_duration_since(Instant::now());
            let words = |from: Option<mpsc::Receiver<String>>| {
                from.and_then(|from| from.recv_timeout(rest).ok())
                    .unwrap_or_default()
            };
            return Ok(Some(Output {
                status,
                said: words(said),
                problem: words(problem),
            }));
        }
        if stop.is_raised() && !is_last {
            is_last = true;
            until = until.min(Instant::now() + LAST);
        }
        if Instant::now() >= until {
            // It may end by itself just now.
            let _ = child.kill();
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Reads what a program writes, on a thread of its own, so that it never
/// waits for a reader.
fn words_of(mut from: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (words, reader) = mpsc::channel();
    thread::spawn(move || {
        let mut text = Vec::new();
        let _ = from.by_ref().take(MAX_WORDS).read_to_end(&mut text);
        let _ = words.send(String::from_utf8_lossy(&text).into_owned());
        let _ = io::copy(&mut from, &mut io::sink());
    });
    reader
}

#[cfg(test)]
#[cfg(unix)]
pub(crate) mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;
    use crate::testing;

    impl Host {
        pub(crate) fn within(self, limit: Duration) -> Self {
            Self { limit, ..self }
        }
    }

    /// Puts a stand-in for the native host in this folder: a script that
    /// writes its arguments down, one on a line, and then does `then`.
    pub(crate) fn stand_in(programs: &Path, then: &str) {
        let program = programs.join(PROGRAM);
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >\"$0.args\"\n{then}\n");
        // One that is just being started can't be written over.
        let new = program.with_extension("new");
        fs::write(&new, script).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&new, &program).unwrap();
    }

    /// What the stand-in was started with last.
    pub(crate) fn arguments(programs: &Path) -> Vec<String> {
        let text = fs::read_to_string(programs.join(format!("{PROGRAM}.args")));
        text.unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    fn folders() -> (testing::Folders, PathBuf) {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folders = testing::Folders::new(&format!("host-{number}"));
        let programs = folders.0.data.clone();
        (folders, programs)
    }

    #[test]
    fn it_is_started_with_these_arguments_and_no_others() {
        let (_folders, programs) = folders();
        stand_in(&programs, "exit 0");
        let host = Host::beside(&programs, None).within(testing::PATIENCE);
        for browser in Browser::ALL {
            host.install(browser, ID, &Stop::default()).unwrap();
            let expected = ["install", "--browser", browser.word(), "--id", ID];
            assert_eq!(arguments(&programs), expected);
            host.uninstall(browser).unwrap();
            let expected = ["uninstall", "--browser", browser.word()];
            assert_eq!(arguments(&programs), expected);
        }
        // Nothing of it goes through a shell.
        let root = programs.join("a b; $(touch x)");
        let host = Host::beside(&programs, Some(&root)).within(testing::PATIENCE);
        host.uninstall(Browser::Edge).unwrap();
        let expected = ["uninstall", "--browser", "edge", "--root"];
        assert_eq!(arguments(&programs)[..4], expected);
        assert_eq!(arguments(&programs)[4..], [root.to_str().unwrap()]);
    }

    #[test]
    fn each_way_to_fail_is_told_apart() {
        let (_folders, programs) = folders();
        let host = Host::beside(&programs, None).within(testing::PATIENCE);
        let fails = |host: &Host| {
            host.install(Browser::Chrome, ID, &Stop::default())
                .unwrap_err()
        };
        assert_eq!(fails(&host), Failure::Missing);
        for (then, failure) in [
            ("echo no >&2; exit 1", Failure::Failed),
            // An entry with no name is nothing to go by.
            ("exit 3", Failure::Failed),
            ("kill -9 $$", Failure::Failed),
            (
                "echo '/a b/x.json'; echo left >&2; exit 3",
                Failure::Taken("/a b/x.json".to_owned()),
            ),
        ] {
            stand_in(&programs, then);
            assert_eq!(fails(&host), failure, "{then}");
        }
        // A file that nobody may start.
        fs::remove_file(programs.join(PROGRAM)).unwrap();
        fs::write(programs.join(PROGRAM), "").unwrap();
        assert_eq!(fails(&host), Failure::Failed);
        // Much more than anybody reads.
        stand_in(
            &programs,
            "i=0; while [ $i -lt 3000 ]; do echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa; \
             i=$((i + 1)); done",
        );
        host.install(Browser::Chrome, ID, &Stop::default()).unwrap();
    }

    #[test]
    fn one_that_hangs_is_stopped() {
        let (_folders, programs) = folders();
        stand_in(&programs, "echo $$ >\"$0.pid\"; exec sleep 600");
        // Whether it got as far as the `sleep` by then does not matter.
        let host = Host::beside(&programs, None).within(Duration::from_millis(300));
        let failure = host.uninstall(Browser::Firefox).unwrap_err();
        assert_eq!(failure, Failure::Silent);
        // It is gone: a signal finds nobody.
        if let Ok(pid) = fs::read_to_string(programs.join(format!("{PROGRAM}.pid"))) {
            let mut alive = Command::new("kill");
            alive.args(["-0", pid.trim()]).stderr(Stdio::null());
            let alive = alive.status().unwrap();
            assert!(!alive.success());
        }
    }

    #[test]
    fn one_that_nobody_waits_for_any_more_is_soon_over() {
        let (_folders, programs) = folders();
        let limit = 2 * testing::PATIENCE;
        let host = Host::beside(&programs, None).within(limit);
        let start = Instant::now();
        stand_in(&programs, "exec sleep 600");
        let stop = Stop::default();
        let raises = thread::spawn({
            let (stop, programs) = (stop.clone(), programs.clone());
            move || {
                // It is at work.
                while arguments(&programs).is_empty() && start.elapsed() < testing::PATIENCE {
                    thread::sleep(Duration::from_millis(5));
                }
                stop.raise();
            }
        });
        let failure = host.install(Browser::Chrome, ID, &stop).unwrap_err();
        raises.join().unwrap();
        assert_eq!(failure, Failure::Silent);
        assert_eq!(host.take_back(Browser::Chrome), Err(Failure::Silent));
        assert!(start.elapsed() < limit);

        // What it has begun it may end: no half of a file is left.
        stand_in(&programs, "sleep 0.05; echo done >\"$0.done\"");
        host.install(Browser::Chrome, ID, &stop).unwrap();
        assert!(programs.join(format!("{PROGRAM}.done")).is_file());
    }
}
