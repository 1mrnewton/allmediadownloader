//! Reading SRT. Nobody ever wrote down what it is, so this goes by the files
//! there are: the lines with two times are the one thing they all have, and
//! everything else is found from those.

use crate::error::{At, Error, ErrorKind};
use crate::model::{Look, Style, Text, TextBuilder};
use crate::scan::{Line, Lines, References, decode, digits, has_words, reference, take};
use crate::sink::{Found, LATEST, Sink};

/// Where the file has the numbers of its cues, by the last one that was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Numbers {
    /// There has been no cue yet.
    Unknown,
    /// No cue had one so far.
    None,
    /// Right above the times.
    Above,
    /// With empty lines between them and the times.
    Apart,
}

/// The last line of words before the one that is looked at.
#[derive(Debug, Clone, Copy)]
struct Last {
    start: usize,
    /// Its number, when it is nothing else.
    number: Option<u64>,
    /// How many digits it has, when it is them and one other sign.
    damaged_digits: Option<usize>,
    /// Whether an empty line is in front of it, or the file begins with it.
    after_blank: bool,
    /// Whether the cue it is in has no words in front of it.
    is_first: bool,
    /// Whether nothing is between it and the line that is looked at.
    is_next: bool,
}

/// A cue whose words are being looked for.
#[derive(Debug, Clone, Copy)]
struct Open {
    at: At,
    /// None when the times cannot be read. The words are then left out too.
    times: Option<(i64, i64)>,
    /// Whether words stand in the line with the times.
    has_words_beside: bool,
    /// Where the words begin.
    words: usize,
}

pub(crate) fn read(text: &str, sink: &mut Sink) -> Result<(), Error> {
    let mut open: Option<Open> = None;
    let mut last: Option<Last> = None;
    let mut numbers = Numbers::Unknown;
    // The number of the cue before, by its own or counted on.
    let mut number = 0_u64;
    // The number that was last taken for words. If the next one goes on from
    // it, it was none.
    let mut passed_over = None;
    let mut has_begun = false;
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
        if !has_begun {
            has_begun = true;
            first_words = line.number;
        }
        // A line with nothing but a number, and whether that is one that could
        // come next.
        let numbered = last.and_then(|last| {
            let own = last.number?;
            // None has more than 18 digits, so there is always a next one.
            let goes_on = own == number + 1 || passed_over.is_some_and(|passed| own == passed + 1);
            Some((last, own, goes_on))
        });
        let timing = timing_and_rest(line.text);
        let times = timing.map(|(start, end, _)| (start, end));
        let begins_cue = times.is_some()
            || is_like_timing(line.text)
            || numbered.is_some_and(|(last, _, goes_on)| {
                // What is behind the number of a cue should have been times.
                let is_number = last.after_blank && goes_on;
                match numbers {
                    _ if last.is_next && line.text.contains("-->") => true,
                    Numbers::None => false,
                    Numbers::Unknown | Numbers::Above => last.is_next && is_number,
                    Numbers::Apart => is_number && !last.is_first,
                }
            });
        if !begins_cue {
            last = Some(Last {
                start: line.start,
                number: plain_number(&line),
                damaged_digits: damaged_digits(&line),
                after_blank,
                is_first: last.is_none(),
                is_next: true,
            });
            after_blank = false;
            continue;
        }

        // A number right above is that of this cue. One further up may be the
        // words of the cue before, or the end of them.
        let own = numbered.filter(|(last, _, goes_on)| {
            last.is_next
                || match numbers {
                    // Nothing in front of the first cue is words.
                    Numbers::Unknown => true,
                    Numbers::None => last.after_blank && !last.is_first && *goes_on,
                    Numbers::Above | Numbers::Apart => match (last.after_blank, last.is_first) {
                        (true, true) => numbers == Numbers::Apart || *goes_on,
                        // Nobody leaves a number alone between empty lines.
                        (true, false) => true,
                        (false, true) => false,
                        (false, false) => *goes_on,
                    },
                }
        });
        // One byte of the number may be damaged. Where all others have theirs,
        // it is no word of the cue before.
        let own = own.or_else(|| {
            let last = last.filter(|last| last.after_blank)?;
            let next = number + 1;
            let is_near = last.damaged_digits? <= next.to_string().len();
            let is_in_place = match numbers {
                Numbers::Unknown | Numbers::None => false,
                Numbers::Above => last.is_next,
                Numbers::Apart => last.is_next || !last.is_first,
            };
            (is_near && is_in_place).then_some((last, next, true))
        });
        let end = own.map_or(line.start, |(own, ..)| own.start);
        finish(text, open.take(), end, sink)?;
        (numbers, number, passed_over) = match own {
            Some((last, own, _)) if last.is_next => (Numbers::Above, own, None),
            Some((_, own, _)) => (Numbers::Apart, own, None),
            None => (
                match numbers {
                    Numbers::Unknown => Numbers::None,
                    known => known,
                },
                number + 1,
                numbered.map(|(_, passed, _)| passed),
            ),
        };
        open = Some(Open {
            at: At::Line(line.number),
            times,
            has_words_beside: timing.is_some_and(|(.., rest)| has_words(rest)),
            words: line.end,
        });
        last = None;
        after_blank = false;
    }
    if has_begun && open.is_none() {
        return Err(sink.error(At::Line(first_words), ErrorKind::NotSrt));
    }
    finish(text, open, text.len(), sink)
}

