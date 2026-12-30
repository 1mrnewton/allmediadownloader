//! The text of a report in rows, as the box shows it. A report is made of
//! what went wrong, so nothing about its text is taken for granted: not how
//! long a line is, nor what is in it.

use std::{collections::HashMap, fmt::Write, ops::Range};

use crate::format;

/// A row has no more bytes than this, however narrow they are. What is wide
/// enough to be seen fills a row long before.
const MAX_ROW: usize = 1024;

/// Finding the width of a character takes long, compared to everything else
/// here. No text that somebody can read has more different ones; what comes
/// after that many counts as wide.
const MAX_MEASURED: usize = 1000;

/// Wider than a character is, in ems.
const WIDE: f32 = 2.;

/// The text so that all of it can be seen. A character that would show
/// nothing, or change the order of those around it, stands there by its
/// number.
pub(super) fn readable(text: &str) -> String {
    let text = text.trim_end().replace("\r\n", "\n");
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push(c),
            '\r' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if is_unseen(c) => {
                // Writing into a string does not fail.
                let _ = write!(out, "{}", c.escape_unicode());
            }
            c => out.push(c),
        }
    }
    out
}

/// Control characters, what ends a line without being a line break here, and a
/// character that no font draws because it has no meaning yet. The others are
/// those that the names of files lose.
fn is_unseen(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{2065}') || format::is_hidden(c)
}

/// How wide each character is. Every one is looked up once.
#[derive(Debug, Default)]
pub(super) struct Widths(HashMap<char, f32>);

impl Widths {
    /// `em` is the size of the font, `measure` finds a width in it.
    fn of(&mut self, c: char, em: f32, measure: &mut impl FnMut(char) -> f32) -> f32 {
        if let Some(width) = self.0.get(&c) {
            return *width;
        }
        if self.0.len() >= MAX_MEASURED {
            return WIDE * em;
        }
        let width = measure(c);
        self.0.insert(c, width);
        width
    }
}

/// The rows of the text in a box of this width: each a part of the text,
/// without its line break. A line that is too long goes on in the next row,
/// from a place where that is easy to read if there is one.
pub(super) fn rows(
    text: &str,
    room: f32,
    em: f32,
    widths: &mut Widths,
    mut measure: impl FnMut(char) -> f32,
) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut line_start = 0;
    for line in text.split('\n') {
        let mut start = 0;
        let mut width = 0.;
        // Where the row can end, and how wide it is up to there.
        let mut good_end = None;
        let mut before_it = None;
        let mut end_row = |start: &mut usize, end: usize| {
            rows.push(line_start + *start..line_start + end);
            *start = end;
        };
        for (at, c) in line.char_indices() {
            let wide = widths.of(c, em, &mut measure);
            if before_it.is_some_and(|before| is_good_end(before, c)) {
                good_end = Some((at, width));
            }
            before_it = Some(c);
            // A space at the end of a row needs no room.
            let is_full = |width: f32| c != ' ' && width + wide > room;
            if at > start && (is_full(width) || at - start >= MAX_ROW) {
                let (end, before) = good_end.take().unwrap_or((at, width));
                end_row(&mut start, end);
                width -= before;
                // What the row left for the next one.
                if at > start && is_full(width) {
                    end_row(&mut start, at);
                    width = 0.;
                }
            }
            width += wide;
        }
        end_row(&mut start, line.len());
        line_start += line.len() + 1;
    }
    rows
}

/// Whether a row may end between these two. Paths and the names of functions
/// have no spaces, and are most of a report.
fn is_good_end(before: char, after: char) -> bool {
    let ends = matches!(before, ' ' | '/' | '\\' | ':' | ',' | ';' | '&' | '>' | '-');
    // The two of "::" stay together. East Asian text has no spaces.
    (ends && before != after) || matches!(before, '\u{2e80}'..='\u{d7af}')
}

/// What a press selects, and what a selection grows by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Unit {
    #[default]
    Character,
    Word,
    Line,
}

impl Unit {
    pub(super) fn of_clicks(count: usize) -> Self {
        match count {
            0 | 1 => Self::Character,
            2 => Self::Word,
            _ => Self::Line,
        }
    }

    /// The one that is at `at`.
    pub(super) fn around(self, text: &str, at: usize) -> Range<usize> {
        let (before, after) = text.split_at(at);
        match self {
            Self::Character => at..at,
            Self::Line => {
                let start = before.rfind('\n').map_or(0, |end| end + 1);
                let end = after.find('\n').map_or(text.len(), |len| at + len);
                start..end
            }
            Self::Word => match after.chars().next() {
                Some(c) if is_in_word(c) => {
                    let start = before.trim_end_matches(is_in_word).len();
                    let rest = after.trim_start_matches(is_in_word);
                    start..text.len() - rest.len()
                }
                Some(c) if c != '\n' => at..at + c.len_utf8(),
                _ => at..at,
            },
        }
    }
}

