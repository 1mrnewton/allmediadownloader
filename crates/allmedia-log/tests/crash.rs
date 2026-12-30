//! Crashes of a real process: this program starts itself again in one of its
//! [`role`]s, looks at how that ended, and at what it left behind.
//!
//! There is no test harness, because it runs tests on threads of its own and
//! catches their panics. Here `main` is the main thread, and a panic on it is
//! the end.
//!
//! Some roles end with an abort. macOS writes a file about every process that
//! does, into `~/Library/Logs/DiagnosticReports`, and a test leaves nothing
//! outside of the project. So there, a role exits at the last place where the
//! standard library calls a hook before it aborts: all of our code has run by
//! then. The role that has no such place is left out. To see the aborts all the
//! same, and remove the files afterwards:
//!
//! ```text
//! ALLMEDIA_KNOWN_ABORT=1 cargo test -p allmedia-log --test crash
//! ```

#![allow(clippy::unwrap_used)]

use std::{
    env,
    fmt::{self, Display},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    ops::Range,
    panic::{self, catch_unwind},
    path::{Path, PathBuf},
    process::{self, Command, Output, Stdio},
    thread,
};

use allmedia_log::{
    Config,
    crash::{self, About, Report, unseen},
    init,
};
use tracing::info;
use url::Url;

const ROLE: &str = "ALLMEDIA_CRASH_TEST_ROLE";
const FOLDER: &str = "ALLMEDIA_CRASH_TEST_FOLDER";
/// Asks for aborts on macOS, too. Other tests of the workspace that would leave
/// a file of the system's behind ask for the same.
const ABORT: &str = "ALLMEDIA_KNOWN_ABORT";
/// What a role that does not abort exits with. A shell says the same of a
/// process that did.
const NO_ABORT: i32 = 134;
/// The name of the user, whose home folder has a space in it.
const USER: &str = "ama owusu";

const CHECKS: &[(&str, fn())] = &[
    ("the_arguments_choose_checks", the_arguments_choose_checks),
    ("a_panic_on_the_main_thread", a_panic_on_the_main_thread),
    ("a_panic_on_another_thread", a_panic_on_another_thread),
    ("a_panic_inside_the_hook", a_panic_inside_the_hook),
    (
        "a_panic_inside_a_panics_message",
        a_panic_inside_a_panics_message,
    ),
    ("a_panic_that_cannot_unwind", a_panic_that_cannot_unwind),
    ("a_panic_that_is_caught", a_panic_that_is_caught),
    ("a_panic_inside_the_log", a_panic_inside_the_log),
    ("ways_to_end_are_told_apart", ways_to_end_are_told_apart),
    ("two_processes_at_once", two_processes_at_once),
    ("nothing_private_is_left", nothing_private_is_left),
    ("many_panics_make_few_files", many_panics_make_few_files),
    ("a_crash_after_many_panics", a_crash_after_many_panics),
    #[cfg(unix)]
    ("a_full_disk_leaves_no_files", a_full_disk_leaves_no_files),
    ("a_folder_that_was_deleted", a_folder_that_was_deleted),
    ("a_folder_that_cannot_be_made", a_folder_that_cannot_be_made),
];

/// The checks for which there is nothing to see without an abort.
const NEEDS_ABORT: [&str; 1] = ["a_panic_inside_a_panics_message"];

fn main() {
    if let Ok(name) = env::var(ROLE) {
        role(&name, &PathBuf::from(env::var_os(FOLDER).unwrap()));
        return;
    }
    let asked = Asked::from(env::args().skip(1));
    let wanted = CHECKS.iter().filter(|(name, _)| asked.wants(name));
    if asked.list {
        wanted.for_each(|(name, _)| println!("{name}: test"));
        return;
    }
    let (mut passed, mut ignored) = (0, 0);
    for (name, check) in wanted {
        print!("test {name} ... ");
        // A check that fails ends the program right behind its name.
        let _ = io::stdout().flush();
        if !aborts() && NEEDS_ABORT.contains(name) {
            println!("ignored, needs {ABORT}=1");
            ignored += 1;
        } else {
            check();
            println!("ok");
            passed += 1;
        }
    }
    let result = if passed > 0 {
        "ok"
    } else {
        "nothing was checked"
    };
    let others = CHECKS.len() - passed - ignored;
    println!("\ntest result: {result}. {passed} passed; {ignored} ignored; {others} filtered out");
}

