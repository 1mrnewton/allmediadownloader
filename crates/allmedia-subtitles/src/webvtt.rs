//! Reading WebVTT, by the parser that the W3C text defines step by step.

use std::sync::Arc;

use crate::error::{At, Error, ErrorKind};
use crate::model::{Look, Text, TextBuilder, speaker};
use crate::scan::{Line, Lines, References, decode, digits, has_words, take};
use crate::sink::{Found, LATEST, Sink};

/// `X-TIMESTAMP-MAP`: which moment of the pictures' clock a time in the text
/// is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimestampMap {
    /// A time in the text, in milliseconds.
    pub(crate) local: i64,
    /// The same moment on the clock of MPEG-2, which has 90 000 ticks in a
    /// second and 33 bits.
    pub(crate) mpegts: u64,
}

const MAP: &str = "X-TIMESTAMP-MAP";

/// Reads a whole file, or one piece of a track.
///
/// The map is an error in itself when it cannot be read: a file of its own
/// has no use for it, and only a piece depends on it.
pub(crate) fn read(
    text: &str,
    sink: &mut Sink,
) -> Result<Result<Option<TimestampMap>, Error>, Error> {
    let mut lines = Lines::new(text).peekable();
    let first = lines.next();
    let signature = first.and_then(|line| line.text.strip_prefix("WEBVTT"));
    if !signature.is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return Err(sink.error(At::Line(1), ErrorKind::NotWebVtt));
    }

    let mut map = Ok(None);
    let mut look_for_map = |line: Line<'_>, sink: &Sink| {
        let Some(value) = line.text.trim_start().strip_prefix(MAP) else {
            return false;
        };
        map = match timestamp_map(value) {
            Some(read) => Ok(Some(read)),
            None => Err(sink.error(At::Line(line.number), ErrorKind::InvalidTimestampMap)),
        };
        true
    };

    // The header goes on to the first empty line, or to a cue.
    while let Some(line) = lines.next_if(|line| !line.text.is_empty() && !has_arrow(line)) {
        sink.step(line.text.len() + 1);
        look_for_map(line, sink);
    }

    let mut seen_cue = false;
    while let Some(first) = lines.next() {
        sink.step(first.text.len() + 1);
        if first.text.is_empty() {
            continue;
        }
        let at = At::Line(first.number);
        // The line with the times is the first of a block or the second,
        // behind the name of the cue.
        let timing = if has_arrow(&first) {
            Some(first)
        } else {
            let second = lines.next_if(has_arrow);
            sink.step(second.map_or(0, |line| line.text.len()));
            second
        };
        let Some(timing) = timing else {
            // Some packagers leave an empty line in front of the map.
            let is_known = is_block(first.text, "NOTE")
                || is_block(first.text, "STYLE")
                || is_block(first.text, "REGION")
                || (!seen_cue && look_for_map(first, sink));
            if !is_known {
                sink.leave_out(at);
            }
            while let Some(line) = lines.next_if(|line| !line.text.is_empty() && !has_arrow(line)) {
                sink.step(line.text.len() + 1);
            }
            continue;
        };
        seen_cue = true;

        // The words go on to the next empty line, or to the next cue.
        let mut span: Option<(usize, usize)> = None;
        while let Some(line) = lines.next_if(|line| !line.text.is_empty() && !has_arrow(line)) {
            sink.step(line.text.len() + 1);
            span = Some((span.map_or(line.start, |(start, _)| start), line.end));
        }
        let Some((start, end, settings)) = timings(timing.text) else {
            sink.leave_out(at);
            continue;
        };
        let words = span.map_or("", |(start, end)| &text[start..end]);
        if words.trim().is_empty() && has_words(settings) {
            sink.leave_out(at);
            continue;
        }
        let text = cue_text(words, at, sink)?;
        let cue = Found {
            start: Some(start),
            end: Some(end),
            text,
        };
        sink.add(cue, at)?;
    }
    Ok(map)
}

fn has_arrow(line: &Line<'_>) -> bool {
    line.text.contains("-->")
}

