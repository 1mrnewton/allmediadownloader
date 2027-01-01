//! Reports of crashes, kept on this computer. Nothing here sends anything.
//!
//! [`install`] puts a hook behind every panic. The hook writes a report into
//! a folder and then calls the hook that was there before. The next start
//! finds the reports with [`unseen`], and [`Installed::last_run`] says how the
//! run before it ended, also when it had no chance to write anything.
//!
//! # Which panics end the app
//!
//! The core catches the panic of a download and goes on, so a report says
//! whether its panic ended the app ([`Report::ended_the_app`]):
//!
//! - yes, if it was on the thread that called [`install`]: nobody catches it
//!   there, so call it on the main thread;
//! - yes, if it could not unwind, as in a callback of the system (with one
//!   exception, see [`LastRun::Killed`]), or if something panicked while the
//!   panic was dealt with. Both end the process on any thread;
//! - no, on every other thread;
//! - no, if the app then ended as it should ([`Installed::ended`]): somebody
//!   did catch it.

mod link;
mod marker;
mod privacy;
mod report;
mod trace;

use std::{
    backtrace::Backtrace,
    cell::Cell,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    panic::{self, PanicHookInfo},
    path::{self, Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, ThreadId},
    time::SystemTime,
};

pub use report::{Report, unseen};

use allmedia_files::private::{for_owner_only, make_chosen_folder, make_one_folder};

use crate::{
    file::newest_lines,
    line::{cut, one_line},
};
use marker::Marker;
use privacy::{Home, clean};
use report::Facts;

/// One run keeps at most this many reports of panics that end the app, and as
/// many of others: the first ones, which say most, and the newest. Whether a
/// panic is caught is known only after its report was written, so a crash
/// would go unreported if downloads that failed before it had used them up.
const PER_RUN: u32 = 3;

/// How much a report has of each, in bytes and lines.
const MAX_NAME: usize = 200;
const MAX_MESSAGE: usize = 1024;
const MAX_TRACE: usize = 32 * 1024;
const MAX_LOG: u64 = 16 * 1024;
const MAX_LOG_LINE: usize = 300;
const LOG_LINES: usize = 40;

/// The app a report is about.
#[derive(Debug, Clone, Copy)]
pub struct About {
    pub name: &'static str,
    pub version: &'static str,
}

/// How the run of the app before this one ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LastRun {
    /// As it should, or there was none.
    Clean,
    /// Without a word: it was killed, it used memory that is not its own, or
    /// the power went. There is no report to show.
    ///
    /// Three rare panics look the same. One in the middle of putting a panic's
    /// message together ends the process before any hook is called. The others
    /// have a report, which says that the app went on: one in the destructor
    /// of a thread-local value, and one in a callback of the system on a
    /// thread other than the main one, if the callback itself has a value to
    /// drop. Rust ends the process without a second panic there.
    Killed,
    /// With a panic. [`unseen`] has its report.
    ///
    /// In one rare case it is the report of another panic. No hook is called
    /// for one that [`panic::resume_unwind`] passes on. If that reaches a
    /// callback of the system, on a thread that caught a panic of its own
    /// before, the older one is taken for the reason: message, time and
    /// backtrace are those of the older one.
    Panicked,
}

/// What [`install`] leaves with the app.
#[derive(Debug)]
#[must_use = "a run that does not say that it ended counts as killed"]
pub struct Installed {
    run: Arc<Run>,
    last_run: LastRun,
}

impl Installed {
    pub fn last_run(&self) -> LastRun {
        self.last_run
    }

    /// Says that the app ends as it should. Call it last on every way out;
    /// dropping this value does nothing, because on some systems `main` never
    /// returns.
    pub fn ended(&self) {
        // On the way out of a panic is no way out.
        if thread::panicking() {
            return;
        }
        let run = &self.run;
        if run.fatal.count.load(Ordering::Relaxed) > 0 {
            for report in report::of_run(&run.folder, &run.name) {
                let _ = report::set_ended(report.path(), false);
            }
        }
        if let Some(marker) = &run.marker {
            marker.remove();
        }
    }
}

/// This run of the app, as the hook knows it. All of it is looked up before
/// there is a panic, so that the hook waits for no lock of ours. The standard
/// library has one for backtraces, which no panic comes from under.
#[derive(Debug)]
struct Run {
    folder: PathBuf,
    about: About,
    name: String,
    /// The thread nobody catches a panic on.
    main: ThreadId,
    home: Home,
    /// `None` if it could not be made.
    marker: Option<Marker>,
    /// The number of the next report.
    number: AtomicU32,
    fatal: Kind,
    caught: Kind,
}

