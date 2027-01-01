//! What the readers of text share: lines, numbers, entities.

/// The lines of a text, whichever way they end: LF, CRLF or a lone CR.
#[derive(Debug, Clone)]
pub(crate) struct Lines<'a> {
    text: &'a str,
    position: usize,
    number: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Line<'a> {
    pub(crate) text: &'a str,
    /// Where it begins in the whole text.
    pub(crate) start: usize,
    /// Where it ends, without its end mark.
    pub(crate) end: usize,
    /// Counted from 1.
    pub(crate) number: usize,
}

impl<'a> Lines<'a> {
    /// A byte-order mark at the beginning is no part of the first line.
    pub(crate) fn new(text: &'a str) -> Self {
        Self {
            text,
            position: if text.starts_with('\u{feff}') { 3 } else { 0 },
            number: 0,
        }
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = Line<'a>;

    fn next(&mut self) -> Option<Line<'a>> {
        let start = self.position;
        let rest = &self.text[start..];
        if rest.is_empty() {
            return None;
        }
        let bytes = rest.as_bytes();
        let length = bytes
            .iter()
            .position(|byte| matches!(byte, b'\n' | b'\r'))
            .unwrap_or(rest.len());
        let mark = match &bytes[length..] {
            [b'\r', b'\n', ..] => 2,
            [] => 0,
            _ => 1,
        };
        self.position += length + mark;
        self.number += 1;
        Some(Line {
            text: &rest[..length],
            start,
            end: start + length,
            number: self.number,
        })
    }
}

/// Takes the digits a text begins with. None when there are none, or more
/// than 18, which no time has and which would not fit.
pub(crate) fn digits<'a>(text: &mut &'a str) -> Option<&'a str> {
    const MOST: usize = 18;
    let length = text
        .bytes()
        .take(MOST + 1)
        .take_while(u8::is_ascii_digit)
        .count();
    if length == 0 || length > MOST {
        return None;
    }
    let (taken, rest) = text.split_at(length);
    *text = rest;
    Some(taken)
}

/// Takes one character if it is next.
pub(crate) fn take(text: &mut &str, character: char) -> bool {
    match text.strip_prefix(character) {
        Some(rest) => {
            *text = rest;
            true
        }
        None => false,
    }
}

/// Whether there are words behind the times of a cue, where only settings like
/// `line:0` or `X1:100` belong. Then the end of the line is damaged.
pub(crate) fn has_words(settings: &str) -> bool {
    settings.starts_with(|first: char| !first.is_whitespace())
        || settings
            .split_whitespace()
            .any(|setting| !setting.contains(':'))
}

/// Which references are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum References {
    /// Only those that end in a semicolon.
    Whole,
    /// Also `&amp`, `&lt`, `&gt`, `&quot` and `&nbsp` without one, as HTML
    /// has it.
    Html,
}

/// The character a reference stands for, and how long the reference is.
/// `text` begins with the `&`.
///
/// Known are the names that WebVTT and XML define, and the numbers.
pub(crate) fn reference(text: &str, which: References) -> Option<(char, usize)> {
    /// Longer than any that is known, zeros in front of a number included.
    const LONGEST: usize = 16;
    const NAMES: [(&str, char); 8] = [
        ("amp", '&'),
        ("lt", '<'),
        ("gt", '>'),
        ("quot", '"'),
        ("nbsp", '\u{a0}'),
        ("apos", '\''),
        ("lrm", '\u{200e}'),
        ("rlm", '\u{200f}'),
    ];
    let inner = text.strip_prefix('&')?;
    let length = inner
        .bytes()
        .take(LONGEST)
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'#')
        .count();
    let name = &inner[..length];
    if inner[length..].starts_with(';') {
        let whole = length + 2;
        if let Some((_, character)) = NAMES.iter().find(|(known, _)| *known == name) {
            return Some((*character, whole));
        }
        if let Some(number) = name.strip_prefix('#') {
            let (digits, radix) = match number.strip_prefix(['x', 'X']) {
                Some(digits) => (digits, 16),
                None => (number, 10),
            };
            let code = u32::from_str_radix(digits, radix).ok()?;
            return Some((char::from_u32(code)?, whole));
        }
    }
    if which == References::Whole {
        return None;
    }
    NAMES[..5]
        .iter()
        .find(|(known, _)| name.starts_with(known))
        .map(|(known, character)| (*character, known.len() + 1))
}

/// Gives a text to `out` in parts, with its references replaced once. An `&`
/// that begins none stands for itself.
pub(crate) fn decode(text: &str, which: References, mut out: impl FnMut(&str)) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out(&rest[..at]);
        rest = &rest[at..];
        match reference(rest, which) {
            Some((character, length)) => {
                out(character.encode_utf8(&mut [0; 4]));
                rest = &rest[length..];
            }
            None => {
                out("&");
                rest = &rest[1..];
            }
        }
    }
    out(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_end_in_three_ways() {
        let lines: Vec<_> = Lines::new("\u{feff}a\r\nb\rc\n\n\r\r\nd")
            .map(|line| (line.number, line.text))
            .collect();
        assert_eq!(
            lines,
            [
                (1, "a"),
                (2, "b"),
                (3, "c"),
                (4, ""),
                (5, ""),
                (6, ""),
                (7, "d")
            ]
        );
        assert_eq!(Lines::new("a\n").count(), 1);
        assert_eq!(Lines::new("").count(), 0);
    }

    #[test]
    fn references_are_replaced_once() {
        for (written, whole, html) in [
            ("a &amp;amp; b", "a &amp; b", "a &amp; b"),
            ("&lt;i&gt;&nbsp;&#65;&#x42;", "<i>\u{a0}AB", "<i>\u{a0}AB"),
            (
                "&lrm;&rlm;&apos;&quot;",
                "\u{200e}\u{200f}'\"",
                "\u{200e}\u{200f}'\"",
            ),
            ("R&B & Q&A;", "R&B & Q&A;", "R&B & Q&A;"),
            ("&lt3 &ampx", "&lt3 &ampx", "<3 &x"),
            (
                "&#; &#xD800; &#99999999999;",
                "&#; &#xD800; &#99999999999;",
                "&#; &#xD800; &#99999999999;",
            ),
            ("&eacute;&", "&eacute;&", "&eacute;&"),
        ] {
            for (which, wanted) in [(References::Whole, whole), (References::Html, html)] {
                let mut read = String::new();
                decode(written, which, |part| read.push_str(part));
                assert_eq!(read, wanted, "{written} {which:?}");
            }
        }
    }

    #[test]
    fn digits_are_bounded() {
        let mut text = "0123:4";
        assert_eq!(digits(&mut text), Some("0123"));
        assert_eq!(digits(&mut text), None);
        assert!(take(&mut text, ':'));
        assert_eq!(text, "4");
        assert_eq!(digits(&mut "9".repeat(19).as_str()), None);
        assert_eq!(digits(&mut "9".repeat(18).as_str()).map(str::len), Some(18));
    }
}
