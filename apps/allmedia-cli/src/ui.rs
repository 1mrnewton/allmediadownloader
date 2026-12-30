//! What the user reads while a command runs.

use std::{
    fmt::Display,
    io::{IsTerminal, Write},
    time::Duration,
};

use allmedia_core::{JobProgress, JobState, JobView, LeftOut, LeftOutReason};

use crate::{log::bare_links, torrent};

/// `1536` → `1.50 KB`. Written as in the window of the app: units of 1024,
/// whole numbers under 1 KB and three significant digits from there up.
pub(crate) fn bytes(n: u64) -> String {
    rounded(n, f64::round)
}

/// The same for what has to be there, never less than `n`: whoever frees as
/// much as this says has done enough.
pub(crate) fn at_least(n: u64) -> String {
    rounded(n, f64::ceil)
}

/// The same for what there is, never more than `n`.
pub(crate) fn at_most(n: u64) -> String {
    rounded(n, f64::floor)
}

fn rounded(n: u64, round: fn(f64) -> f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    // What would be written as "1024" belongs to the next unit.
    while unit < UNITS.len() - 1 && round(value) >= 1024.0 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = match unit {
        0 => 0,
        // What would be written as "10.00" is "10.0".
        _ if round(value * 100.0) < 1000.0 => 2,
        _ if round(value * 10.0) < 1000.0 => 1,
        _ => 0,
    };
    let scale = [1.0, 10.0, 100.0][decimals];
    let value = round(value * scale) / scale;
    format!("{value:.decimals$} {}", UNITS[unit])
}

/// How large a download is or will be, as far as anybody knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    Unknown,
    /// Worked out, and not known: that of a stream until all of it is there.
    About(u64),
    Exact(u64),
}

impl Size {
    /// The size of `job`, which is not running, or at its start. What is made
    /// of parts has no size then but the one that the page says.
    pub(crate) fn of(job: &JobView) -> Self {
        let is_guess = job.details.total_is_estimate && job.state != JobState::Completed;
        match (job.total, job.details.expected_size) {
            (None, Some(size)) => Self::new(Some(size.bytes), size.is_estimate),
            (total, _) => Self::new(total, is_guess),
        }
    }

    /// There are ranges for what there is of a file, and none for a stream.
    fn of_running(p: &JobProgress) -> Self {
        // Before the server has answered, a file has none either.
        let has_begun = p.downloaded > 0 || p.connections > 0;
        let has_all = p.total == Some(p.downloaded);
        Self::new(p.total, has_begun && p.ranges.is_none() && !has_all)
    }

    fn new(size: Option<u64>, is_guess: bool) -> Self {
        match size {
            None => Self::Unknown,
            Some(size) if is_guess => Self::About(size),
            Some(size) => Self::Exact(size),
        }
    }
}

impl Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => f.write_str("size unknown"),
            Self::About(size) => write!(f, "about {}", bytes(*size)),
            Self::Exact(size) => f.write_str(&bytes(*size)),
        }
    }
}

/// Says that something is missing from a list or a page, and why. `None`:
/// nothing is.
pub(crate) fn left_out(items: &[LeftOut]) -> Option<String> {
    let is_protected = |item: &&LeftOut| item.reason == LeftOutReason::Protected;
    let (protected, closed): (Vec<_>, Vec<_>) = items.iter().partition(is_protected);
    let mut parts = Vec::new();
    match protected.len() {
        0 => {}
        1 => parts.push("1 video is DRM-protected and can't be downloaded".to_owned()),
        n => parts.push(format!(
            "{n} videos are DRM-protected and can't be downloaded"
        )),
    }
    match closed.as_slice() {
        [] => {}
        // The site has a say in it.
        [one] => parts.push(format!(
            "1 video couldn't be opened: {}",
            one_line(&bare_links(&one.message))
        )),
        more => parts.push(format!("{} videos couldn't be opened", more.len())),
    }
    (!parts.is_empty()).then(|| parts.join(", and "))
}

/// `75` → `1:15`, `3725` → `1:02:05`.
pub(crate) fn duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Text from a site on one line, without the control characters that could
/// drive the terminal, and without what turns the order of letters around: a
/// title could make the rest of its line read backwards.
pub(crate) fn one_line(text: &str) -> String {
    text.replace(sets_direction, "")
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Words that may hold some of a site's, without the characters that
/// [`one_line`] leaves out. The rest stays as it is: a path can have two
/// spaces in a row.
pub(crate) fn printable(text: &str) -> String {
    text.replace(
        |c: char| sets_direction(c) || (c.is_control() && c != '\n'),
        "",
    )
}

/// The invisible characters that change the direction of the text around them:
/// marks, embeddings, overrides and isolates. The same ones never get into
/// the name of a file (`allmedia-engine`).
fn sets_direction(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// The core's words for a failure as a sentence: they start with a small
/// letter and have no full stop.
pub(crate) fn sentence(words: &str) -> String {
    match sentence_start(&one_line(words)) {
        words if words.is_empty() => words,
        words => words + ".",
    }
}

/// The words with a capital letter in front.
pub(crate) fn sentence_start(words: &str) -> String {
    let mut letters = words.chars();
    match letters.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), letters.as_str()),
        None => String::new(),
    }
}