fn is_in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows of a text in which every character is one wide.
    fn cut(text: &str, room: u16) -> Vec<&str> {
        let rows = rows(text, room.into(), 1., &mut Widths::default(), |_| 1.);
        rows.into_iter().map(|row| &text[row]).collect()
    }

    #[test]
    fn a_line_goes_on_in_the_next_row() {
        assert_eq!(cut("", 5), [""]);
        assert_eq!(cut("one\n\ntwo", 5), ["one", "", "two"]);
        assert_eq!(cut("one two three", 5), ["one ", "two ", "three"]);
        // The space behind a full row stays there.
        assert_eq!(cut("three four", 5), ["three ", "four"]);
        assert_eq!(cut("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(cut("a::b::cdef", 5), ["a::", "b::", "cdef"]);
        assert_eq!(cut("/home/ama/x", 7), ["/home/", "ama/x"]);
        assert_eq!(cut("映画映画映画", 4), ["映画映画", "映画"]);
        // The part behind the dash and the next letter do not fit in either.
        assert_eq!(cut("-abcde", 4), ["-", "abcd", "e"]);
    }

    #[test]
    fn a_box_narrower_than_a_letter_still_has_them_all() {
        assert_eq!(cut("ab c", 0), ["a", "b ", "c"]);
    }

    #[test]
    fn nothing_of_a_text_is_lost() {
        let text = "Message: a::b(c) d/e-f \u{1f600}é\n\n  at 0x1f \n".repeat(20);
        for room in 0..60 {
            let rows = cut(&text, room);
            assert_eq!(rows.concat(), text.replace('\n', ""), "{room}");
        }
    }

    #[test]
    fn a_row_has_an_end_even_if_nothing_in_it_is_wide() {
        let text = "\u{301}".repeat(50_000);
        let rows = rows(&text, 500., 12., &mut Widths::default(), |_| 0.);
        assert!(rows.iter().all(|row| row.len() <= MAX_ROW + 1));
        assert!(rows.len() < 100);
        let spaces = " ".repeat(50_000);
        assert!(cut(&spaces, 9).iter().all(|row| row.len() <= MAX_ROW));
    }

    #[test]
    fn a_character_is_measured_once_and_not_too_many_are() {
        let text = "log line\n".repeat(10_000);
        let mut asked = 0;
        let mut widths = Widths::default();
        let mut count = |text: &str| {
            rows(text, 500., 12., &mut widths, |_| {
                asked += 1;
                6.
            })
        };
        assert_eq!(count(&text).len(), 10_001);
        count(&text);
        assert_eq!(asked, "log ine".len());
        let all: String = ('\u{4e00}'..'\u{9fff}').collect();
        let mut asked = 0;
        rows(&all, 500., 12., &mut widths, |_| {
            asked += 1;
            12.
        });
        assert_eq!(asked, MAX_MEASURED - "log ine".len());
    }

    #[test]
    fn what_would_not_be_seen_has_its_number() {
        assert_eq!(readable("a\r\nb\rc\td\n\n"), "a\nb\nc    d");
        assert_eq!(readable("\u{1b}[2J\0\u{7f}"), "\\u{1b}[2J\\u{0}\\u{7f}");
        let turned = readable("evil\u{202e}gpj.exe\u{2066}");
        assert_eq!(turned, "evil\\u{202e}gpj.exe\\u{2066}");
        // Joined emoji and accents are left as they are.
        let kept = "e\u{301} \u{1f469}\u{200d}\u{1f680} \u{645}\u{200c}\u{647}";
        assert_eq!(readable(kept), kept);
    }

    #[test]
    fn a_word_and_a_line_are_found_from_anywhere_in_them() {
        let text = "one: list_rs\n\nend";
        let around = |unit: Unit, at| &text[unit.around(text, at)];
        for at in 5..12 {
            assert_eq!(around(Unit::Word, at), "list_rs");
            assert_eq!(around(Unit::Line, at), "one: list_rs");
        }
        assert_eq!(around(Unit::Word, 3), ":");
        assert_eq!(around(Unit::Word, 12), "");
        assert_eq!(around(Unit::Line, 13), "");
        assert_eq!(around(Unit::Line, text.len()), "end");
        assert_eq!(around(Unit::Character, 5), "");
        assert_eq!(Unit::of_clicks(4), Unit::Line);
    }
}
