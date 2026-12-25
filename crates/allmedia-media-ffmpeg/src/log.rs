//! What ffmpeg writes to stderr.
//!
//! It is asked to put the level in front of each message (`-loglevel
//! level+info`, or `level+warning`), so an error can be told from chatter:
//!
//! ```text
//! [info] Input #0, matroska,webm, from 'file:clip.webm':
//! [info]   Duration: 00:00:03.00, start: 1.000000, bitrate: 167 kb/s
//! [info]   Stream #0:0(eng): Video: vp9 (Profile 0), yuv420p(tv), 160x120, 25 fps
//! [mov,mp4 @ 0x7accc51180] [error] moov atom not found
//! ```
//!
//! A line without a level can be anything: the second line of a file's
//! description, for one. So it may be shown, but nothing is concluded from
//! it.

use std::{collections::VecDeque, io::Read, path::Path};

/// How many lines are kept, and how much of each. A program can write
/// without end, and what matters is said last.
const KEPT_LINES: usize = 12;
const KEPT_BYTES: usize = 500;

/// The longest line taken whole. ffmpeg's own are far shorter; a program
/// that writes without line breaks must not fill the memory.
const LONGEST_LINE: usize = 16 * 1024;

/// How bad a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Chatter,
    /// Not ffmpeg's form: a line that goes on from the one before, or
    /// something the system's loader has to say.
    Plain,
    Warning,
    Error,
}

/// A line without its brackets.
fn split(line: &str) -> (Level, &str) {
    let mut rest = line;
    // `[mp4 @ 0x7accc54300] ` comes first when a part of ffmpeg speaks.
    while let Some((bracket, after)) = rest
        .strip_prefix('[')
        .and_then(|inside| inside.split_once("] "))
    {
        let level = match bracket {
            "error" | "fatal" | "panic" => Level::Error,
            "warning" => Level::Warning,
            "info" | "verbose" | "debug" | "trace" => Level::Chatter,
            _ if bracket.contains(" @ ") => {
                rest = after;
                continue;
            }
            _ => break,
        };
        return (level, after);
    }
    (Level::Plain, rest)
}

/// The last lines, for an error message.
#[derive(Debug, Default)]
pub(crate) struct Log {
    lines: VecDeque<(Level, String)>,
    /// Set when ffmpeg said that an input ended before it should.
    cut_short: bool,
    /// Set when ffmpeg said that it can't make sense of a packet it was to
    /// copy, with the output's stream the packet was for, when it said that.
    damaged: bool,
    damaged_stream: Option<usize>,
    /// Whether the last line was chatter, which a line without a level goes
    /// on with.
    in_chatter: bool,
}

impl Log {
    pub(crate) fn push(&mut self, line: &str) {
        let (level, text) = split(line.trim_end());
        if level != Level::Plain {
            self.in_chatter = level == Level::Chatter;
        }
        if self.in_chatter || text.trim().is_empty() {
            return;
        }
        self.cut_short |= level > Level::Plain
            && (text.ends_with(": partial file")
                || text.starts_with("File ended prematurely")
                || text.starts_with("Truncating packet"));
        if level == Level::Error {
            self.look_for_damage(text);
        }
        if self.lines.len() == KEPT_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back((level, shortened(text).to_owned()));
    }

    pub(crate) fn cut_short(&self) -> bool {
        self.cut_short
    }

    /// ```text
    /// [aac_adtstoasc @ 0x7] [error] Error parsing ADTS frame header!
    /// [mp4 @ 0x7] [error] Error applying bitstream filters to an output packet for stream #1: Invalid data found when processing input
    /// ```
    fn look_for_damage(&mut self, text: &str) {
        if text.starts_with("Error parsing ADTS frame header") {
            self.damaged = true;
        } else if let Some(about) = text.strip_prefix("Error applying bitstream filters") {
            // Neither of these is the fault of what it was given.
            if ["Not yet implemented", "Cannot allocate memory"]
                .iter()
                .any(|reason| about.contains(reason))
            {
                return;
            }
            self.damaged = true;
            if let Some((_, number)) = about.split_once("stream #") {
                let digits = number.bytes().take_while(u8::is_ascii_digit).count();
                self.damaged_stream = number[..digits].parse().ok();
            }
        }
    }

    /// Whether ffmpeg came upon damage in what it was to copy.
    pub(crate) fn damaged(&self) -> bool {
        self.damaged
    }

    /// The stream of the output that the damage would have gone into.
    pub(crate) fn damaged_stream(&self) -> Option<usize> {
        self.damaged_stream
    }