/// The reports of one kind that this run wrote.
#[derive(Debug, Default)]
struct Kind {
    count: AtomicU32,
    /// The number of the report that the next one replaces, or 0.
    newest: AtomicU32,
}

/// The report on a panic.
#[derive(Debug, Clone, Copy)]
struct Written {
    number: u32,
    /// Whether the panic ends the app, as far as can be told at once.
    fatal: bool,
    /// Whether the next report of its kind replaces it.
    replaceable: bool,
}

/// The last panic of a thread. All of its report is kept: if it turns out to
/// end the app, other threads may have replaced the file by then.
struct Last {
    /// `None` if it could not be written.
    report: Option<Written>,
    start: String,
    rest: String,
}

thread_local! {
    static LAST: Cell<Option<Last>> = const { Cell::new(None) };
}

impl Run {
    fn path(&self, number: u32) -> PathBuf {
        report::path(&self.folder, &self.name, number)
    }

    /// Makes the file of a report and writes the start of it.
    fn make_file(&self, number: u32, start: &str) -> io::Result<File> {
        let path = self.path(number);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let options = for_owner_only(&mut options);
        let mut file = options.open(&path).or_else(|e| {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
            // Somebody cleaned up while the app was running. Only this folder
            // is ours to make: the one it is in may be on a disk that was
            // taken out. Another thread may have made it a moment ago.
            let _ = make_one_folder(&self.folder);
            options.open(&path)
        })?;
        if let Err(e) = file.write_all(start.as_bytes()) {
            // A full disk mostly, which still has room for a name. Without
            // its start the file is no report, and would only be in the way.
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(file)
    }

    fn kind(&self, fatal: bool) -> &Kind {
        if fatal { &self.fatal } else { &self.caught }
    }

    /// Every hook is done with the panic of this report. Not before that is
    /// it known that the app goes on: a panic in a hook ends the process.
    fn settle(&self, report: Written) {
        if !report.fatal {
            let _ = report::set_ended(&self.path(report.number), false);
        }
        if report.replaceable {
            let newest = &self.kind(report.fatal).newest;
            let number = newest.swap(report.number, Ordering::Relaxed);
            if number > 0 {
                let _ = fs::remove_file(self.path(number));
            }
        }
    }

    /// The app ends with this panic after all. If its report is gone, it is
    /// written once more.
    fn ends_with(&self, last: &Last) {
        let is_there = last.report.is_some_and(|report| {
            // Another thread may panic right now. It must not replace this one.
            let newest = &self.kind(report.fatal).newest;
            let relaxed = Ordering::Relaxed;
            let kept = !report.replaceable
                || newest
                    .compare_exchange(report.number, 0, relaxed, relaxed)
                    .is_ok();
            kept && report::set_ended(&self.path(report.number), true).is_ok()
        });
        if !is_there {
            let number = self.number.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut file) = self.make_file(number, &last.start) {
                let _ = file.write_all(last.rest.as_bytes());
            }
        }
    }
}

/// Writes a report into `folder` whenever something panics from now on, and
/// looks at how the last run ended.
///
/// Call it once, early, on the main thread, and [`Installed::ended`] on every
/// way out. The folder belongs to one app and is made if it is missing.
/// Without it (a disk that cannot be written to) the app runs as it would
/// without this. A hook that was set before is called after ours.
pub fn install(folder: impl Into<PathBuf>, about: About) -> Installed {
    let folder = folder.into();
    // The app may change its current folder.
    let folder = path::absolute(&folder).unwrap_or(folder);
    let _ = make_chosen_folder(&folder);
    let crashed = marker::left_behind(&folder);
    let last_run = last_run(&folder, &crashed);
    report::remove_old(&folder, &crashed);

    let name = report::run_name(SystemTime::now(), process::id());
    let run = Arc::new(Run {
        about,
        main: thread::current().id(),
        home: Home::detect(),
        marker: Marker::make(&folder, &name),
        name,
        folder,
        number: AtomicU32::new(1),
        fatal: Kind::default(),
        caught: Kind::default(),
    });
    let before = panic::take_hook();
    // The hook keeps the marker, too, for as long as the process runs.
    let ours = run.clone();
    panic::set_hook(Box::new(move |info| {
        let report = on_panic(&ours, info);
        before(info);
        if let Some(report) = report {
            ours.settle(report);
        }
    }));
    Installed { run, last_run }
}

/// How the last run ended, given the runs that did not end as they should.
fn last_run(folder: &Path, runs: &[String]) -> LastRun {
    let how = |run: &String| {
        let reports = report::of_run(folder, run);
        if reports.iter().any(Report::ended_the_app) {
            LastRun::Panicked
        } else {
            LastRun::Killed
        }
    };
    runs.iter().map(how).max().unwrap_or(LastRun::Clean)
}

