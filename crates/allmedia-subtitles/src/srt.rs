//! Reading SRT. Nobody ever wrote down what it is, so this goes by the files
//! there are: the lines with two times are the one thing they all have, and
//! everything else is found from those.

use crate::error::{At, Error, ErrorKind};
use crate::model::{Look, Style, Text, TextBuilder};
use crate::scan::{Line, Lines, References, decode, digits, reference, take};
use crate::sink::{Found, LATEST, Sink};

/// The last line of words before the one that is looked at.
#[derive(Debug, Clone, Copy)]
struct Last {
    start: usize,
    /// Its number, when it is nothing else.
    number: Option<u64>,
    /// Whether an empty line is in front of it, or the file begins with it.
    after_blank: bool,
    /// Whether nothing is between it and the line that is looked at.
    is_next: bool,
}

/// A cue whose words are being looked for.
#[derive(Debug, Clone, Copy)]
struct Open {
    at: At,
    /// None when the times cannot be read. The words are then left out too.
    times: Option<(i64, i64)>,
    /// Where the words begin.
    words: usize,
}

pub(crate) fn read(text: &str, sink: &mut Sink) -> Result<(), Error> {
    let mut open: Option<Open> = None;
    let mut last: Option<Last> = None;
    // The number of the cue before, when its number is known.
    let mut number = Some(0_u64);
    let mut has_words = false;
    let mut first_words = 1;
    let mut after_blank = true;

    for line in Lines::new(text) {
        sink.step(line.text.len() + 1);
        if line.text.trim().is_empty() {
            if let Some(last) = &mut last {
                last.is_next = false;
            }
            after_blank = true;
            continue;
        }
        if !has_words {
            has_words = true;
            first_words = line.number;
        }
        // The number that should come next, and stands alone.
        let expected = number.and_then(|number| number.checked_add(1));
        let numbered = last.filter(|last| last.number.is_some());
        let times = timing(line.text);
        let begins_cue = times.is_some()
            || is_like_timing(line.text)
            || numbered.is_some_and(|last| {
                last.is_next
                    && (line.text.contains("-->") || (last.after_blank && last.number == expected))
            });
        if !begins_cue {
            last = Some(Last {
                start: line.start,
                number: plain_number(&line),
                after_blank,
                is_next: true,
            });
            after_blank = false;
            continue;
        }

        // A number right above is that of this cue. One further up is only
        // if it is the one that should come.
        let own = numbered.filter(|last| last.is_next || last.number == expected);
        let end = own.map_or(line.start, |own| own.start);
        finish(text, open.take(), end, sink)?;
        number = match own {
            Some(own) => own.number,
            None => expected,
        };
        open = Some(Open {
            at: At::Line(line.number),
            times,
            words: line.end,
        });
        last = None;
        after_blank = false;
    }
    if has_words && open.is_none() {
        return Err(sink.error(At::Line(first_words), ErrorKind::NotSrt));
    }
    finish(text, open, text.len(), sink)
}

/// Adds the cue whose words end at `end`.
fn finish(text: &str, open: Option<Open>, end: usize, sink: &mut Sink) -> Result<(), Error> {
    let Some(Open { at, times, words }) = open else {
        return Ok(());
    };
    let Some((start, stop)) = times else {
        sink.leave_out(at);
        return Ok(());
    };
    let cue = Found {
        start: Some(start),
        end: Some(stop),
        text: cue_text(text[words..end].trim(), at, sink)?,
    };
    sink.add(cue, at)
}

fn plain_number(line: &Line<'_>) -> Option<u64> {
    // Files that were put together from several have marks in the middle.
    let mut rest = line.text.trim_start_matches('\u{feff}').trim();
    let number = digits(&mut rest)?.parse().ok()?;
    rest.is_empty().then_some(number)
}

/// Whether a line was meant to have two times, readable or not.
pub(crate) fn is_like_timing(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with(|first: char| first.is_ascii_digit() || first == '-') && line.contains("-->")
}

/// `start --> end`, with whatever space, and an arrow of any length. Behind it
/// may stand a place on the screen.
pub(crate) fn timing(line: &str) -> Option<(i64, i64)> {
    let mut rest = line.trim_start_matches('\u{feff}').trim_start();
    let start = time(&mut rest)?;
    rest = rest.trim_start();
    let arrow = rest.trim_start_matches('-');
    if arrow.len() == rest.len() {
        return None;
    }
    rest = arrow.strip_prefix('>')?.trim_start();
    let end = time(&mut rest)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some((start, end))
}

