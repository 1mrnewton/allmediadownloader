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
/// How long a setup may still take once nobody wants it any more. It is not
/// stopped at once: in the middle of its work it would leave a part of a file.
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

/// The extension that the entry of a browser let in, if it had one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Before(Option<String>);

/// What has come of a setup.
#[derive(Debug)]
pub(crate) struct Installed {
    pub(crate) done: Result<(), Failure>,
    /// What [`Host::put_back`] takes to undo it. `None` if nothing was
    /// changed.
    pub(crate) before: Option<Before>,
}

impl Installed {
    fn not(why: Failure) -> Self {
        Self {
            done: Err(why),
            before: None,
        }
    }
}

/// How the native host is started.
#[derive(Clone, Debug)]
pub(crate) struct Host {
    program: PathBuf,
    /// Stands in for the user's home folder.
    root: Option<PathBuf>,
    limit: Duration,
    last: Duration,
}

impl Host {
    /// The one in this folder. With a `root` it writes there, and not where
    /// the browsers of this computer look.
    pub(crate) fn beside(programs: &Path, root: Option<&Path>) -> Self {
        Self {
            program: programs.join(PROGRAM),
            root: root.map(Path::to_owned),
            limit: LIMIT,
            last: LAST,
        }
    }

    /// Lets this extension of a browser start the native host. Takes as long
    /// as the program does, or not much longer than until `stop`. What an
    /// entry said before is read first, for it is written over.
    pub(crate) fn install(&self, browser: Browser, id: &str, stop: &Stop) -> Installed {
        let before = match self.run("installed", browser, &[], stop) {
            Ok(said) => said.lines().next().map(str::to_owned),
            Err(failure) => return Installed::not(failure),
        };
        if stop.is_raised() {
            return Installed::not(Failure::Silent);
        }
        let done = self.run("install", browser, &["--id", id], stop);
        // One that was silent may have done it all the same.
        let may_be_there = matches!(done, Ok(_) | Err(Failure::Silent));
        Installed {
            done: done.map(drop),
            before: may_be_there.then_some(Before(before)),
        }
    }

    /// Undoes an `install`. Nobody waits for this one, but it has to be done:
    /// it has all the time that it would have otherwise. An entry that is put
    /// back names the program of this copy of the app, whichever it named.
    pub(crate) fn put_back(&self, browser: Browser, before: &Before) -> Result<(), Failure> {
        match &before.0 {
            Some(id) => {
                let done = self.run("install", browser, &["--id", id], &Stop::default());
                done.map(drop)
            }
            None => self.uninstall(browser),
        }
    }

    /// Lets no extension of a browser start the native host any more.
    pub(crate) fn uninstall(&self, browser: Browser) -> Result<(), Failure> {
        let done = self.run("uninstall", browser, &[], &Stop::default());
        done.map(drop)
    }