fn aborts() -> bool {
    !cfg!(target_os = "macos") || env::var_os(ABORT).is_some()
}

/// What the arguments ask for. `cargo test` hands the same ones to all the
/// tests of a run, so they mean here what they mean to the usual harness.
#[derive(Default)]
struct Asked {
    /// Parts of names. Without any, every check is meant.
    names: Vec<String>,
    skipped: Vec<String>,
    /// The names are whole ones.
    exact: bool,
    list: bool,
    /// Only what is ignored otherwise, which is nothing here.
    ignored: bool,
}

impl Asked {
    fn from(args: impl IntoIterator<Item = String>) -> Self {
        let mut asked = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (flag, value) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with('-') => (flag, Some(value.to_owned())),
                _ => (arg.as_str(), None),
            };
            match flag {
                "--exact" => asked.exact = true,
                "--list" => asked.list = true,
                "--ignored" => asked.ignored = true,
                "--skip" => asked.skipped.extend(value.or_else(|| args.next())),
                // The next argument is theirs, and not the name of a check.
                "--test-threads" | "--color" | "--format" | "--logfile" | "--shuffle-seed"
                | "-Z" => {
                    let _ = value.or_else(|| args.next());
                }
                _ if flag.starts_with('-') => {}
                _ => asked.names.push(arg),
            }
        }
        asked
    }

    fn wants(&self, name: &str) -> bool {
        let is_meant = |part: &String| {
            if self.exact {
                name == part
            } else {
                name.contains(part.as_str())
            }
        };
        !self.ignored
            && (self.names.is_empty() || self.names.iter().any(is_meant))
            && !self.skipped.iter().any(is_meant)
    }
}

// ---- the program that crashes ------------------------------------------------

/// What was typed, sent and opened by the user, and the words of it that must
/// not be in a report.
const PRIVATE: &str = "GET https://LOGIN:PASSWORD@media.test/PATH/v.mp4?token=TOKEN#FRAGMENT\n\
    Cookie: sid=COOKIE; other=COOKIE\n\
    authorization: Bearer AUTHORIZATION\n\
    headers [(\"Set-Cookie\", \"sid=COOKIE\")]";
const LINK: &str = "https://LOGIN:PASSWORD@media.test/PATH/v.mp4?token=TOKEN#FRAGMENT";
const SECRETS: [&str; 8] = [
    "PASSWORD",
    "PATH",
    "TOKEN",
    "FRAGMENT",
    "COOKIE",
    "AUTHORIZATION",
    "LOGIN",
    USER,
];