/// `hours:minutes:seconds,thousandths`. Files leave the hours out, or the
/// thousandths, write a dot, put in spaces, and have a second 60.
fn time(text: &mut &str) -> Option<i64> {
    let mut rest = *text;
    let mut seconds = 0_i64;
    let mut count = 0;
    loop {
        let part = digits(&mut rest)?;
        if count > 0 && part.len() > 2 {
            return None;
        }
        let part: i64 = part.parse().ok()?;
        seconds = seconds.checked_mul(60)?.checked_add(part)?;
        count += 1;
        let next = rest.trim_start();
        if count == 3 || !next.starts_with(':') {
            break;
        }
        rest = next[1..].trim_start();
    }
    if count < 2 {
        return None;
    }
    *text = rest;
    let mut thousandths = 0;
    let mut behind = rest.trim_start();
    if take(&mut behind, ',') || take(&mut behind, '.') {
        behind = behind.trim_start();
        let digits = digits(&mut behind)?;
        for place in 0..3 {
            let digit = digits.as_bytes().get(place).map_or(0, |digit| digit - b'0');
            thousandths = thousandths * 10 + i64::from(digit);
        }
        *text = behind;
    }
    let time = seconds.checked_mul(1000)?.checked_add(thousandths)?;
    (time <= LATEST).then_some(time)
}

/// A mark in the words of a cue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Bold,
    Italic,
    Underline,
    Break,
    /// Known, and of no meaning here: a colour or a font.
    Other,
}

/// How far a mark is looked for. Beyond it a `<` or a `{` is just that.
const LONGEST_MARK: usize = 256;

/// The part of `text` up to `end`, when it is near and nothing in between
/// says that this is no mark. `text` begins behind the opening sign.
fn inside(text: &str, end: u8) -> Option<&str> {
    let length = text
        .bytes()
        .take(LONGEST_MARK)
        .position(|byte| byte == end || matches!(byte, b'<' | b'{' | b'\n' | b'\r'))?;
    (text.as_bytes()[length] == end).then(|| &text[..length])
}

/// The mark that a text beginning with `<` begins with, whether it is an end
/// tag, and how long it is.
fn tag(text: &str) -> Option<(Mark, bool, usize)> {
    let inner = inside(text.strip_prefix('<')?, b'>')?;
    let (mark, is_end) = named(inner)?;
    Some((mark, is_end, inner.len() + 2))
}

/// The mark that is named behind a `<`. Only those that SRT files use: `<3`,
/// `<sighs>` and `a < b > c` are words.
fn named(inner: &str) -> Option<(Mark, bool)> {
    let (name, is_end) = match inner.strip_prefix('/') {
        Some(name) => (name.trim_start(), true),
        None => (inner, false),
    };
    let name = name.split([' ', '\t', '/']).next().unwrap_or_default();
    let (_, mark) = [
        ("i", Mark::Italic),
        ("em", Mark::Italic),
        ("b", Mark::Bold),
        ("strong", Mark::Bold),
        ("u", Mark::Underline),
        ("br", Mark::Break),
        ("font", Mark::Other),
        ("span", Mark::Other),
        ("s", Mark::Other),
        ("strike", Mark::Other),
    ]
    .into_iter()
    .find(|(known, _)| known.eq_ignore_ascii_case(name))?;
    Some((mark, is_end))
}

/// What is inside `{\an8}` at the beginning of a text, and how long the block
/// is with its brackets.
fn block(text: &str) -> Option<(&str, usize)> {
    let inner = inside(text.strip_prefix('{')?, b'}')?;
    inner.starts_with('\\').then_some((inner, inner.len() + 2))
}

/// Reads the words of a cue.
///
/// Marks are often closed in the wrong order or not at all, so each kind is
/// counted for itself, and ends with the cue at the latest.
fn cue_text(raw: &str, at: At, sink: &mut Sink) -> Result<Text, Error> {
    sink.check_length(raw.len(), at)?;
    sink.step(raw.len());
    let limit = sink.limits.max_depth;
    let mut builder = TextBuilder::default();
    let (mut bold, mut italic, mut underline) = (0_usize, 0_usize, 0_usize);
    // The same three from blocks, which switch on and off.
    let mut switched = Style::PLAIN;
    let mut rest = raw;
    loop {
        let look = Look {
            style: Style {
                bold: bold > 0 || switched.bold,
                italic: italic > 0 || switched.italic,
                underline: underline > 0 || switched.underline,
            },
            speaker: None,
        };
        // The sign at the beginning is no mark if it is still there.
        let from = usize::from(rest.starts_with(['<', '{']));
        let length = rest
            .get(from..)
            .and_then(|rest| rest.find(['<', '{']))
            .map_or(rest.len(), |at| at + from);
        if let Some((mark, is_end, length)) = tag(rest) {
            let count = match mark {
                Mark::Bold => Some(&mut bold),
                Mark::Italic => Some(&mut italic),
                Mark::Underline => Some(&mut underline),
                Mark::Break => {
                    builder.push('\n', &look);
                    None
                }
                Mark::Other => None,
            };
            if let Some(count) = count {
                *count = if is_end {
                    count.saturating_sub(1)
                } else {
                    *count + 1
                };
            }
            if bold + italic + underline > limit {
                return Err(sink.error(at, ErrorKind::TooDeep { limit }));
            }
            rest = &rest[length..];
        } else if let Some((inner, length)) = block(rest) {
            for command in inner.split('\\') {
                match command.trim() {
                    "b0" => switched.bold = false,
                    "b1" => switched.bold = true,
                    "i0" => switched.italic = false,
                    "i1" => switched.italic = true,
                    "u0" => switched.underline = false,
                    "u1" => switched.underline = true,
                    _ => {}
                }
            }
            rest = &rest[length..];
        } else {
            decode(&rest[..length], References::Whole, |part| {
                builder.push_str(part, &look);
            });
            rest = &rest[length..];
        }
        if rest.is_empty() {
            return Ok(builder.finish());
        }
    }
}