    /// What it has said, if it did it.
    fn run(
        &self,
        command: &str,
        browser: Browser,
        more: &[&str],
        stop: &Stop,
    ) -> Result<String, Failure> {
        let mut args: Vec<OsString> = vec![command.into(), "--browser".into()];
        args.push(browser.word().into());
        args.extend(more.iter().map(OsString::from));
        if let Some(root) = &self.root {
            args.extend(["--root".into(), root.into()]);
        }
        let done = self.answer(&args, stop);
        match &done {
            Ok(_) => info!(command, browser = browser.word(), "the native host did it"),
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

    fn answer(&self, args: &[OsString], stop: &Stop) -> Result<String, Failure> {
        if !self.program.is_file() {
            return Err(Failure::Missing);
        }
        let output = match output(&self.program, args, [self.limit, self.last], stop) {
            Ok(Some(output)) => output,
            Ok(None) => return Err(Failure::Silent),
            Err(e) => {
                warn!("the native host can't be started: {e}");
                return Err(Failure::Failed);
            }
        };
        if output.status.success() {
            return Ok(output.said);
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
/// than `last` after `stop`: then it is stopped.
fn output(
    program: &Path,
    args: &[impl AsRef<OsStr>],
    [limit, last]: [Duration; 2],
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
            until = until.min(Instant::now() + last);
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

        /// It has this long once nobody wants it any more.
        pub(crate) fn and_then(self, last: Duration) -> Self {
            Self { last, ..self }
        }
    }

    /// Puts a stand-in for the native host in this folder: a script that
    /// writes its arguments down, one on a line, and then does `then`. Asked
    /// who is let in, it says what is in the [`entry`], and no more.
    pub(crate) fn stand_in(programs: &Path, then: &str) {
        let program = programs.join(PROGRAM);
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = installed ]; then\n\
             printf '%s\\n' \"$@\" >\"$0.asked\"\n\
             if [ -f \"$0.entry\" ]; then cat \"$0.entry\"; fi\n\
             exit 0\n\
             fi\n\
             printf '%s\\n' \"$@\" >\"$0.args\"\n\
             {then}\n"
        );
        // One that is just being started can't be written over.
        let new = program.with_extension("new");
        fs::write(&new, script).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&new, &program).unwrap();
    }

    /// For a stand-in that does what the native host would: these write the
    /// [`entry`], and take it away.
    pub(crate) const WRITE_ENTRY: &str = r#"printf '%s\n' "$5" >"$0.entry""#;
    pub(crate) const REMOVE_ENTRY: &str = r#"rm -f "$0.entry""#;

    /// The extension that such a stand-in lets in now.
    pub(crate) fn entry(programs: &Path) -> Option<String> {
        written(programs, "entry").pop()
    }

    /// What the stand-in was started with last.
    pub(crate) fn arguments(programs: &Path) -> Vec<String> {
        written(programs, "args")
    }

    fn written(programs: &Path, what: &str) -> Vec<String> {
        let text = fs::read_to_string(programs.join(format!("{PROGRAM}.{what}")));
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
            let installed = host.install(browser, ID, &Stop::default());
            assert_eq!(
                (installed.done, installed.before),
                (Ok(()), Some(Before(None)))
            );
            let expected = ["installed", "--browser", browser.word()];
            assert_eq!(written(&programs, "asked"), expected);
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
            let installed = host.install(Browser::Chrome, ID, &Stop::default());
            assert_eq!(installed.before, None);
            installed.done.unwrap_err()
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
        let installed = host.install(Browser::Chrome, ID, &Stop::default());
        installed.done.unwrap();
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

    const AT_WORK: &str = r#": >"$0.begun""#;

    /// Raises `stop` when the stand-in says that it is at work ([`AT_WORK`]),
    /// and then lets it go on.
    fn give_up(programs: &Path, stop: &Stop) -> thread::JoinHandle<()> {
        let (programs, stop) = (programs.to_owned(), stop.clone());
        thread::spawn(move || {
            let start = Instant::now();
            let begun = programs.join(format!("{PROGRAM}.begun"));
            while !begun.exists() && start.elapsed() < testing::PATIENCE {
                thread::sleep(Duration::from_millis(5));
            }
            stop.raise();
            fs::write(programs.join(format!("{PROGRAM}.go")), "").unwrap();
        })
    }

    /// The setup may not take long then, and what undoes it may: a native host
    /// that is slow with the one is slow with the other.
    #[test]
    fn a_setup_that_was_given_up_is_undone_however_long_that_takes() {
        const SHORT: Duration = Duration::from_millis(50);
        for before in [None, Some("the-one-before")] {
            let (_folders, programs) = folders();
            let host = Host::beside(&programs, None).within(2 * testing::PATIENCE);
            let host = host.and_then(SHORT);
            if let Some(id) = before {
                fs::write(programs.join(format!("{PROGRAM}.entry")), id).unwrap();
            }
            stand_in(
                &programs,
                &format!("{WRITE_ENTRY}; {AT_WORK}; exec sleep 600"),
            );
            let stop = Stop::default();
            let raises = give_up(&programs, &stop);
            let start = Instant::now();
            let installed = host.install(Browser::Chrome, ID, &stop);
            raises.join().unwrap();
            assert!(start.elapsed() < 2 * testing::PATIENCE);
            assert_eq!(installed.done, Err(Failure::Silent));
            let was = installed.before.unwrap();
            assert_eq!(was, Before(before.map(str::to_owned)));
            assert_eq!(entry(&programs).as_deref(), Some(ID));

            // Much longer than a setup would have had.
            let slow = format!(
                "sleep 0.5; if [ $1 = install ]; then {WRITE_ENTRY}; else {REMOVE_ENTRY}; fi"
            );
            stand_in(&programs, &slow);
            host.put_back(Browser::Chrome, &was).unwrap();
            assert_eq!(entry(&programs).as_deref(), before);
        }
    }

    #[test]
    fn what_a_setup_has_begun_it_may_end() {
        let (_folders, programs) = folders();
        let host = Host::beside(&programs, None).within(testing::PATIENCE);
        let host = host.and_then(testing::PATIENCE);
        let waits = "while [ ! -f \"$0.go\" ]; do sleep 0.01; done";
        stand_in(&programs, &format!("{AT_WORK}; {waits}; {WRITE_ENTRY}"));
        let stop = Stop::default();
        let raises = give_up(&programs, &stop);
        let installed = host.install(Browser::Chrome, ID, &stop);
        raises.join().unwrap();
        assert_eq!(installed.done, Ok(()));
        assert_eq!(entry(&programs).as_deref(), Some(ID));

        // One that was given up before it began does not begin.
        stand_in(&programs, REMOVE_ENTRY);
        let installed = host.install(Browser::Chrome, ID, &stop);
        assert!(installed.done.is_err() && installed.before.is_none());
        assert_eq!(entry(&programs).as_deref(), Some(ID));
    }
}