/// Adds the cue whose words end at `end`.
fn finish(text: &str, open: Option<Open>, end: usize, sink: &mut Sink) -> Result<(), Error> {
    let Some(open) = open else {
        return Ok(());
    };
    let at = open.at;
    let words = text[open.words..end].trim();
    let is_readable = !(open.has_words_beside && words.is_empty());
    let Some((start, stop)) = open.times.filter(|_| is_readable) else {
        sink.leave_out(at);
        return Ok(());
    };
    let cue = Found {
        start: Some(start),
        end: Some(stop),
        text: cue_text(words, at, sink)?,
    };
    sink.add(cue, at)
}

fn plain_number(line: &Line<'_>) -> Option<u64> {
    // Files that were put together from several have marks in the middle.
    let mut rest = line.text.trim_start_matches('\u{feff}').trim();
    let number = digits(&mut rest)?.parse().ok()?;
    rest.is_empty().then_some(number)
}

/// How many digits a line has that is a number but for one sign.
fn damaged_digits(line: &Line<'_>) -> Option<usize> {
    let line = line.text.trim_start_matches('\u{feff}').trim();
    let digits = line.bytes().filter(u8::is_ascii_digit).count();
    let mut others = line.chars().filter(|sign| !sign.is_ascii_digit());
    (others.next().is_some() && others.next().is_none()).then_some(digits)
}

/// Whether a line was meant to have two times, readable or not.
fn is_like_timing(line: &str) -> bool {
    let line = line.trim_start_matches('\u{feff}').trim_start();
    let is_whole = |time: Time| time.has_hours && time.has_thousandths;
    // With an arrow, one whole time on either side is enough. The other may be
    // damaged from its first character on.
    if line.contains("->") && has_time(line, is_whole) {
        return true;
    }
    line.starts_with(|first: char| first.is_ascii_digit() || first == '-')
        && (line.contains("-->") || has_two_times(line))
}

/// Whether a line begins with hours, minutes, seconds and thousandths and has
/// another time with hours further on. Then only the arrow is damaged. Words
/// have times too, `10:30 - 11:00` or `2:01:39`, but not like this.
fn has_two_times(line: &str) -> bool {
    let mut rest = line;
    clock(&mut rest).is_some_and(|time| time.has_hours && time.has_thousandths)
        && has_time(rest, |time| time.has_hours)
}

/// Whether a time like this is anywhere in a line.
fn has_time(line: &str, is_wanted: impl Fn(Time) -> bool) -> bool {
    let mut rest = line;
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        rest = &rest[at..];
        if clock(&mut { rest }).is_some_and(&is_wanted) {
            return true;
        }
        rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    false
}

/// `start --> end`, with whatever space, and an arrow of any length. Behind it
/// may stand a place on the screen.
fn timing(line: &str) -> Option<(i64, i64)> {
    timing_and_rest(line).map(|(start, end, _)| (start, end))
}

fn timing_and_rest(line: &str) -> Option<(i64, i64, &str)> {
    let mut rest = line.trim_start_matches('\u{feff}').trim_start();
    let start = time(&mut rest)?;
    rest = rest.trim_start();
    let arrow = rest.trim_start_matches('-');
    if arrow.len() == rest.len() {
        return None;
    }
    rest = arrow.strip_prefix('>')?.trim_start();
    let end = time(&mut rest)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some((start, end, rest))
}

