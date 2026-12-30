//! One report: its file, its text, and which ones the user has not seen.

use std::{
    env::consts::{ARCH, OS},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{About, link};
use crate::line::Utc;

/// Reports that are kept from one start of the app to the next.
const KEPT: usize = 10;

/// More than any report of ours has.
const MAX_SIZE: u64 = 128 * 1024;

/// The longest message in an issue's title, in characters.
const TITLE: usize = 80;

/// Ends the first line.
const FIRST_LINE: &str = " crash report";
const ENDED: &str = "\nEnded the app: ";
const MESSAGE: &str = "\nMessage: ";
/// Start the two parts behind the facts.
pub(super) const TRACE: &str = "\nBacktrace, counted from allmedia_log::crash::on_panic:\n";
pub(super) const LOG: &str = "\nThe last lines of the log:\n";

/// Both have the same length, so that one can be written over the other.
fn answer(ended: bool) -> &'static str {
    if ended { "yes" } else { "no " }
}

/// The start of a report: what is known without looking any further.
pub(super) struct Facts<'a> {
    pub(super) about: About,
    pub(super) time: SystemTime,
    pub(super) thread: &'a str,
    pub(super) place: &'a str,
    pub(super) message: &'a str,
}

impl Facts<'_> {
    /// The report says that the panic ended the app until [`set_ended`] says
    /// that it did not.
    pub(super) fn text(&self) -> String {
        format!(
            "{} {}{FIRST_LINE}\n\nTime: {}\nSystem: {OS} {ARCH}{ENDED}{}\nThread: {}\nPlace: {}{MESSAGE}{}\n",
            self.about.name,
            self.about.version,
            Utc(self.time),
            answer(true),
            self.thread,
            self.place,
            self.message,
        )
    }
}

/// Corrects whether the panic in this report ended the app.
pub(super) fn set_ended(path: &Path, ended: bool) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut text = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_SIZE)
        .read_to_end(&mut text)?;
    // The first one: a message further down may hold the same words.
    let found = text
        .windows(ENDED.len())
        .position(|w| w == ENDED.as_bytes())
        .ok_or(io::ErrorKind::InvalidData)?;
    file.seek(SeekFrom::Start((found + ENDED.len()) as u64))?;
    file.write_all(answer(ended).as_bytes())
}

/// The name of a report's file: `crash-<run>-<number>-new.txt`, and without
/// `-new` once the user has seen it. Names sort by age.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Name {
    /// Which run of the app wrote it.
    run: String,
    number: u32,
    new: bool,
}

impl Name {
    fn parse(name: &str) -> Option<Self> {
        let name = name.strip_prefix("crash-")?.strip_suffix(".txt")?;
        let seen = name.strip_suffix("-new");
        let (run, number) = seen.unwrap_or(name).rsplit_once('-')?;
        Some(Self {
            run: is_run(run).then(|| run.to_owned())?,
            number: number.parse().ok()?,
            new: seen.is_some(),
        })
    }

    fn file(&self) -> String {
        let new = if self.new { "-new" } else { "" };
        format!("crash-{}-{}{new}.txt", self.run, self.number)
    }
}

/// The name of one run of the app: when it started, and its process.
pub(super) fn run_name(start: SystemTime, process: u32) -> String {
    let time = Utc(start).to_string().replace(['-', ':', '.'], "");
    format!("{time}-{process}")
}

/// Whether [`run_name`] could have made it.
pub(super) fn is_run(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let parts = name
        .split_once('-')
        .and_then(|(time, process)| Some((time.strip_suffix('Z')?.split_once('T')?, process)));
    parts.is_some_and(|((day, time), process)| digits(day) && digits(time) && digits(process))
}

pub(super) fn path(folder: &Path, run: &str, number: u32) -> PathBuf {
    let name = Name {
        run: run.to_owned(),
        number,
        new: true,
    };
    folder.join(name.file())
}