fn role(name: &str, folder: &Path) {
    let start = || {
        let about = About {
            name: "Test App",
            version: "1.2.3",
        };
        let installed = crash::install(crashes(folder), about);
        println!("last run: {:?}", installed.last_run());
        installed
    };
    match name {
        "ends" => start().ended(),
        "main" => {
            init(Config::new(folder.join("logs").join("app.log"))).unwrap();
            info!(target: "allmedia_test", "the app has started");
            // Set before ours, so it is called after it.
            panic::set_hook(Box::new(|info| {
                let at = info.location().unwrap().line();
                println!("the hook before: line {at}");
            }));
            let _installed = start();
            println!("panics on line {}", line!() + 1);
            panic!("the answer is {}\nnot 42", 41);
        }
        "thread" => {
            let installed = start();
            let run = || panic!("one download failed");
            let worker = thread::Builder::new().name("worker 1".to_owned());
            assert!(worker.spawn(run).unwrap().join().is_err());
            println!("goes on");
            installed.ended();
        }
        "in hook" => {
            panic::set_hook(Box::new(|_| {
                if !aborts() {
                    process::exit(NO_ABORT);
                }
                panic!("the hook before panics, too");
            }));
            let installed = start();
            let _ = thread::spawn(|| panic!("the first one")).join();
            println!("goes on");
            installed.ended();
        }
        "in message" => {
            let installed = start();
            let _ = thread::spawn(|| panic!("{Broken}")).join();
            println!("goes on");
            installed.ended();
        }
        "no unwind" => {
            extern "C" fn callback() {
                panic!("inside a callback of the system");
            }
            exit_before_abort();
            let installed = start();
            let _ = thread::spawn(|| callback()).join();
            println!("goes on");
            installed.ended();
        }
        "caught" => {
            let installed = start();
            assert!(catch_unwind(|| panic!("caught on the main thread")).is_err());
            println!("goes on");
            installed.ended();
        }
        "in log" => {
            init(Config::new(folder.join("logs").join("app.log"))).unwrap();
            let installed = start();
            info!(target: "allmedia_test", "before");
            let log = || info!(target: "allmedia_test", broken = %Broken, "never written");
            assert!(thread::spawn(log).join().is_err());
            info!(target: "allmedia_test", "after");
            installed.ended();
        }
        "exits" => {
            let _installed = start();
            process::exit(0);
        }
        "waits" => {
            let installed = start();
            println!("ready");
            io::stdout().flush().unwrap();
            // Until the other side is gone: nothing stays behind if a check
            // fails.
            let _ = io::stdin().read(&mut [0]);
            installed.ended();
        }
        "private" => {
            init(Config::new(folder.join("logs").join("app.log"))).unwrap();
            let file = env::home_dir().unwrap().join("Downloads").join("a.mp4");
            info!(target: "allmedia_test", ?file, "{PRIVATE}");
            for line in PRIVATE.lines() {
                info!(target: "allmedia_test", line, "sent");
            }
            let link = Url::parse(LINK).unwrap();
            info!(target: "allmedia_test", ?link, "{link:#?}");
            let _installed = start();
            let thread = thread::Builder::new().name(PRIVATE.to_owned());
            let text = format!(
                "{link:?}\n{link:#?}\n{PRIVATE}\ncan't open {}\n{file:?}",
                file.display()
            );
            let _ = thread.spawn(move || panic!("{text}")).unwrap().join();
            // Over many lines, with the value below the name.
            let sent = Sent {
                url: LINK,
                cookie: Some("sid=COOKIE"),
            };
            let run = move || panic!("unexpected answer to {sent:#?}");
            assert!(thread::spawn(run).join().is_err());
            // Where the header's name is a word of the message.
            let run = || assert_eq!(Some("sid=COOKIE"), None, "{LINK} wants no cookie");
            assert!(thread::spawn(run).join().is_err());
            // As most of them are: a value in its debug form.
            let download = || Err::<(), _>(Box::new((link, PRIVATE, file)));
            download().unwrap();
        }
        "many" => {
            let _installed = start();
            fail_downloads(0..20);
            // And at once.
            let failing = |n| thread::spawn(move || panic!("download {n} failed"));
            let threads: Vec<thread::JoinHandle<()>> = (20..40).map(failing).collect();
            for thread in threads {
                assert!(thread.join().is_err());
            }
            panic!("and then the app");
        }
        "late" => {
            extern "C" fn callback() {
                panic!("the reason");
            }
            exit_before_abort();
            let _installed = start();
            fail_downloads(0..5);
            let _ = thread::spawn(|| callback()).join();
            println!("goes on");
        }
        "late and replaced" => {
            struct MoreFail;
            impl Drop for MoreFail {
                fn drop(&mut self) {
                    fail_downloads(5..8);
                }
            }
            fn fail() {
                // Dropped between the panic and what ends the app.
                let _more = MoreFail;
                panic!("the reason");
            }
            extern "C" fn callback() {
                fail();
            }
            exit_before_abort();
            let _installed = start();
            fail_downloads(0..5);
            let _ = thread::spawn(|| callback()).join();
            println!("goes on");
        }
        "late in hook" => {
            panic::set_hook(Box::new(|info| {
                if info.to_string().contains("the reason") {
                    if !aborts() {
                        process::exit(NO_ABORT);
                    }
                    panic!("the hook before panics, too");
                }
            }));
            let _installed = start();
            fail_downloads(0..5);
            let _ = thread::spawn(|| panic!("the reason")).join();
            println!("goes on");
        }
        "many caught" => {
            let installed = start();
            fail_downloads(0..50);
            println!("goes on");
            installed.ended();
        }
        "deleted" => {
            let installed = start();
            fs::remove_dir_all(crashes(folder)).unwrap();
            let _ = thread::spawn(|| panic!("without a folder")).join();
            #[cfg(unix)]
            assert_eq!(mode(&crashes(folder)), 0o700);
            // The folder above is not ours to make.
            fs::remove_dir_all(folder).unwrap();
            let _ = thread::spawn(|| panic!("without the one above")).join();
            assert!(!folder.exists());
            fs::create_dir_all(crashes(folder)).unwrap();
            let _ = thread::spawn(|| panic!("with a folder again")).join();
            installed.ended();
        }
        other => unreachable!("{other}"),
    }
}