fn time(text: &mut &str) -> Option<i64> {
    clock(text).map(|time| time.millis)
}

/// A time, and what of it is written.
#[derive(Debug, Clone, Copy)]
struct Time {
    millis: i64,
    has_hours: bool,
    has_thousandths: bool,
}

/// `hours:minutes:seconds,thousandths`. Files leave the hours out, or the
/// thousandths, write a dot, put in spaces, and have a second 60.
fn clock(text: &mut &str) -> Option<Time> {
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
    let mut has_thousandths = false;
    if take(&mut behind, ',') || take(&mut behind, '.') {
        behind = behind.trim_start();
        let digits = digits(&mut behind)?;
        for place in 0..3 {
            let digit = digits.as_bytes().get(place).map_or(0, |digit| digit - b'0');
            thousandths = thousandths * 10 + i64::from(digit);
        }
        *text = behind;
        has_thousandths = true;
    }
    let millis = seconds.checked_mul(1000)?.checked_add(thousandths)?;
    (millis <= LATEST).then_some(Time {
        millis,
        has_hours: count == 3,
        has_thousandths,
    })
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

/// Writes the finished words of a cue, marks included, so that no line of them
/// is taken for the times of another cue. A mark can stand in the middle of a
/// number, so only the line as it is written can tell.
pub(crate) fn hide_times(words: &str, out: &mut String) {
    for line in words.split_inclusive('\n') {
        // No mark ends in an arrow, so each one is a part of the words.
        let has_arrow = line.contains("-->") || timing(line).is_some() || is_like_timing(line);
        let hidden = if has_arrow {
            line.replace("->", "-&gt;")
        } else {
            line.to_owned()
        };
        // Without an arrow it takes two times, of which the line begins with
        // the first. Without its first digit that is none.
        let time = hidden.len() - hidden.trim_start_matches('\u{feff}').trim_start().len();
        match hidden.as_bytes().get(time) {
            Some(digit) if is_like_timing(&hidden) => {
                out.push_str(&hidden[..time]);
                out.push_str("&#");
                out.push_str(&digit.to_string());
                out.push(';');
                out.push_str(&hidden[time + 1..]);
            }
            _ => out.push_str(&hidden),
        }
    }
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
        for (line, wanted) in [
            ("00:00:40,000 00:00:41,000", true),
            ("0:00:40.5 -- >0:00:41", true),
            ("00:00:40,000 –> 00:00:41,000", true),
            ("00:00:40,000 x 1 23 00:00:41,000 X1:5", true),
            ("00:00:40,000 00:00", false),
            ("00:00:40,000", false),
            ("10:30 - 11:00 News", false),
            ("1:23.456 1:24.012", false),
            ("2:01:39 2:02:57", false),
            ("at 00:00:40,000 00:00:41,000", false),
            ("x0:00:40,000 --> 00:00:41,000", true),
            (":00:40,000 --> 00:00:41,000", true),
            ("\u{fffd}0:00:40,000 -> 00:00:41,000", true),
            ("00:00:40,000 --> x", true),
            ("at 10:30 --> 11:00", false),
            ("at 0:10:30 --> 0:11:00", false),
        ] {
            assert_eq!(is_like_timing(line), wanted, "{line}");
        }
    }

    #[test]
    fn times_in_the_words_are_hidden() {
        for (words, written) in [
            ("00:00:01,000 00:00:02,000", "&#48;0:00:01,000 00:00:02,000"),
            (
                "a\n9:00:01,5 9:00:02\n10:30",
                "a\n&#57;:00:01,5 9:00:02\n10:30",
            ),
            (
                "1<b>00:00:01,000 -> x</b>\na -> b",
                "1<b>00:00:01,000 -&gt; x</b>\na -> b",
            ),
            (
                "\u{feff} 00:00:01,000 -> 00:00:02,000",
                "\u{feff} &#48;0:00:01,000 -&gt; 00:00:02,000",
            ),
            ("-00:00:01 --> x", "-00:00:01 --&gt; x"),
        ] {
            let mut out = String::new();
            hide_times(words, &mut out);
            assert_eq!(out, written);
        }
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
