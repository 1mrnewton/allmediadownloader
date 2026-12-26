//! The link that opens a new GitHub issue with a report filled in.

use super::report::{LOG, TRACE};

/// The longest link.
///
/// GitHub names no number. Its page on creating issues from a link says only
/// that a link over the server's limit is answered with `414 URI Too Long`
/// (docs.github.com, "Creating an issue", read on 2026-12-25). What it does,
/// tried without an account on the same day: 8363 characters get that answer.
/// Somebody who is not signed in is sent to the sign-in page with the link
/// encoded once more, about 1.6 times as long; that works for a link of 3957
/// characters, while from one of 5668 the report was gone. A link of 3500 in
/// which everything is encoded arrives there whole (tried on 2026-12-26).
///
/// Windows: `INTERNET_MAX_URL_LENGTH` is 2083, and what opens a link there
/// has been seen to cut a longer one without a word (learn.microsoft.com,
/// "URL Length Limits", read on 2026-12-25).
pub(super) const MAX_LINK: usize = if cfg!(windows) { 2000 } else { 3500 };

/// The longest title, encoded.
const MAX_TITLE: usize = 500;

/// The longest row of backticks that is shown. The marks around the report have
/// one more, and a backtick takes three characters in a link: without an end to
/// it they could take all of the room.
const MAX_ROW: usize = 8;

/// The longest line of a backtrace or a log in a report that does not fit,
/// encoded. The name of a generic function can be endless.
const MAX_LINE: usize = 300;

/// A link of at most `max` characters. Of a report that does not fit, the
/// middle is left out; `file` is where all of it can be found.
pub(super) fn new_issue(
    repository: &str,
    title: &str,
    report: &str,
    file: &str,
    max: usize,
) -> String {
    let repository = repository
        .strip_prefix("https://github.com/")
        .unwrap_or(repository)
        .trim_end_matches('/');
    let mut link = format!("https://github.com/{repository}/issues/new?title=");
    encode(fitting(title, MAX_TITLE), &mut link);
    link.push_str("&body=");

    let room = max.saturating_sub(link.len());
    let report = with_short_rows(report.trim_end());
    let whole = block(&report);
    if encoded_len(&whole) <= room {
        encode(&whole, &mut link);
        return link;
    }
    let note = format!(
        "\nThis is not all of the report: a link has no room for it. \
         Please attach the file {file}, which has the rest.\n"
    );
    // The marks may be longer than those of an empty block.
    let around = encoded_len(&block("")) + 6 * (MAX_ROW - 2) + encoded_len(&note);
    let shown = shortened(&report, room.saturating_sub(around));
    encode(&block(shown.trim_end()), &mut link);
    encode(&note, &mut link);
    link
}

/// As much of the report as takes at most `room` encoded. What happened comes
/// first, then the end of the log and both ends of the backtrace.
fn shortened(report: &str, room: usize) -> String {
    let [facts, trace, log] = parts(report);
    let (trace, log) = (with_short_lines(trace), with_short_lines(log));
    let (all_trace, all_log) = (encoded_len(&trace), encoded_len(&log));

    // Each has its share, and what the others do not need of theirs.
    let facts = without_end(
        facts,
        room.saturating_sub(all_trace + all_log).max(room / 2),
    );
    let room = room.saturating_sub(encoded_len(&facts));
    let for_log = room.saturating_sub(all_trace).max(room / 3);
    let log = without_middle(&log, for_log, encoded_len(LOG));
    let room = room.saturating_sub(encoded_len(&log));
    // The panic is at the start, and `main` at the end.
    let trace = without_middle(&trace, room, room / 4 * 3);
    [facts, trace, log].concat()
}

/// The facts, the backtrace and the log. What a report does not have is empty.
fn parts(report: &str) -> [&str; 3] {
    let trace = report.find(TRACE).unwrap_or(report.len());
    let log = report[trace..].rfind(LOG);
    let log = log.map_or(report.len(), |log| trace + log);
    [&report[..trace], &report[trace..log], &report[log..]]
}

/// The text with `…` for what takes more than `room`.
fn without_end(text: &str, room: usize) -> String {
    if encoded_len(text) <= room {
        return text.to_owned();
    }
    const CUT: &str = "…\n";
    let room = room.saturating_sub(encoded_len(CUT));
    format!("{}{CUT}", fitting(text, room))
}

