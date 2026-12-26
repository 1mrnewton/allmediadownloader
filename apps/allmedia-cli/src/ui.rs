//! What the user reads while a command runs.

use std::{
    fmt::Display,
    io::{IsTerminal, Write},
    time::Duration,
};

use allmedia_core::JobProgress;

/// `1536` → `1.5 KiB`.
pub(crate) fn bytes(n: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut v = n as f64;
    let mut unit = 0;
    // What would be written as "1024.0" belongs to the next unit.
    while v >= 1023.95 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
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

/// `1.0 MiB of 4.0 MiB`, or only the first when the total is unknown.
pub(crate) fn of_total(done: u64, total: Option<u64>) -> String {
    match total {
        Some(total) => format!("{} of {}", bytes(done), bytes(total)),
        None => bytes(done),
    }
}

/// How far a download is, on one line.
pub(crate) fn status(p: &JobProgress) -> String {
    let eta = p
        .eta_secs
        .map_or(String::new(), |s| format!("  ETA {}", duration(s)));
    format!(
        "{}  {}/s  {} conn{eta}",
        amount(p),
        bytes(p.speed),
        p.connections
    )
}

/// The part of [`status`] that is true also when nothing moves.
pub(crate) fn amount(p: &JobProgress) -> String {
    let percent = match p.total {
        None => "   ?  ".to_owned(),
        Some(0) => "100.0%".to_owned(),
        Some(t) => format!("{:5.1}%", (p.downloaded as f64 / t as f64).min(1.0) * 100.0),
    };
    match p.total {
        Some(t) => format!("{percent}  {} / {}", bytes(p.downloaded), bytes(t)),
        None => format!("{percent}  {}", bytes(p.downloaded)),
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
    fn formatting() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KiB");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MiB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(bytes(5 << 50), "5.0 PiB");
        assert_eq!(bytes(u64::MAX), "16.0 EiB");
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