/// The reports in the folder, the oldest first. Everything else in it is
/// passed over.
fn list(folder: &Path) -> Vec<Name> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut names: Vec<Name> = entries
        .filter_map(|entry| Name::parse(entry.file_name().to_str()?))
        .collect();
    names.sort();
    names
}

/// The reports that one run of the app wrote.
pub(super) fn of_run(folder: &Path, run: &str) -> Vec<Report> {
    let names = list(folder).into_iter().filter(|name| name.run == run);
    names
        .filter_map(|name| Report::read(folder, &name))
        .collect()
}

/// Removes the oldest reports, seen or not, but none of the runs in `crashed`:
/// nobody had a chance to see those yet, and if many threads failed at once,
/// one of the older ones has the reason.
///
/// Files that cannot be read as a report are counted by themselves, so that
/// they do not push out any that can. They may be reports, too: a second copy
/// of the app may be writing one right now.
pub(super) fn remove_old(folder: &Path, crashed: &[String]) {
    let names = list(folder).into_iter();
    let (reports, others): (Vec<Name>, Vec<Name>) =
        names.partition(|name| Report::read(folder, name).is_some());
    for names in [reports, others] {
        let old = names.len().saturating_sub(KEPT);
        let old = names[..old].iter();
        for name in old.filter(|name| !crashed.contains(&name.run)) {
            let _ = fs::remove_file(folder.join(name.file()));
        }
    }
}

/// The reports in the folder that have not been [marked](Report::mark_seen)
/// yet, the oldest first. Files that are damaged, or that are no reports, are
/// passed over.
///
/// Not every one is about a crash: see [`Report::ended_the_app`].
pub fn unseen(folder: impl AsRef<Path>) -> Vec<Report> {
    let folder = folder.as_ref();
    let new = list(folder).into_iter().filter(|name| name.new);
    new.filter_map(|name| Report::read(folder, &name)).collect()
}

/// A panic that was written down.
#[derive(Debug, Clone)]
pub struct Report {
    path: PathBuf,
    text: String,
    ended_the_app: bool,
}

impl Report {
    fn read(folder: &Path, name: &Name) -> Option<Self> {
        let path = folder.join(name.file());
        // Only a real file: opening a pipe would wait for its other end.
        let about = fs::symlink_metadata(&path).ok()?;
        if !about.is_file() || about.len() > MAX_SIZE {
            return None;
        }
        let mut text = Vec::new();
        let file = File::open(&path).ok()?;
        file.take(MAX_SIZE).read_to_end(&mut text).ok()?;
        // A full disk may have cut its end, in the middle of a character.
        Self::parse(path, String::from_utf8_lossy(&text).into_owned())
    }

    /// `None` if the text is no report of ours.
    pub(super) fn parse(path: PathBuf, text: String) -> Option<Self> {
        let after = |mark: &str| text.split_once(mark).map(|(_, after)| after);
        let is_ours = text.lines().next()?.ends_with(FIRST_LINE);
        let ended_the_app = match after(ENDED)?.lines().next()?.trim_end() {
            "yes" => true,
            "no" => false,
            _ => return None,
        };
        after(MESSAGE)?;
        is_ours.then_some(Self {
            path,
            text,
            ended_the_app,
        })
    }

    /// The report's file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All of the report, to be read by the user.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the panic ended the app. A panic of one download does not: it
    /// fails that download, and the app goes on.
    pub fn ended_the_app(&self) -> bool {
        self.ended_the_app
    }

    /// [`unseen`] does not give this report again. The file stays, under a
    /// name without `-new`.
    pub fn mark_seen(&mut self) -> io::Result<()> {
        let Some(seen) = self.seen_path() else {
            return Ok(());
        };
        match fs::rename(&self.path, &seen) {
            // Deleted since: it cannot come again either.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            renamed => renamed?,
        }
        self.path = seen;
        Ok(())
    }

    /// The report's file once it has been seen. `None` if that is now.
    fn seen_path(&self) -> Option<PathBuf> {
        let name = Name::parse(self.path.file_name()?.to_str()?)?;
        let seen = Name { new: false, ..name };
        name.new.then(|| self.path.with_file_name(seen.file()))
    }