/// The text without the lines in its middle that are too much for `room`. The
/// lines before them take at most `start` of it.
fn without_middle(text: &str, room: usize, start: usize) -> String {
    if encoded_len(text) <= room {
        return text.to_owned();
    }
    let gap = |lines: usize| format!("(lines left out here: {lines})\n");
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let Some(room) = room.checked_sub(encoded_len(&gap(lines.len()))) else {
        return String::new();
    };
    let (first, taken) = fitting_lines(lines.iter(), start.min(room));
    let (first, rest) = lines.split_at(first);
    let (last, _) = fitting_lines(rest.iter().rev(), room - taken);
    let (middle, last) = rest.split_at(rest.len() - last);
    [first.concat(), gap(middle.len()), last.concat()].concat()
}

/// How many of the lines fit into `room`, and how much of it they take.
fn fitting_lines<'a>(lines: impl Iterator<Item = &'a &'a str>, room: usize) -> (usize, usize) {
    let (mut count, mut taken) = (0, 0);
    for line in lines {
        let len = encoded_len(line);
        if taken + len > room {
            break;
        }
        count += 1;
        taken += len;
    }
    (count, taken)
}

/// The text with `…` for what a line has beyond [`MAX_LINE`].
fn with_short_lines(text: &str) -> String {
    let lines = text.split_inclusive('\n');
    lines.map(|line| without_end(line, MAX_LINE)).collect()
}

/// In a code block nothing of a report is taken for markup. A row of backticks
/// inside must not end it, so the marks around it have one more.
fn block(text: &str) -> String {
    let rows = text.split(|c| c != '`').map(str::len);
    let marks = "`".repeat(rows.max().unwrap_or(0).max(2) + 1);
    format!("{marks}text\n{text}\n{marks}\n")
}

/// The text with `…` for what a row of backticks has beyond [`MAX_ROW`].
fn with_short_rows(text: &str) -> String {
    let mut row = 0;
    let shorter = text.chars().filter_map(|c| {
        row = if c == '`' { row + 1 } else { 0 };
        match row {
            0..=MAX_ROW => Some(c),
            _ => (row == MAX_ROW + 1).then_some('…'),
        }
    });
    shorter.collect()
}

/// As much from the start of the text as takes at most `room` encoded.
fn fitting(text: &str, room: usize) -> &str {
    let mut taken = 0;
    let end = text.char_indices().find_map(|(at, c)| {
        taken += char_len(c);
        (taken > room).then_some(at)
    });
    &text[..end.unwrap_or(text.len())]
}

fn encoded_len(text: &str) -> usize {
    text.chars().map(char_len).sum()
}

fn char_len(c: char) -> usize {
    if stays(c) { 1 } else { 3 * c.len_utf8() }
}

/// What a query may hold as it is. A space is one character too, a `+`.
fn stays(c: char) -> bool {
    c.is_ascii_alphanumeric() || " -._~/:,()".contains(c)
}