/// One after the other, each on a thread that is caught.
fn fail_downloads(numbers: Range<u32>) {
    for n in numbers {
        let run = move || panic!("download {n} failed");
        assert!(thread::spawn(run).join().is_err());
    }
}

/// Sets the hook that is called after ours. The standard library's last panic
/// is the one that says why it is about to abort.
fn exit_before_abort() {
    panic::set_hook(Box::new(|info| {
        if !aborts() && info.to_string().contains("cannot unwind") {
            process::exit(NO_ABORT);
        }
    }));
}

#[derive(Debug)]
#[expect(dead_code, reason = "only printed")]
struct Sent {
    url: &'static str,
    cookie: Option<&'static str>,
}

struct Broken;

impl Display for Broken {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("a value that cannot be written")
    }
}

fn crashes(folder: &Path) -> PathBuf {
    folder.join("crashes")
}

// ---- what is looked at from outside ------------------------------------------

/// The folder of one check, below `target/`. Deleted at the end.
struct App(PathBuf);

impl App {
    fn new(name: &str) -> Self {
        let folder = format!("allmedia-log-crash-{}-{name}", process::id());
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(folder);
        let _ = fs::remove_dir_all(&folder);
        let app = Self(folder);
        fs::create_dir_all(app.home()).unwrap();
        app
    }

    fn home(&self) -> PathBuf {
        self.0.join("home").join(USER)
    }

    fn crashes(&self) -> PathBuf {
        crashes(&self.0)
    }

    fn command(&self, role: &str) -> Command {
        self.prepare(Command::new(env::current_exe().unwrap()), role)
    }

    fn prepare(&self, mut command: Command, role: &str) -> Command {
        command
            .env(ROLE, role)
            .env(FOLDER, &self.0)
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env_remove("ALLMEDIA_LOG")
            .env_remove("RUST_BACKTRACE");
        command
    }

    fn run(&self, role: &str) -> Run {
        Run(self.command(role).output().unwrap())
    }

    /// In a process that can make files, and cannot write a byte to them. It
    /// can still say something, through a pipe.
    #[cfg(unix)]
    fn run_on_a_full_disk(&self, role: &str) -> Run {
        let mut shell = Command::new("/bin/sh");
        // The signal that comes with the limit would end the process; a full
        // disk sends none.
        shell
            .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\""])
            .arg(env::current_exe().unwrap());
        Run(self.prepare(shell, role).output().unwrap())
    }

    /// The start after a crash: what does it find?
    fn last_run(&self) -> String {
        let run = self.run("ends");
        assert!(run.0.status.success(), "{run}");
        let said = run.said();
        said.trim().strip_prefix("last run: ").unwrap().to_owned()
    }

    fn reports(&self) -> Vec<Report> {
        unseen(self.crashes())
    }

    fn only_report(&self) -> Report {
        let mut reports = self.reports();
        assert_eq!(reports.len(), 1, "{reports:?}");
        reports.remove(0)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Run(Output);

impl Run {
    fn said(&self) -> String {
        String::from_utf8(self.0.stdout.clone()).unwrap()
    }

    fn went_on(&self) -> bool {
        self.said().contains("goes on") && self.0.status.success()
    }

    /// Whether the process aborted, or got to where it would have.
    fn aborted(&self) -> bool {
        if !aborts() {
            return self.0.status.code() == Some(NO_ABORT);
        }
        #[cfg(unix)]
        {
            const SIGABRT: i32 = 6;
            std::os::unix::process::ExitStatusExt::signal(&self.0.status) == Some(SIGABRT)
        }
        #[cfg(not(unix))]
        !self.0.status.success()
    }
}

impl Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let errors = String::from_utf8_lossy(&self.0.stderr);
        write!(f, "{}\n{}\n{errors}", self.0.status, self.said())
    }
}