/// Whether a block that begins with this line is one of these, which hold no
/// words to show.
fn is_block(line: &str, name: &str) -> bool {
    line.strip_prefix(name)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// `start --> end`, and what follows: settings for the place on the screen.
fn timings(line: &str) -> Option<(i64, i64, &str)> {
    let mut rest = line.trim_ascii_start();
    let start = timestamp(&mut rest)?;
    rest = rest
        .trim_ascii_start()
        .strip_prefix("-->")?
        .trim_ascii_start();
    let end = timestamp(&mut rest)?;
    Some((start, end, rest))
}

/// `[hours:]minutes:seconds.thousandths`. Hours may have any number of
/// digits, all else has two and three.
fn timestamp(text: &mut &str) -> Option<i64> {
    let two = |text: &mut &str| {
        let number = digits(text)?;
        (number.len() == 2).then(|| number.parse::<i64>().ok())?
    };
    let first = digits(text)?;
    let first_number: i64 = first.parse().ok()?;
    if !take(text, ':') {
        return None;
    }
    let second = two(text)?;
    let (hours, minutes, seconds) =
        if text.starts_with(':') || first.len() != 2 || first_number > 59 {
            if !take(text, ':') {
                return None;
            }
            (first_number, second, two(text)?)
        } else {
            (0, first_number, second)
        };
    if !take(text, '.') {
        return None;
    }
    let thousandths = digits(text)?;
    if thousandths.len() != 3 || minutes > 59 || seconds > 59 {
        return None;
    }
    let time = hours
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000 + seconds * 1000 + thousandths.parse::<i64>().ok()?)?;
    (time <= LATEST).then_some(time)
}

/// What stands behind the name of the map: `=MPEGTS:900000,LOCAL:00:00:00.000`
/// in either order. The text of HLS writes both; without `LOCAL` it can only
/// be the beginning.
fn timestamp_map(value: &str) -> Option<TimestampMap> {
    let value = value.trim_start().strip_prefix('=')?;
    let mut local = 0;
    let mut mpegts = None;
    for part in value.split(',') {
        let part = part.trim();
        if let Some(mut time) = part.strip_prefix("LOCAL:").map(str::trim) {
            local = timestamp(&mut time)?;
            if !time.is_empty() {
                return None;
            }
        } else if let Some(ticks) = part.strip_prefix("MPEGTS:") {
            mpegts = Some(ticks.trim().parse().ok()?);
        }
    }
    mpegts.map(|mpegts| TimestampMap { local, mpegts })
}

/// An element of a cue's text that has not ended yet.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Open {
    Class,
    Italic,
    Bold,
    Underline,
    Ruby,
    RubyText,
    Voice,
    Language,
}

/// Reads the words of a cue, as a file has them and as the samples of an MP4
/// file do. One that has none left because a damaged tag took them is counted.
pub(crate) fn cue_text(raw: &str, at: At, sink: &mut Sink) -> Result<Text, Error> {
    sink.check_length(raw.len(), at)?;
    let mut builder = TextBuilder::default();
    let mut look = Look::default();
    // Each with the look around it, which comes back when it ends.
    let mut open: Vec<(Open, Look)> = Vec::new();
    let mut has_lost_words = false;
    let mut rest = raw;
    while !rest.is_empty() {
        let words = &rest[..rest.find('<').unwrap_or(rest.len())];
        sink.step(words.len());
        decode(words, References::Html, |part| {
            builder.push_str(part, &look)
        });
        rest = &rest[words.len()..];
        let Some(tag) = rest.strip_prefix('<') else {
            break;
        };
        // A tag that does not end takes all there is, and one without its own
        // `>` everything up to that of the next.
        let end = tag.find('>');
        let tag = &tag[..end.unwrap_or(tag.len())];
        has_lost_words |= end.is_none() || tag.contains('<');
        sink.step(2 * tag.len() + 2);
        rest = rest.get(tag.len() + 2..).unwrap_or_default();

        if let Some(name) = tag.strip_prefix('/') {
            end_tag(name, &mut open, &mut look, &mut builder);
            continue;
        }
        let is_space = |character: char| character.is_ascii_whitespace();
        let (names, annotation) = tag.split_once(is_space).unwrap_or((tag, ""));
        let name = names.split('.').next().unwrap_or_default();
        let kind = match name {
            "c" => Open::Class,
            "i" => Open::Italic,
            "b" => Open::Bold,
            "u" => Open::Underline,
            "ruby" => Open::Ruby,
            "rt" if matches!(open.last(), Some((Open::Ruby, _))) => Open::RubyText,
            "v" => Open::Voice,
            "lang" => Open::Language,
            // A time for karaoke, or nothing that is known.
            _ => continue,
        };
        let limit = sink.limits.max_depth;
        if open.len() >= limit {
            return Err(sink.error(at, ErrorKind::TooDeep { limit }));
        }
        open.push((kind.clone(), look.clone()));
        match kind {
            Open::Italic => look.style.italic = true,
            Open::Bold => look.style.bold = true,
            Open::Underline => look.style.underline = true,
            Open::Voice => look.speaker = voice(annotation),
            // How a word is read, which stands above it on the screen.
            Open::RubyText => builder.push('(', &look),
            Open::Class | Open::Ruby | Open::Language => {}
        }
    }
    while let Some((kind, _)) = open.pop() {
        if kind == Open::RubyText {
            builder.push(')', &look);
        }
    }
    let text = builder.finish();
    if has_lost_words && text.is_empty() {
        sink.leave_out(at);
    }
    Ok(text)
}