/// How long something has taken, without more digits than anybody needs.
pub(crate) fn waited(time: Duration) -> String {
    match time.as_secs() {
        secs @ ..120 => format!("{secs} s"),
        secs => format!("{} min", secs / 60),
    }
}

/// `1.00 MB of 4.00 MB`, or only the first when the total is unknown.
pub(crate) fn of_total(done: u64, total: Size) -> String {
    match total {
        Size::Unknown => bytes(done),
        total => format!("{} of {total}", bytes(done)),
    }
}

/// How far a download is, on one line. The connections of a torrent are to
/// others who have it.
pub(crate) fn status(p: &JobProgress, is_torrent: bool) -> String {
    let eta = p
        .eta_secs
        .map_or(String::new(), |s| format!("  ETA {}", duration(s)));
    let from = match is_torrent {
        true => torrent::peers(p.connections),
        false => format!("{} conn", p.connections),
    };
    let amount = amount(p, is_torrent);
    format!("{amount}  {}/s  {from}{eta}", bytes(p.speed))
}

/// The part of [`status`] that is true also when nothing moves.
pub(crate) fn amount(p: &JobProgress, is_torrent: bool) -> String {
    let percent = match p.total {
        None => "   ?  ".to_owned(),
        Some(0) => "100.0%".to_owned(),
        Some(t) => format!("{:5.1}%", (p.downloaded as f64 / t as f64).min(1.0) * 100.0),
    };
    let size = match is_torrent {
        // It has no ranges either, and its size is known all the same.
        true => Size::new(p.total, false),
        false => Size::of_running(p),
    };
    match size {
        Size::Unknown => format!("{percent}  {}", bytes(p.downloaded)),
        total => format!("{percent}  {} / {total}", bytes(p.downloaded)),
    }
}

/// Standard error as the user sees it: messages, and below them at most one
/// line that changes.
///
/// On a terminal that line is redrawn in place. Elsewhere, and between the
/// lines of the log (`-v`), each state of it is a line of its own.
#[derive(Debug)]
pub(crate) struct Screen {
    live: bool,
    line: Line,
}

/// What stands on the line that changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Empty,
    /// Something that is only true for now. The next message takes its place.
    Passing,
    /// Something to look back at. The next message goes below it.
    Lasting,
}

/// Clears from the cursor to the end of the line.
const CLEAR: &str = "\x1b[K";