/// The body that GitHub's form gets.
fn issue(report: &Report) -> String {
    let link = report.issue_url("ama/app");
    assert!(link.len() <= 3500, "{}", link.len());
    let link = Url::parse(&link).unwrap();
    let body = link.query_pairs().find(|(name, _)| name == "body");
    body.unwrap().1.into_owned()
}

fn the_arguments_choose_checks() {
    let chosen = |args: &str| -> Vec<&str> {
        let asked = Asked::from(args.split_whitespace().map(str::to_owned));
        let names = ["one", "two", "two_more"].into_iter();
        names.filter(|name| asked.wants(name)).collect()
    };
    let all = ["one", "two", "two_more"];
    for args in [
        "",
        "--test-threads 1",
        "--test-threads=1 --nocapture",
        "--skip nothing",
        "--color always --format pretty -Z unstable-options",
        "--include-ignored",
    ] {
        assert_eq!(chosen(args), all, "{args}");
    }
    assert_eq!(chosen("--test-threads 1 two"), ["two", "two_more"]);
    assert_eq!(chosen("one more"), ["one", "two_more"]);
    assert_eq!(chosen("--exact two"), ["two"]);
    assert_eq!(chosen("two --skip more"), ["two"]);
    assert_eq!(chosen("--skip=two"), ["one"]);
    assert!(chosen("three").is_empty());
    assert!(chosen("--ignored").is_empty());
}