    /// The last lines, the errors alone when there are any: what a bug
    /// report needs, and no more.
    pub(crate) fn message(&self) -> String {
        let worst = self
            .lines
            .iter()
            .map(|(level, _)| *level)
            .max()
            .unwrap_or(Level::Plain);
        // Plain lines go on from the message before them, so they stay with
        // errors. Warnings are left out when there is an error.
        let kept: Vec<&str> = self
            .lines
            .iter()
            .filter(|(level, _)| *level == worst || *level == Level::Plain)
            .map(|(_, text)| text.as_str())
            .collect();
        kept.join("\n")
    }

    /// The reason an input could not be opened: the first error that says
    /// more than that it could not.
    pub(crate) fn reason(&self) -> Option<String> {
        let mut errors = self
            .lines
            .iter()
            .filter(|(level, _)| *level == Level::Error)
            .map(|(_, text)| text.as_str());
        let first = errors.clone().next()?;
        let telling = errors.find(|text| !text.starts_with("Error opening input"));
        let text = telling.unwrap_or(first);
        // Older versions name the file first, and the caller does that.
        let text = text
            .strip_prefix("Error opening input: ")
            .or_else(|| {
                text.starts_with("file:")
                    .then(|| text.rsplit_once(": "))?
                    .map(|(_, reason)| reason)
            })
            .unwrap_or(text);
        Some(text.trim_end_matches('.').to_owned())
    }

    /// Whether an input is what went wrong, and not the program itself.
    pub(crate) fn blames_an_input(&self) -> bool {
        self.lines.iter().any(|(level, text)| {
            *level == Level::Error
                && ["Error opening input", "file:", "pipe:"]
                    .iter()
                    .any(|start| text.starts_with(start))
        })
    }

    /// Whether a warning or an error is about this file.
    pub(crate) fn names(&self, file: &Path) -> bool {
        self.says(&format!("file:{}", file.display()))
    }

    /// Whether ffmpeg used these words in a warning or an error.
    pub(crate) fn says(&self, words: &str) -> bool {
        self.lines
            .iter()
            .any(|(level, text)| *level > Level::Plain && text.contains(words))
    }
}