fn encode(text: &str, out: &mut String) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    for c in text.chars() {
        if c == ' ' {
            out.push('+');
        } else if stays(c) {
            out.push(c);
        } else {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                out.push('%');
                out.push(char::from(DIGITS[usize::from(byte >> 4)]));
                out.push(char::from(DIGITS[usize::from(byte & 15)]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::*;

    /// The title and the body that GitHub's form gets.
    fn read(link: &str) -> (String, String) {
        let url = Url::parse(link).unwrap();
        // A parser finds nothing in it that had to be encoded.
        assert_eq!(url.as_str(), link);
        assert_eq!(url.host_str(), Some("github.com"));
        assert_eq!(url.path(), "/ama/app/issues/new");
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        let [(title, a), (body, b)] = &pairs[..] else {
            panic!("{pairs:?}");
        };
        assert_eq!((title.as_str(), body.as_str()), ("title", "body"));
        (a.clone(), b.clone())
    }

    #[test]
    fn a_report_that_fits_is_all_there() {
        let report = "Message: 100% & é=ß + \"<b>\" #1 日本 🎬;\n\nBacktrace:\n1: a::b\t\\x\n";
        for repository in [
            "ama/app",
            "https://github.com/ama/app",
            "https://github.com/ama/app/",
        ] {
            let link = new_issue(repository, "Crash: a+b & c", report, "x.txt", MAX_LINK);
            let (title, body) = read(&link);
            assert_eq!(title, "Crash: a+b & c");
            assert_eq!(body, format!("```text\n{}\n```\n", report.trim_end()));
        }
    }

    /// The part of the body in its code block, and what is below it.
    fn shown(body: &str) -> (&str, &str) {
        let marks = body.split_once("text\n").unwrap().0;
        let inside = &body[marks.len() + "text\n".len()..];
        // The block ends where it should, and nowhere before.
        let (shown, note) = inside.split_once(&format!("\n{marks}\n")).unwrap();
        assert!(!shown.contains(marks), "{body}");
        (shown, note)
    }

    fn a_report(message: &str, frames: usize, log: usize) -> String {
        let frame = |n| format!("{n}: +0x{n}f <é>::frame\n");
        let line = |n| format!("2026-12-25T09:55:19.123Z INFO  allmedia_core::actor line n={n}\n");
        let frames: String = (0..frames).map(frame).collect();
        let log: String = (0..log).map(line).collect();
        format!("An App 1.2.3 crash report\n\nMessage: {message}\n{TRACE}{frames}{LOG}{log}")
    }

    #[test]
    fn a_long_report_loses_the_middle_of_its_backtrace() {
        let report = a_report("x", 2000, 5);
        for max in [2000, 3500, 8000] {
            let link = new_issue("ama/app", "Crash: x", &report, "x.txt", max);
            assert!(link.len() <= max, "{}", link.len());
            // It is about as much as fits.
            assert!(link.len() > max - 150, "{}", link.len());
            let (_, body) = read(&link);
            let (shown, note) = shown(&body);
            let (start, rest) = shown.split_once("(lines left out here: ").unwrap();
            let (gone, end) = rest.split_once(")\n").unwrap();
            // Whole lines, and every one is there or counted.
            let gone: usize = gone.parse().unwrap();
            assert_eq!(report.lines().count(), shown.lines().count() - 1 + gone);
            assert!(report.starts_with(start), "{start}");
            assert!(start.ends_with("::frame\n"), "{start}");
            assert!(report.trim_end().ends_with(end), "{end}");
            // The last frames are in it, and all of the log.
            assert!(end.contains(&format!("1999: +0x1999f <é>::frame\n{LOG}")));
            assert!(end.ends_with("line n=4"), "{end}");
            assert!(start.len() > end.split_once(LOG).unwrap().0.len());
            assert!(
                note.contains("not all of the report") && note.contains("the file x.txt"),
                "{note}"
            );
        }
    }

    #[test]
    fn a_long_log_loses_its_older_lines() {
        for frames in [3, 300] {
            let report = a_report("x", frames, 40);
            let (_, body) = read(&new_issue("ama/app", "x", &report, "x.txt", 2000));
            let (shown, _) = shown(&body);
            let (before, log) = shown.split_once(LOG).unwrap();
            assert!(log.starts_with("(lines left out here: "), "{log}");
            assert!(log.ends_with("line n=39"), "{log}");
            // One does not take all of the room from the other.
            assert!(log.lines().count() > 4, "{shown}");
            assert!(
                before.matches("::frame").count() >= frames.min(8),
                "{shown}"
            );
            assert_eq!(before.contains("left out"), frames > 3, "{shown}");
        }
    }

    #[test]
    fn a_long_message_leaves_room_for_the_rest() {
        let report = a_report(&"日本 ".repeat(1000), 100, 40);
        for max in [2000, 3500] {
            let link = new_issue("ama/app", "x", &report, "x.txt", max);
            assert!(link.len() <= max, "{}", link.len());
            let (_, body) = read(&link);
            let (shown, _) = shown(&body);
            assert!(shown.contains(&format!("…\n{TRACE}0: ")), "{shown}");
            assert!(shown.contains("::frame\n(lines left"), "{shown}");
            assert!(shown.ends_with("line n=39"), "{shown}");
        }
        // Alone it may take all of it.
        let report = report.split_once(TRACE).unwrap().0;
        let link = new_issue("ama/app", "x", report, "x.txt", 3500);
        assert!((3400..=3500).contains(&link.len()), "{}", link.len());
    }

    #[test]
    fn an_endless_line_is_cut_inside() {
        let name = "<é>".repeat(5000);
        let report = format!("Message: x\n{TRACE}0: {name}\n1: next\n{LOG}{name}\nlast\n");
        let (_, body) = read(&new_issue("ama/app", "x", &report, "x.txt", 2000));
        let (shown, note) = shown(&body);
        assert!(
            shown.contains("<é…\n1: next\n") || shown.contains("<é>…\n1: next\n"),
            "{shown}"
        );
        assert!(shown.ends_with("…\nlast"), "{shown}");
        assert!(!shown.contains("left out"), "{shown}");
        assert!(note.contains("x.txt"), "{note}");

        let report = "é".repeat(10_000);
        let link = new_issue("ama/app", &report, &report, "x.txt", 2000);
        assert!((1900..=2000).contains(&link.len()), "{}", link.len());
        let (title, body) = read(&link);
        assert_eq!(title, "é".repeat(MAX_TITLE / 6));
        assert!(body.starts_with("```text\né"), "{body}");
        // No room at all is no reason to panic.
        read(&new_issue("ama/app", "x", &report, "x.txt", 0));
    }

    #[test]
    fn a_report_cannot_leave_its_code_block() {
        let report = "a\n```\n@everyone <img>\n````\nb";
        let (_, body) = read(&new_issue("ama/app", "x", report, "x.txt", MAX_LINK));
        assert_eq!(body, format!("`````text\n{report}\n`````\n"));
    }

    #[test]
    fn no_report_makes_a_link_too_long() {
        let row = "`".repeat(2000);
        let trace = "1: +0x1f a::b\n".repeat(500);
        // Each character takes a different room of its own.
        let hostile = [
            "`", "🎬", "日本", "é", "\u{202e}", "%&+#", "<>\"", "\n", "x",
        ];
        let mut reports = vec![
            row.clone(),
            format!("Message: {row}\n{TRACE}{trace}"),
            format!("Message: x\n{TRACE}{trace}{LOG}name={row}\n"),
            format!("{trace}{}", "`x".repeat(2000)),
            "``````` ".repeat(500),
            "\n".repeat(3000) + "x",
            // The parts in another order, and more than once.
            format!("{LOG}{trace}{TRACE}{trace}{LOG}{trace}{TRACE}"),
        ];
        for part in hostile {
            for times in [1, 40, 400, 4000] {
                let text = part.repeat(times);
                let lines = format!("{text}\n").repeat(4000 / times);
                reports.push(text.clone());
                reports.push(format!("Message: {text}\n{TRACE}{lines}{LOG}{lines}"));
                reports.push(format!("Message: x\n{TRACE}{lines}"));
                reports.push(format!("Message: {lines}{TRACE}1: x\n{LOG}{text}\n"));
            }
        }
        for report in &reports {
            for max in [1000, 2000, 3500] {
                let link = new_issue("ama/app", report, report, "x.txt", max);
                assert!(link.len() <= max, "{} of {max}: {report:.40}", link.len());
                let (_, body) = read(&link);
                let marks = body.split_once("text\n").unwrap().0;
                assert!((3..=MAX_ROW + 1).contains(&marks.len()), "{marks}");
                let (_, note) = shown(&body);
                assert!(
                    note.is_empty() || note.starts_with("\nThis is not all"),
                    "{note}"
                );
            }
        }
    }

    #[test]
    fn only_what_is_shown_counts_for_the_marks() {
        let report = a_report("x", 1000, 1).replace("500: ", &"`".repeat(50));
        let (_, body) = read(&new_issue("ama/app", "x", &report, "x.txt", 2000));
        assert!(body.starts_with("```text\nAn App"), "{body}");
        // A row that is shown is cut, and says so.
        let (_, body) = read(&new_issue("ama/app", "x", "a ``````````", "x.txt", 2000));
        assert_eq!(body, "`````````text\na ````````…\n`````````\n");
    }
}