fn voice(annotation: &str) -> Option<Arc<str>> {
    let mut name = String::new();
    decode(annotation, References::Html, |part| name.push_str(part));
    speaker(&name)
}

/// Ends the innermost element if it is the one named. Any other end tag means
/// nothing, except that the end of a ruby also ends the text above it.
fn end_tag(name: &str, open: &mut Vec<(Open, Look)>, look: &mut Look, builder: &mut TextBuilder) {
    let Some((innermost, _)) = open.last() else {
        return;
    };
    let count = match (name, innermost) {
        ("c", Open::Class)
        | ("i", Open::Italic)
        | ("b", Open::Bold)
        | ("u", Open::Underline)
        | ("ruby", Open::Ruby)
        | ("rt", Open::RubyText)
        | ("v", Open::Voice)
        | ("lang", Open::Language) => 1,
        ("ruby", Open::RubyText) => 2,
        _ => 0,
    };
    for _ in 0..count {
        if let Some((kind, before)) = open.pop() {
            if kind == Open::RubyText {
                builder.push(')', look);
            }
            *look = before;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (written, wanted) in [
            ("00:00.000", Some(0)),
            ("01:02.003", Some(62_003)),
            ("01:02:03.004", Some(3_723_004)),
            ("1:02:03.004", Some(3_723_004)),
            ("499617:45:26.900", Some(1_798_623_926_900)),
            // The first of two numbers is minutes, so it has two digits.
            ("1:02.003", None),
            ("60:02.003", None),
            ("00:60.000", None),
            ("00:60:00.000", None),
            ("00:00:60.000", None),
            ("00:00.00", None),
            ("00:00.0000", None),
            ("00:00,000", None),
            ("00:00", None),
            ("-00:01.000", None),
            ("99999999999999999:00:00.000", None),
            ("999999999999:00:00.000", None),
        ] {
            assert_eq!(timestamp(&mut { written }), wanted, "{written}");
        }
    }

    #[test]
    fn maps() {
        let map = |local, mpegts| Some(TimestampMap { local, mpegts });
        for (written, wanted) in [
            ("=MPEGTS:900000,LOCAL:00:00:00.000", map(0, 900_000)),
            (
                "=LOCAL:00:00:01.500,MPEGTS:8589934591",
                map(1500, 8_589_934_591),
            ),
            (" = LOCAL: 00:01.000 , MPEGTS: 7", map(1000, 7)),
            ("=MPEGTS:7", map(0, 7)),
            ("=LOCAL:00:00:00.000", None),
            ("=MPEGTS:-1,LOCAL:00:00:00.000", None),
            ("=MPEGTS:1,LOCAL:00:00:00.000x", None),
            ("=MPEGTS:1,LOCAL:0", None),
            ("", None),
        ] {
            assert_eq!(timestamp_map(written), wanted, "{written}");
        }
    }
}