    /// The link to a new issue on GitHub with this report filled in. Nothing
    /// is opened or sent: the user reads it there, and posts it or does not.
    ///
    /// `repository` is `owner/name`, or its address as `Cargo.toml` has it. The
    /// link has at most 3500 characters, on Windows 2000. Of a report that is
    /// too long for that, the middle of the backtrace is left out, and older
    /// lines of the log. The text says so and asks for the file.
    pub fn issue_url(&self, repository: &str) -> String {
        self.issue_url_as_shown(repository, &self.text)
    }

    /// The same with the text the user was shown, where an app has changed it
    /// for that: it may write a character that nobody sees by its number. So
    /// what is posted is what was read.
    pub fn issue_url_as_shown(&self, repository: &str, shown: &str) -> String {
        // By then it has been seen.
        let path = self.seen_path();
        let file = path.as_deref().unwrap_or(&self.path).file_name();
        let file = file.unwrap_or_default().to_string_lossy();
        let what = if self.ended_the_app { "Crash" } else { "Panic" };
        let title = format!("{what}: {}", title(shown));
        link::new_issue(repository, &title, shown, &file, link::MAX_LINK)
    }
}

/// The first line of a report's message, cut to a title's length.
fn title(report: &str) -> String {
    let message = report.split_once(MESSAGE).map_or("", |(_, m)| m);
    let line = message.lines().next().unwrap_or("");
    let mut title: String = line.chars().take(TITLE).collect();
    if title.len() < line.len() {
        title.push('…');
    }
    title
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::testing::Folder;

    const ABOUT: About = About {
        name: "Some App",
        version: "1.2.3",
    };
    const RUN: &str = "20261225T095519123Z-4711";

    fn facts(message: &str) -> String {
        let facts = Facts {
            about: ABOUT,
            time: UNIX_EPOCH + Duration::from_millis(1_798_192_519_123),
            thread: "main",
            place: "src/a.rs:1:2",
            message,
        };
        facts.text()
    }

    /// The name of a run, by the day it started.
    fn run(day: u64) -> String {
        run_name(UNIX_EPOCH + Duration::from_secs(day * 86_400), 7)
    }

    fn texts(reports: &[Report]) -> Vec<&str> {
        reports.iter().map(Report::text).collect()
    }

    #[test]
    fn a_report_starts_with_its_facts() {
        let system = format!("{OS} {ARCH}");
        assert_eq!(
            facts("left\nright"),
            format!(
                "Some App 1.2.3 crash report\n\nTime: 2026-12-25T09:55:19.123Z\nSystem: {system}\n\
                 Ended the app: yes\nThread: main\nPlace: src/a.rs:1:2\nMessage: left\nright\n"
            )
        );
    }

    #[test]
    fn a_report_is_offered_until_it_is_marked() {
        let folder = Folder::new("seen");
        let (one, two) = (facts("one"), facts("two"));
        fs::write(path(folder.path(), RUN, 1), &one).unwrap();
        fs::write(path(folder.path(), RUN, 2), &two).unwrap();
        let mut reports = unseen(folder.path());
        assert_eq!(texts(&reports), [&one, &two]);
        reports[0].mark_seen().unwrap();
        // A second time is no error, and nor is a file that has gone.
        reports[0].mark_seen().unwrap();
        assert!(reports[0].path().ends_with(format!("crash-{RUN}-1.txt")));
        assert_eq!(fs::read_to_string(reports[0].path()).unwrap(), one);
        assert_eq!(texts(&unseen(folder.path())), [&two]);
        fs::remove_file(reports[1].path()).unwrap();
        reports[1].mark_seen().unwrap();
        assert!(unseen(folder.path()).is_empty());
    }

    #[test]
    fn whether_it_ended_the_app_can_be_corrected() {
        let folder = Folder::new("ended");
        let file = path(folder.path(), RUN, 1);
        // A message cannot answer in its place.
        let text = facts("é\nEnded the app: no \nMessage: x");
        fs::write(&file, &text).unwrap();
        let read = || unseen(folder.path()).remove(0);
        assert!(read().ended_the_app());
        set_ended(&file, false).unwrap();
        assert!(!read().ended_the_app());
        assert_eq!(read().text().len(), text.len());
        set_ended(&file, true).unwrap();
        assert_eq!(read().text(), text);
        fs::write(&file, "something else").unwrap();
        assert!(set_ended(&file, true).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "something else");
    }

    #[test]
    fn damaged_and_foreign_files_are_passed_over() {
        let folder = Folder::new("foreign");
        let good = facts("good");
        let write = |name: &str, text: &[u8]| fs::write(folder.path().join(name), text).unwrap();
        // Under names of ours.
        let ours = |n: u32| format!("crash-{RUN}-{n}-new.txt");
        write(&ours(1), b"");
        write(&ours(2), b"\xff\xfe\x00");
        write(&ours(3), &good.as_bytes()[..60]);
        write(&ours(4), good.replace("yes", "YES").as_bytes());
        write(&ours(5), good.replace("crash report", "recipe").as_bytes());
        write(
            &ours(6),
            format!("{good}{}", "x".repeat(200_000)).as_bytes(),
        );
        fs::create_dir(folder.path().join(ours(7))).unwrap();
        write(&ours(8), good.as_bytes());
        // A report under other names.
        for name in [
            "notes.txt",
            "crash.txt",
            "crash--1-new.txt",
            "crash-new.txt",
            "crash-2026-1-new.txt",
            &format!("crash-{RUN}-x-new.txt"),
            &format!("crash-{RUN}-1-new.txt.bak"),
            &format!("crash-{RUN}-99999999999-new.txt"),
        ] {
            write(name, good.as_bytes());
        }
        #[cfg(unix)]
        {
            use std::os::unix::{ffi::OsStrExt, fs::symlink};
            symlink(folder.path().join(ours(8)), folder.path().join(ours(9))).unwrap();
            // Not every system has a file with such a name.
            let _ = fs::write(folder.path().join(std::ffi::OsStr::from_bytes(b"\xff")), "");
        }
        assert_eq!(texts(&unseen(folder.path())), [&good]);
        assert!(unseen(folder.path().join("not there")).is_empty());
        assert!(unseen(folder.path().join("notes.txt")).is_empty());
    }

    #[test]
    fn the_oldest_reports_are_removed() {
        let folder = Folder::new("old");
        let other = folder.path().join("notes.txt");
        fs::write(&other, "").unwrap();
        for n in 0..15 {
            let new = path(folder.path(), &run(n), 1);
            // Seen or not makes no difference.
            let seen = new.with_file_name(format!("crash-{}-1.txt", run(n)));
            fs::write(if n % 2 == 0 { new } else { seen }, facts("x")).unwrap();
        }
        remove_old(folder.path(), &[]);
        let left = list(folder.path());
        assert_eq!(
            left.iter().map(|name| name.run.clone()).collect::<Vec<_>>(),
            (5..15).map(run).collect::<Vec<_>>()
        );
        assert!(other.exists());
    }

    #[test]
    fn a_run_that_crashed_keeps_all_of_its_reports() {
        let folder = Folder::new("crashed");
        // Two of the runs panicked on many threads at once.
        for (n, reports) in [(0, 1), (1, 20), (2, 20), (3, 1)] {
            for number in 1..=reports {
                fs::write(path(folder.path(), &run(n), number), facts("x")).unwrap();
            }
        }
        let left = || -> Vec<usize> {
            let of_run = |n| of_run(folder.path(), &run(n)).len();
            (0..4).map(of_run).collect()
        };
        remove_old(folder.path(), &[run(1)]);
        assert_eq!(left(), [0, 20, 9, 1]);
        // At the start after that it is a run like the others.
        remove_old(folder.path(), &[]);
        assert_eq!(left(), [0, 0, 9, 1]);
    }

    #[test]
    fn files_that_cannot_be_read_cost_no_report() {
        let folder = Folder::new("litter");
        for n in 0..3 {
            fs::write(path(folder.path(), &run(n), 1), facts("good")).unwrap();
        }
        // Newer, and more than are kept.
        for n in 3..60 {
            fs::write(path(folder.path(), &run(n), 1), "").unwrap();
        }
        remove_old(folder.path(), &[]);
        assert_eq!(texts(&unseen(folder.path())), [&facts("good"); 3]);
        // A second copy of the app may be about to write into the newest.
        assert_eq!(list(folder.path()).len(), 3 + KEPT);
        assert!(path(folder.path(), &run(59), 1).exists());
    }

    /// Of a report that did not get all of its room on the disk.
    #[test]
    fn an_end_that_is_cut_inside_a_character_costs_no_report() {
        let folder = Folder::new("torn-report");
        let text = format!("{}\nThe last lines of the log:\né", facts("x"));
        let torn = &text.as_bytes()[..text.len() - 1];
        fs::write(path(folder.path(), RUN, 1), torn).unwrap();
        let read = unseen(folder.path()).remove(0);
        assert!(read.text().starts_with(&facts("x")), "{}", read.text());
    }

    #[test]
    fn the_issue_has_a_short_title_and_names_the_file() {
        let folder = Folder::new("issue");
        let file = path(folder.path(), RUN, 1);
        let read = |message: &str| {
            let text = format!("{}{TRACE}{}", facts(message), "1: a\n".repeat(2000));
            fs::write(&file, text).unwrap();
            let link = unseen(folder.path())[0].issue_url("ama/app");
            assert!(link.len() <= link::MAX_LINK);
            let link = url::Url::parse(&link).unwrap();
            let pairs: Vec<_> = link.query_pairs().into_owned().collect();
            (pairs[0].1.clone(), pairs[1].1.clone())
        };
        let (title, body) = read("one\ntwo");
        assert_eq!(title, "Crash: one");
        assert!(
            body.starts_with("```text\nSome App 1.2.3 crash report\n"),
            "{body}"
        );
        // The name it has after it was seen.
        assert!(
            body.contains(&format!("the file crash-{RUN}-1.txt,")),
            "{body}"
        );
        let (title, _) = read(&"é".repeat(100));
        assert_eq!(title, format!("Crash: {}…", "é".repeat(TITLE)));
    }

    #[test]
    fn the_issue_can_have_the_text_that_was_shown() {
        let folder = Folder::new("issue-shown");
        fs::write(path(folder.path(), RUN, 1), facts("a\u{ad}b")).unwrap();
        let report = unseen(folder.path()).remove(0);
        let shown = report.text().replace('\u{ad}', "(ad)");
        let link = report.issue_url_as_shown("ama/app", &shown);
        let link = url::Url::parse(&link).unwrap();
        let pairs: Vec<_> = link.query_pairs().into_owned().collect();
        assert_eq!(pairs[0].1, "Crash: a(ad)b");
        assert_eq!(pairs[1].1, format!("```text\n{}\n```\n", shown.trim_end()));
    }

    #[test]
    fn no_report_makes_an_issue_link_too_long() {
        // The longest name that GitHub gives.
        let repository = format!("{}/{}", "a".repeat(39), "b".repeat(100));
        let repository = format!("https://github.com/{repository}");
        for part in ["`", "%", "\n", "é", "日本 ", "🎬", "\u{202e}", "x"] {
            for bytes in [100, 300, 1024, 20_000] {
                let text = part.repeat(bytes / part.len());
                for rest in [
                    String::new(),
                    format!("{TRACE}{text}"),
                    format!("{TRACE}{}{LOG}{text}", "1: +0x1f a::b\n".repeat(500)),
                ] {
                    let text = format!("{}{rest}", facts(&text));
                    let name = format!("crash-{RUN}-4294967295-new.txt");
                    let report = Report::parse(PathBuf::from(name), text).unwrap();
                    let link = report.issue_url(&repository);
                    assert!(link.len() <= link::MAX_LINK, "{}: {part}", link.len());
                    url::Url::parse(&link).unwrap();
                }
            }
        }
    }
}