impl Screen {
    pub(crate) fn new(verbose: bool) -> Self {
        Self {
            live: std::io::stderr().is_terminal() && !verbose,
            line: Line::Empty,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.live
    }

    /// A message, which stays.
    pub(crate) fn say(&mut self, text: impl Display) {
        self.free();
        message(text);
    }

    /// Shows what is going on at the moment.
    pub(crate) fn passing(&mut self, text: impl Display) {
        self.draw(text, Line::Passing);
    }

    /// Shows how far the download is.
    pub(crate) fn lasting(&mut self, text: impl Display) {
        self.draw(text, Line::Lasting);
    }

    fn draw(&mut self, text: impl Display, line: Line) {
        if self.live {
            self.line = line;
            // The end is cleared, so a shorter line leaves no leftovers.
            write(format_args!("\r{text}{CLEAR}"));
        } else {
            message(text);
        }
    }

    /// Leaves the cursor at the start of an empty line.
    fn free(&mut self) {
        match std::mem::replace(&mut self.line, Line::Empty) {
            Line::Empty => {}
            Line::Passing => write(format_args!("\r{CLEAR}")),
            Line::Lasting => write(format_args!("\n")),
        }
    }
}

/// A message on standard error when there is no [`Screen`].
pub(crate) fn message(text: impl Display) {
    write(format_args!("{text}\n"));
}

/// Writes in one go. Nobody to tell (a reader that has gone, `amd … 2>&1 |
/// head -1`) is no reason to stop a download or to end with another exit
/// code, so this is not `eprint`, which panics.
fn write(text: std::fmt::Arguments<'_>) {
    let _ = std::io::stderr().write_all(text.to_string().as_bytes());
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.free();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_written_as_in_the_window() {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        for (n, want) in [
            (0, "0 B"),
            (512, "512 B"),
            (1023, "1023 B"),
            (KB, "1.00 KB"),
            (1536, "1.50 KB"),
            (MB - 1, "1.00 MB"),
            (10_235, "10.0 KB"),
            (24_956_109, "23.8 MB"),
            (100 * MB - 1, "100 MB"),
            (700 * MB, "700 MB"),
            (1023 * MB, "1023 MB"),
            (1_524_713_390, "1.42 GB"),
            (4 << 50, "4096 TB"),
        ] {
            assert_eq!(bytes(n), want, "{n}");
        }
        // One byte more or less than so much.
        assert_eq!(
            (at_least(KB + 1), at_most(KB + 1)),
            ("1.01 KB".into(), "1.00 KB".into())
        );
        assert_eq!(
            (at_least(MB - 1), at_most(MB - 1)),
            ("1.00 MB".into(), "1023 KB".into())
        );
        assert_eq!(
            (at_least(10 * MB - 1), at_most(10 * MB - 1)),
            ("10.0 MB".into(), "9.99 MB".into())
        );
        assert_eq!(
            (at_least(5 * MB), at_most(5 * MB)),
            ("5.00 MB".into(), "5.00 MB".into())
        );
        assert_eq!((at_least(7), at_most(7)), ("7 B".into(), "7 B".into()));
    }

    #[test]
    fn what_a_list_lacks_is_told_in_one_line() {
        let protected = LeftOut::new("1", 0, LeftOutReason::Protected, "DRM");
        let why = "no answer from\nhttps://x.test/a?token=tok3n";
        let closed = LeftOut::new("2", 1, LeftOutReason::NoAnswer, why);
        let both = [protected.clone(), closed.clone()];
        for (items, words) in [
            (&[][..], None),
            (
                &both[..1],
                Some("1 video is DRM-protected and can't be downloaded"),
            ),
            (
                &both[1..],
                Some("1 video couldn't be opened: no answer from https://x.test/a"),
            ),
            (
                &[both.clone(), both.clone()].concat()[..],
                Some(
                    "2 videos are DRM-protected and can't be downloaded, \
                     and 2 videos couldn't be opened",
                ),
            ),
        ] {
            assert_eq!(left_out(items).as_deref(), words);
        }
    }

    #[test]
    fn only_an_estimate_is_about_so_much() {
        let progress = |downloaded, connections, ranges: Option<&[_]>| JobProgress {
            id: allmedia_core::JobId::new(),
            downloaded,
            total: Some(4096),
            speed: 0,
            connections,
            eta_secs: None,
            ranges: ranges.map(Into::into),
        };
        for (p, want) in [
            (progress(1024, 1, None), " 25.0%  1.00 KB / about 4.00 KB"),
            (progress(1024, 1, Some(&[])), " 25.0%  1.00 KB / 4.00 KB"),
            // Nobody has answered yet.
            (progress(0, 0, None), "  0.0%  0 B / 4.00 KB"),
            (progress(4096, 0, None), "100.0%  4.00 KB / 4.00 KB"),
        ] {
            assert_eq!(amount(&p, false), want);
        }
        let p = progress(1024, 1, None);
        let want = " 25.0%  1.00 KB / 4.00 KB  0 B/s  1 peer";
        assert_eq!(status(&p, true), want);
        let mut job = JobView {
            id: allmedia_core::JobId::new(),
            url: String::new(),
            name: String::new(),
            dest: None,
            state: JobState::Paused,
            total: Some(4096),
            downloaded: 1024,
            created_at: 0,
            details: allmedia_core::JobDetails::default(),
        };
        job.details.site = Some("generic".into());
        assert_eq!(Size::of(&job), Size::Exact(4096), "a file of a site");
        job.details.total_is_estimate = true;
        assert_eq!(Size::of(&job), Size::About(4096));
        assert_eq!(of_total(1024, Size::of(&job)), "1.00 KB of about 4.00 KB");
        job.state = JobState::Completed;
        assert_eq!(Size::of(&job), Size::Exact(4096));
        job.total = None;
        assert_eq!(of_total(1024, Size::of(&job)), "1.00 KB");
    }

    #[test]
    fn formatting() {
        assert_eq!(duration(75), "1:15");
        assert_eq!(duration(3725), "1:02:05");
        assert_eq!(waited(Duration::from_millis(11_900)), "11 s");
        assert_eq!(waited(Duration::from_secs(119)), "119 s");
        assert_eq!(waited(Duration::from_secs(120)), "2 min");
        assert_eq!(one_line(" a\n b\u{1b}[2J\t"), "a b [2J");
        assert_eq!(one_line("a\u{202e}4pm.\u{202c}b \u{200f} c"), "a4pm.b c");
        // What emoji and several scripts are written with stays.
        assert_eq!(
            one_line("👩\u{200d}👧 می\u{200c}خواهم"),
            "👩\u{200d}👧 می\u{200c}خواهم"
        );
        assert_eq!(printable("a  \u{1b}[2J\u{202e}b\nc"), "a  [2Jb\nc");
        assert_eq!(sentence("it is a\nstream"), "It is a stream.");
        assert_eq!(sentence(" "), "");
    }
}