/// As much of a line as is kept, cut between characters.
fn shortened(text: &str) -> &str {
    let mut end = text.len().min(KEPT_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Reads to the end, handing over each line. Bytes that are not UTF-8 are
/// replaced, and a line that never ends is cut into pieces.
pub(crate) fn read_lines(mut from: impl Read, mut each: impl FnMut(&str)) {
    let mut line: Vec<u8> = Vec::new();
    let mut buffer = [0; 8 * 1024];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            // The program is gone.
            Err(_) => break,
        };
        for part in buffer[..read].split_inclusive(|byte| matches!(byte, b'\n' | b'\r')) {
            line.extend_from_slice(part);
            let whole = matches!(line.last(), Some(b'\n' | b'\r'));
            if whole || line.len() >= LONGEST_LINE {
                each(&String::from_utf8_lossy(&line));
                line.clear();
            }
        }
    }
    if !line.is_empty() {
        each(&String::from_utf8_lossy(&line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(lines: &[&str]) -> Log {
        let mut log = Log::default();
        for line in lines {
            log.push(line);
        }
        log
    }

    #[test]
    fn errors_are_told_from_chatter() {
        let log = log(&[
            "[info] Input #0, mov,mp4, from 'file:a.mp4':",
            "[mp4 @ 0x7b36c50a80] [warning] Non-monotonic DTS",
            "[out#0/mp4 @ 0x600] [error] Could not write header",
            "that goes on here",
            "[fatal] Conversion failed!",
        ]);
        assert_eq!(
            log.message(),
            "Could not write header\nthat goes on here\nConversion failed!"
        );
    }

    #[test]
    fn warnings_do_when_there_is_nothing_worse() {
        let log = log(&["[info] hello", "[warning] something odd"]);
        assert_eq!(log.message(), "something odd");
        assert_eq!(Log::default().message(), "");
    }

    #[test]
    fn a_line_in_no_form_is_kept() {
        let log = log(&["dyld: Library not loaded: libx264.164.dylib", "[x] y"]);
        assert_eq!(
            log.message(),
            "dyld: Library not loaded: libx264.164.dylib\n[x] y"
        );
    }

    #[test]
    fn what_a_file_says_of_itself_is_not_ffmpegs_word() {
        let log = log(&[
            "[info]     comment         : one",
            "                    : Output file is empty, nothing was encoded",
            "                    : a: partial file",
            "[error] something else",
            "Output file is empty: partial file",
        ]);
        assert_eq!(
            log.message(),
            "something else\nOutput file is empty: partial file"
        );
        assert!(!log.cut_short() && !log.says("Output file is empty"));
        let own = super::tests::log(&["[warning] Output file is empty, nothing was encoded"]);
        assert!(own.says("Output file is empty"));
    }

    #[test]
    fn only_the_last_lines_are_kept_and_they_are_short() {
        let mut log = Log::default();
        for n in 0..100_000 {
            log.push(&format!("[error] line {n}"));
        }
        let message = log.message();
        assert_eq!(message.lines().count(), KEPT_LINES);
        assert!(message.ends_with("line 99999"));

        log.push(&format!("[error] {}", "é".repeat(100_000)));
        assert!(log.message().len() < KEPT_LINES * KEPT_BYTES + 100);
    }

    #[test]
    fn the_reason_an_input_was_not_opened() {
        let new = log(&[
            "[mov,mp4 @ 0x1] [error] moov atom not found",
            "[in#0 @ 0x2] [error] Error opening input: Invalid data found",
            "[error] Error opening input file file:bad.mp4.",
        ]);
        assert_eq!(new.reason().as_deref(), Some("moov atom not found"));
        let bare = log(&[
            "[in#0 @ 0x2] [error] Error opening input: Invalid data found",
            "[error] Error opening input file file:bad.mp4.",
        ]);
        assert_eq!(bare.reason().as_deref(), Some("Invalid data found"));
        let old = log(&["[error] file:a: b.mp4: Invalid data found when processing input"]);
        assert_eq!(
            old.reason().as_deref(),
            Some("Invalid data found when processing input")
        );
        assert_eq!(Log::default().reason(), None);
        assert!(new.blames_an_input() && bare.blames_an_input() && old.blames_an_input());
        let own = log(&["[fatal] Unrecognized option 'stats_period'."]);
        assert!(!own.blames_an_input());
    }

    #[test]
    fn an_input_that_ends_early_is_noticed() {
        for line in [
            "[mov,mp4 @ 0x1] [error] stream 1, offset 0x4f53: partial file",
            "[matroska,webm @ 0x1] [error] File ended prematurely at pos. 81",
        ] {
            assert!(log(&[line]).cut_short(), "{line}");
        }
        assert!(!log(&["[error] something else"]).cut_short());
    }

    #[test]
    fn damage_met_on_the_way_is_noticed() {
        let adts = "[aac_adtstoasc @ 0x1] [error] Error parsing ADTS frame header!";
        let filters = "[mp4 @ 0x2] [error] Error applying bitstream filters to an output packet \
                       for stream #12: Invalid data found when processing input";
        let found = log(&[adts]);
        assert!(found.damaged());
        assert_eq!(found.damaged_stream(), None);
        let found = log(&[adts, filters]);
        assert!(found.damaged());
        assert_eq!(found.damaged_stream(), Some(12));
        // However much is said after it.
        let mut lines = vec![filters];
        lines.extend(["[error] Error muxing a packet"; 100]);
        assert_eq!(log(&lines).damaged_stream(), Some(12));

        for line in [
            "[mp4 @ 0x2] [error] Error applying bitstream filters to an output packet for \
             stream #0: Not yet implemented in FFmpeg, patches welcome",
            "[mp4 @ 0x2] [error] Error applying bitstream filters to an output packet for \
             stream #0: Cannot allocate memory",
            "[error] Could not write header",
            "[info]     comment         : Error parsing ADTS frame header!",
            "Error parsing ADTS frame header!",
        ] {
            let found = log(&[line]);
            assert!(!found.damaged(), "{line}");
            assert_eq!(found.damaged_stream(), None, "{line}");
        }
    }

    #[test]
    fn lines_out_of_bytes() {
        let mut lines = Vec::new();
        read_lines(&b"one\ntwo\r\n\xff three"[..], |line| {
            lines.push(line.trim_end().to_owned());
        });
        lines.retain(|line| !line.is_empty());
        assert_eq!(lines, ["one", "two", "\u{fffd} three"]);
    }

    #[test]
    fn a_line_without_end_comes_in_pieces() {
        let flood = vec![b'x'; 10 * LONGEST_LINE];
        let mut longest = 0;
        let mut total = 0;
        read_lines(&flood[..], |line| {
            longest = longest.max(line.len());
            total += line.len();
        });
        assert_eq!(total, flood.len());
        assert!(longest <= LONGEST_LINE + 8 * 1024);
    }
}