/// Writes words so that [`cue_text`] reads the same. SRT has no way to write
/// a sign that is not a mark, but most players know `&lt;`. It is used only
/// where the sign itself could be taken for a mark.
pub(crate) fn escape(words: &str, out: &mut String) {
    // A second sign inside says that the first is none. But the second may be
    // written differently itself, so here it does not count.
    let could_be_tag = |text: &str| {
        // Most signs are ruled out by what is next, without a look ahead.
        let next = text.as_bytes().get(1);
        if !next.is_some_and(|next| next.is_ascii_alphabetic() || *next == b'/') {
            return false;
        }
        let near = text.bytes().take(LONGEST_MARK + 1);
        let end = near.skip(1).position(|byte| matches!(byte, b'>' | b'\n'));
        end.is_some_and(|end| {
            text[1 + end..].starts_with('>') && named(&text[1..][..end]).is_some()
        })
    };
    let mut rest = words;
    while let Some(at) = rest.find(['<', '{', '&']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let instead = match rest.as_bytes()[0] {
            b'<' if could_be_tag(rest) => "&lt;",
            b'{' if rest.starts_with("{\\") => "&#123;",
            b'&' if reference(rest, References::Whole).is_some() => "&amp;",
            _ => &rest[..1],
        };
        out.push_str(instead);
        rest = &rest[1..];
    }
    out.push_str(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (written, wanted) in [
            ("00:00:01,500", Some(1500)),
            ("00:00:01.500", Some(1500)),
            ("1:2:3,4", Some(3_723_400)),
            ("00:01,500", Some(1500)),
            ("00:00:01", Some(1000)),
            ("00: 00 : 01 , 500", Some(1500)),
            ("00:00:60,000", Some(60_000)),
            ("00:00:01,5009", Some(1500)),
            ("100:00:00,000", Some(360_000_000)),
            ("00:000:01,500", None),
            ("00:00:01,", None),
            ("5,000", None),
            ("xx:00:01,500", None),
            ("999999999999999999:00:00", None),
        ] {
            assert_eq!(time(&mut { written }), wanted, "{written}");
        }
    }

    #[test]
    fn timing_lines() {
        for (written, wanted) in [
            ("00:00:01,000 --> 00:00:02,000", Some((1000, 2000))),
            ("  00:00:01,000-->00:00:02,000  ", Some((1000, 2000))),
            ("00:00:01,000 -> 00:00:02,000", Some((1000, 2000))),
            ("00:00:01,000 ---> 00:00:02", Some((1000, 2000))),
            (
                "00:00:01,000 --> 00:00:02,000 X1:100 Y1:20",
                Some((1000, 2000)),
            ),
            ("00:00:01,000 > 00:00:02,000", None),
            ("00:00:01,000 --> 00:00:02,000x", None),
            ("00:00:01,000 --> ", None),
            ("at 00:00:01,000 --> 00:00:02,000", None),
        ] {
            assert_eq!(timing(written), wanted, "{written}");
        }
        assert!(is_like_timing(" 00:0x:01 --> "));
        assert!(!is_like_timing("a --> b"));
    }

    #[test]
    fn only_what_would_be_a_mark_is_written_differently() {
        for (words, written) in [
            ("<3 a < b > c & d {x} &c;", "<3 a < b > c & d {x} &c;"),
            ("<i> </B > <sighs>", "&lt;i> &lt;/B > <sighs>"),
            (r"{\an8} {a\b}", r"&#123;\an8} {a\b}"),
            (r"{\ {\an8} <b <i>", r"&#123;\ &#123;\an8} &lt;b &lt;i>"),
            ("&lt; &amp;amp;", "&amp;lt; &amp;amp;amp;"),
        ] {
            let mut out = String::new();
            escape(words, &mut out);
            assert_eq!(out, written);
        }
    }
}