/// Writes the report of a panic. It must not panic itself: that would end the
/// process, and with it the app that would have gone on.
///
/// The addresses in a backtrace are counted from here, so it is a function of
/// its own in every build.
#[inline(never)]
fn on_panic(run: &Run, info: &PanicHookInfo<'_>) -> Option<Written> {
    let message = message(info);
    let last = LAST.try_with(Cell::take).unwrap_or(None);
    if let Some(last) = last
        && is_aftermath(message)
    {
        // The panic of a moment ago reached a place it cannot pass. Its own
        // report has the reason.
        run.ends_with(&last);
        return None;
    }
    let fatal = cfg!(panic = "abort")
        || thread::current().id() == run.main
        || is_aftermath(message)
        || message.starts_with(UNSAFE);
    let number = run.number.fetch_add(1, Ordering::Relaxed);
    // First what is known. If the process does not survive what follows, this
    // much is there.
    let start = start_of_report(run, info, message);
    let mut rest = String::new();
    let report = run.make_file(number, &start).ok().map(|mut file| {
        rest = rest_of_report(run);
        // A report without its end is still a report.
        let _ = file.write_all(rest.as_bytes());
        // Only one that is there counts.
        let count = run.kind(fatal).count.fetch_add(1, Ordering::Relaxed);
        Written {
            number,
            fatal,
            replaceable: count >= PER_RUN - 1,
        }
    });
    let last = Last {
        report,
        start,
        rest,
    };
    let _ = LAST.try_with(|kept| kept.set(Some(last)));
    report
}

fn message<'a>(info: &'a PanicHookInfo<'_>) -> &'a str {
    let payload = info.payload();
    let fixed = payload.downcast_ref::<&'static str>().copied();
    fixed
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(a value that is no text)")
}

/// The start of what the standard library says when an undefined operation
/// was about to run. It does not unwind.
const UNSAFE: &str = "unsafe precondition(s) violated";

/// Whether this is the standard library's second panic, which it raises when
/// a first one cannot go on, right before it ends the process. There is no
/// other way to tell in stable Rust.
fn is_aftermath(message: &str) -> bool {
    [
        "panic in a function that cannot unwind",
        "panic in a destructor during cleanup",
    ]
    .contains(&message)
}

/// What is known without looking any further.
fn start_of_report(run: &Run, info: &PanicHookInfo<'_>, message: &str) -> String {
    let thread = thread::current();
    let mut name = one_line(&clean(thread.name().unwrap_or("unnamed"), &run.home));
    cut(&mut name, MAX_NAME);
    let place = info.location().map(ToString::to_string);
    let place = one_line(&run.home.hide(&place.unwrap_or_default()));
    let mut message = clean(&start_of(message, 8 * MAX_MESSAGE), &run.home);
    cut(&mut message, MAX_MESSAGE);
    let facts = Facts {
        about: run.about,
        time: SystemTime::now(),
        thread: &name,
        place: &place,
        message: &message,
    };
    facts.text()
}

/// The backtrace, and the last lines of the log.
fn rest_of_report(run: &Run) -> String {
    let origin = on_panic as fn(&Run, &PanicHookInfo<'_>) -> Option<Written>;
    let trace = format!("{:#}", Backtrace::force_capture());
    let trace = run.home.hide(&trace::compact(&trace, origin as usize));
    let mut rest = format!("{}{trace}", report::TRACE);
    if rest.len() > MAX_TRACE {
        cut(&mut rest, MAX_TRACE);
        rest.push('\n');
    }
    if let Some(log) = crate::FILE.get() {
        rest.push_str(report::LOG);
        rest.push_str(&end_of_log(log, &run.home));
    }
    rest
}

/// The start of a text that may be endless. The last word is left out if the
/// cut went through it: half a link is not known for one.
fn start_of(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut start = text.to_owned();
    cut(&mut start, max);
    start.truncate(start.rfind(char::is_whitespace).unwrap_or(0));
    start.push('…');
    start
}

fn end_of_log(log: &Path, home: &Home) -> String {
    let text = newest_lines(log, MAX_LOG);
    let lines: Vec<&str> = text.lines().collect();
    let last = &lines[lines.len().saturating_sub(LOG_LINES)..];
    let line = |line: &&str| {
        let mut line = clean(line, home);
        cut(&mut line, MAX_LOG_LINE);
        line.push('\n');
        line
    };
    last.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_between_two_words() {
        assert_eq!(start_of("short", 5), "short");
        assert_eq!(start_of("see https://user:pass@a.test/", 20), "see…");
        assert_eq!(start_of("oneendlessword", 5), "…");
        assert_eq!(start_of("é é é", 6), "é é…");
    }
}
