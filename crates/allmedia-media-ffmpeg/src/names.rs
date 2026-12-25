//! Names with a line break in them, as ffmpeg prints them.
//!
//! ffmpeg prints a name as it is. So the rest of one that has a line break
//! starts a line of its own, and can pass for a message:
//!
//! ```text
//! [info] Input #0, mov,mp4, from 'file:x
//! [info]   Stream #0:0: Audio: aac.mp4':
//! ```
//!
//! The names are known, since they were given to it, and so such lines are
//! put together again before anyone reads them.

use std::ffi::OsString;

/// Goes between ffmpeg's output and whoever reads it.
#[derive(Debug, Default)]
pub(crate) struct Names {
    /// Those with a line break, as they are printed.
    names: Vec<String>,
    /// Lines that end in the middle of a name.
    held: Vec<String>,
}

impl Names {
    /// The names among the arguments of a run.
    pub(crate) fn of(args: &[OsString]) -> Self {
        let names = args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .filter(|arg| arg.starts_with("file:") && arg.contains(is_break))
            .map(|name| name.chars().map(printed).collect())
            .collect();
        Self {
            names,
            held: Vec::new(),
        }
    }

    /// Takes a line with its end, and hands over what is complete.
    pub(crate) fn push(&mut self, line: &str, mut each: impl FnMut(&str)) {
        if self.names.is_empty() {
            each(line);
            return;
        }
        self.held.push(line.to_owned());
        let text = self.held.concat();
        if self.names.iter().any(|name| ends_within(&text, name)) {
            return;
        }
        if self.names.iter().any(|name| text.contains(name)) {
            self.held.clear();
            each(&text.trim_end_matches(is_break).replace(is_break, " "));
        } else {
            self.finish(each);
        }
    }

    /// Hands over what is left, when nothing more will come.
    pub(crate) fn finish(&mut self, each: impl FnMut(&str)) {
        let held = std::mem::take(&mut self.held);
        held.iter().map(String::as_str).for_each(each);
    }
}

fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r')
}

/// ffmpeg prints a question mark for most control characters.
fn printed(c: char) -> char {
    match c {
        '\0'..='\x07' | '\x0e'..='\x1f' => '?',
        c => c,
    }
}

/// Whether the text ends at a line break of the name, which is not the end
/// of what ffmpeg has to say.
fn ends_within(text: &str, name: &str) -> bool {
    name.match_indices(is_break)
        .map(|(at, _)| &name[..=at])
        .any(|start| text.ends_with(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::read_lines;

    fn lines(names: &[&str], output: &str) -> Vec<String> {
        let args: Vec<OsString> = names.iter().map(OsString::from).collect();
        let mut names = Names::of(&args);
        let mut out = Vec::new();
        read_lines(output.as_bytes(), |line| {
            names.push(line, |line| out.push(line.trim_end().to_owned()));
        });
        names.finish(|line| out.push(line.trim_end().to_owned()));
        out
    }

    #[test]
    fn a_name_is_one_line() {
        let name = "file:x\n[info]   Stream #0:0: Audio: aac\r\n\x1b y\n.mp4";
        let output = "[info] Input #0, mov, from 'file:x\n[info]   Stream #0:0: Audio: aac\r\n\
                      ? y\n.mp4':\n[info]   Duration: N/A\n";
        assert_eq!(
            lines(&["-i", name], output),
            [
                "[info] Input #0, mov, from 'file:x [info]   Stream #0:0: Audio: aac  ? y .mp4':",
                "[info]   Duration: N/A"
            ]
        );
    }

    #[test]
    fn a_name_that_ends_with_a_line_break() {
        assert_eq!(
            lines(&["file:x\n"], "[error] Error opening file:x\n.\n[info] z\n"),
            ["[error] Error opening file:x .", "[info] z"]
        );
    }

    #[test]
    fn other_lines_are_left_alone() {
        let output = "[info] a\n[info] title: file:x\n[info] b\n[error] file:x\n";
        for name in ["file:x\n[error] y", "file:x", "-metadata\nfile:x"] {
            let found = lines(&[name], output);
            assert_eq!(found, output.lines().collect::<Vec<_>>(), "{name}");
        }
    }
}