fn a_panic_on_the_main_thread() {
    let app = App::new("main");
    let run = app.run("main");
    assert_eq!(run.0.status.code(), Some(101), "{run}");
    let said = run.said();
    let line = said.lines().find_map(|l| l.strip_prefix("panics on line "));
    let line = line.unwrap();
    assert!(
        said.contains(&format!("the hook before: line {line}")),
        "{run}"
    );

    let mut report = app.only_report();
    assert!(report.ended_the_app());
    let text = report.text().to_owned();
    assert!(
        text.starts_with("Test App 1.2.3 crash report\n\nTime: 20"),
        "{text}"
    );
    for part in [
        &format!("\nSystem: {} {}\n", env::consts::OS, env::consts::ARCH),
        "\nEnded the app: yes\nThread: main\n",
        &format!("tests/crash.rs:{line}:").replace('/', std::path::MAIN_SEPARATOR_STR),
        "\nMessage: the answer is 41\nnot 42\n",
        "\nBacktrace, counted from allmedia_log::crash::on_panic:\n",
        "\nThe last lines of the log:\n",
        "Z INFO  allmedia_test the app has started\n",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let trace = text.split_once("on_panic:\n").unwrap().1;
    assert!(trace.lines().next().unwrap().contains("0x"), "{text}");
    if cfg!(debug_assertions) {
        assert!(trace.contains(" role"), "{text}");
        // The frames of the panic itself are left out.
        assert!(!trace.contains("rust_begin_unwind"), "{text}");
    }
    #[cfg(unix)]
    assert_eq!((mode(&app.crashes()), mode(report.path())), (0o700, 0o600));
    // The link has the start of the report, and its end.
    let body = issue(&report);
    let shown = body.strip_prefix("```text\n").unwrap();
    let shown = shown.split_once("\n```\n").unwrap().0;
    let cut = shown.split_once("(lines left out");
    let start = cut.map_or(shown, |(start, _)| start);
    assert!(text.starts_with(start), "{shown}\n---\n{text}");
    assert!(start.contains("not 42") && start.contains("0x"), "{shown}");
    assert!(shown.ends_with("the app has started"), "{shown}");

    // It is told once and offered once.
    assert_eq!(app.last_run(), "Panicked");
    assert_eq!(app.last_run(), "Clean");
    report.mark_seen().unwrap();
    assert!(app.reports().is_empty());
    assert!(report.path().exists());
}

fn a_panic_on_another_thread() {
    let app = App::new("thread");
    let run = app.run("thread");
    assert!(run.went_on(), "{run}");
    let report = app.only_report();
    assert!(!report.ended_the_app());
    let text = report.text();
    assert!(text.contains("\nThread: worker 1\n"), "{text}");
    assert!(text.contains("\nMessage: one download failed\n"), "{text}");
    // There was no log.
    assert!(!text.contains("of the log"), "{text}");
    assert_eq!(app.last_run(), "Clean");
}

fn a_panic_inside_the_hook() {
    let app = App::new("in-hook");
    let run = app.run("in hook");
    // Not caught this time: the standard library ends the process.
    assert!(run.aborted() && !run.went_on(), "{run}");
    let report = app.only_report();
    assert!(report.ended_the_app());
    let text = report.text();
    assert!(text.contains("\nMessage: the first one\n"), "{text}");
    assert!(text.contains("\nBacktrace"), "{text}");
    assert_eq!(app.last_run(), "Panicked");
}

fn a_panic_inside_a_panics_message() {
    let app = App::new("in-message");
    let run = app.run("in message");
    // The standard library calls no hook for either of the two.
    assert!(run.aborted() && !run.went_on(), "{run}");
    assert!(app.reports().is_empty());
    assert_eq!(app.last_run(), "Killed");
}

fn a_panic_that_cannot_unwind() {
    let app = App::new("no-unwind");
    let run = app.run("no unwind");
    assert!(run.aborted() && !run.went_on(), "{run}");
    // One report, with the reason, not with what came of it.
    let report = app.only_report();
    assert!(report.ended_the_app());
    let text = report.text();
    assert!(text.contains("inside a callback"), "{text}");
    assert_eq!(app.last_run(), "Panicked");
}

fn a_panic_that_is_caught() {
    let app = App::new("caught");
    let run = app.run("caught");
    assert!(run.went_on(), "{run}");
    let report = app.only_report();
    assert!(!report.ended_the_app(), "{}", report.text());
    assert_eq!(app.last_run(), "Clean");
}

fn a_panic_inside_the_log() {
    let app = App::new("in-log");
    let run = app.run("in log");
    assert!(run.0.status.success(), "{run}");
    let report = app.only_report();
    let text = report.text();
    assert!(text.contains("a value that cannot be written"), "{text}");
    assert!(text.ends_with(" INFO  allmedia_test before\n"), "{text}");
    let log = fs::read_to_string(app.0.join("logs").join("app.log")).unwrap();
    assert!(log.ends_with(" INFO  allmedia_test after\n"), "{log}");
}

fn ways_to_end_are_told_apart() {
    let app = App::new("ways");
    assert_eq!(app.last_run(), "Clean");
    assert_eq!(app.last_run(), "Clean");

    assert_eq!(app.run("main").0.status.code(), Some(101));
    assert_eq!(app.last_run(), "Panicked");

    let mut child = waiting(&app);
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    // The report of the crash before is still there, and is not taken for
    // this run's.
    assert_eq!(app.reports().len(), 1);
    assert_eq!(app.last_run(), "Killed");
    assert_eq!(app.last_run(), "Clean");

    // Nobody said that it ended.
    assert!(app.run("exits").0.status.success());
    assert_eq!(app.last_run(), "Killed");
    assert_eq!(app.reports().len(), 1);
}

fn two_processes_at_once() {
    let app = App::new("two");
    let mut first = waiting(&app);
    // One that is still running did not end badly.
    assert_eq!(app.last_run(), "Clean");
    let mut second = waiting(&app);
    second.kill().unwrap();
    second.wait().unwrap();
    assert_eq!(app.last_run(), "Killed");
    // The first one ends as it should.
    drop(first.stdin.take());
    assert!(first.wait().unwrap().success());
    assert_eq!(app.last_run(), "Clean");
    assert_eq!(fs::read_dir(app.crashes()).unwrap().count(), 0);
}

/// A process that has started and does not end by itself.
fn waiting(app: &App) -> process::Child {
    let mut child = app
        .command("waits")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let said = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(said.map_while(Result::ok).any(|line| line == "ready"));
    child
}

fn nothing_private_is_left() {
    let app = App::new("private");
    let run = app.run("private");
    assert_eq!(run.0.status.code(), Some(101), "{run}");
    let reports = app.reports();
    assert_eq!(reports.len(), 4);
    for report in &reports {
        let body = issue(report);
        for text in [report.text(), &body] {
            for secret in SECRETS {
                assert!(!text.contains(secret), "{secret}: {text}");
            }
            // What is left says what happened all the same.
            assert!(text.contains("https://media.test"), "{text}");
        }
        assert!(report.text().contains("last lines of the log"));
    }
    let [first, wrapped, compared, last] = [0, 1, 2, 3].map(|n| reports[n].text());
    assert!(first.contains("<link>\n<link>\n"), "{first}");
    assert!(first.contains("can't open ~"), "{first}");
    assert!(wrapped.contains("\n    cookie: …\n"), "{wrapped}");
    assert!(compared.contains(" wants no cookie\n  …\n"), "{compared}");
    assert!(last.contains("on an `Err` value: (<link>, "), "{last}");
}

fn many_panics_make_few_files() {
    let app = App::new("many");
    let run = app.run("many");
    assert_eq!(run.0.status.code(), Some(101), "{run}");
    let reports = app.reports();
    assert_eq!(reports.len(), 4);
    // The one that matters is not lost for those before it.
    let last = reports.last().unwrap();
    assert!(last.ended_the_app() && last.text().contains("and then the app"));
    assert!(!reports[..3].iter().any(Report::ended_the_app));
    for (n, report) in reports[..2].iter().enumerate() {
        let message = format!("\nMessage: download {n} failed\n");
        assert!(report.text().contains(&message), "{}", report.text());
    }

    for _ in 0..5 {
        app.run("many");
    }
    assert_eq!(app.last_run(), "Panicked");
    assert_eq!(app.reports().len(), 10);
}

fn a_crash_after_many_panics() {
    // Neither is on the main thread: each looks like the ones before it until
    // the process ends.
    for role in ["late", "late and replaced", "late in hook"] {
        let app = App::new("late");
        let run = app.run(role);
        assert!(run.aborted() && !run.went_on(), "{run}");
        let mut reports = app.reports();
        let last = reports.pop().unwrap();
        assert!(last.ended_the_app(), "{role}: {}", last.text());
        assert!(
            last.text().contains("\nMessage: the reason\n"),
            "{role}: {}",
            last.text()
        );
        // It is all there, also where it had to be written a second time.
        assert!(last.text().contains("\nBacktrace, "), "{role}: {last:?}");
        assert!((2..=3).contains(&reports.len()), "{role}: {reports:?}");
        assert!(!reports.iter().any(Report::ended_the_app));
        assert_eq!(app.last_run(), "Panicked", "{role}");
    }
}

#[cfg(unix)]
fn a_full_disk_leaves_no_files() {
    let app = App::new("full");
    let texts = || -> Vec<String> {
        let reports = app.reports().into_iter();
        reports.map(|r| r.text().to_owned()).collect()
    };
    for _ in 0..3 {
        assert!(app.run("thread").went_on());
    }
    let before = texts();
    assert_eq!(before.len(), 3);

    let run = app.run_on_a_full_disk("many caught");
    assert!(run.went_on(), "{run}");
    assert_eq!(fs::read_dir(app.crashes()).unwrap().count(), 3);
    // The one that ends the app has no more room than the others.
    let run = app.run_on_a_full_disk("main");
    assert_eq!(run.0.status.code(), Some(101), "{run}");
    assert_eq!(fs::read_dir(app.crashes()).unwrap().count(), 3);

    assert_eq!(app.last_run(), "Clean");
    assert_eq!(texts(), before);
    // There is room again.
    assert!(app.run("many caught").went_on());
    assert_eq!(texts().len(), 6);
}

fn a_folder_that_was_deleted() {
    let app = App::new("deleted");
    let run = app.run("deleted");
    assert!(run.0.status.success(), "{run}");
    let report = app.only_report();
    assert!(report.text().contains("with a folder again"));
}

/// Who may do what with a file or folder.
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn a_folder_that_cannot_be_made() {
    let app = App::new("blocked");
    // A file stands in its place.
    fs::write(app.crashes(), "").unwrap();
    assert!(app.run("thread").went_on());
    let run = app.run("main");
    assert_eq!(run.0.status.code(), Some(101), "{run}");
    assert!(run.said().contains("the hook before"), "{run}");
    assert!(app.reports().is_empty());
    assert_eq!(app.last_run(), "Clean");
}
