//! The link that opens a new GitHub issue with a report filled in.

/// The longest link.
///
/// GitHub names no number. Its page on creating issues from a link says only
/// that a link over the server's limit is answered with `414 URI Too Long`
/// (docs.github.com, "Creating an issue", read on 2026-12-25). What it does,
/// tried without an account on the same day: 8363 characters get that answer.
/// Somebody who is not signed in is sent to the sign-in page with the link
/// encoded once more, about 1.6 times as long; that works for a link of 3957
/// characters, while from one of 5668 the report was gone.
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

/// A link of at most `max` characters. A report that does not fit is cut at
/// its end; `file` is where the rest of it can be found.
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
    let mut shown = report.as_str();
    let mut marks = marks_around(shown);
    let mut note = String::new();
    if encoded_len(&block(&marks, shown)) > room {
        note = format!(
            "\nThe report was cut here to fit into a link. \
             Please paste the rest of it from the file {file}.\n"
        );
        let cut = |marks: &str| {
            let around = encoded_len(&block(marks, "")) + encoded_len(&note);
            let shown = fitting(&report, room.saturating_sub(around));
            // Not in the middle of a line, unless that is a very long one.
            let end = shown.rfind('\n').filter(|&end| end >= shown.len() / 2);
            &shown[..end.unwrap_or(shown.len())]
        };
        // Only what is shown counts for the marks, and they take room from it.
        marks = marks_around(cut(&marks_around("")));
        shown = cut(&marks);
    }
    encode(&block(&marks, shown), &mut link);
    encode(&note, &mut link);
    link
}

/// In a code block nothing of a report is taken for markup.
fn block(marks: &str, text: &str) -> String {
    format!("{marks}text\n{text}\n{marks}\n")
}

/// The marks of a block with this text in it: a row of backticks inside must
/// not end the block.
fn marks_around(text: &str) -> String {
    let rows = text.split(|c| c != '`').map(str::len);
    "`".repeat(rows.max().unwrap_or(0).max(2) + 1)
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

    #[test]
    fn a_long_report_is_cut_and_says_so() {
        let lines: Vec<String> = (0..2000)
            .map(|n| format!("{n}: +0x1f <é>::frame"))
            .collect();
        let report = format!("Message: x\n\nBacktrace:\n{}\n", lines.join("\n"));
        for max in [2000, 3500, 8000] {
            let link = new_issue("ama/app", "Crash: x", &report, "x.txt", max);
            assert!(link.len() <= max, "{}", link.len());
            // It is as much as fits.
            assert!(link.len() > max - 100, "{}", link.len());
            let (_, body) = read(&link);
            let (shown, note) = body
                .strip_prefix("```text\n")
                .unwrap()
                .split_once("\n```\n")
                .unwrap();
            // Whole lines from the start.
            assert!(report.starts_with(&format!("{shown}\n")), "{shown}");
            assert!(note.contains("was cut") && note.contains("x.txt"), "{note}");
        }
    }

    #[test]
    fn one_endless_line_is_cut_inside() {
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
        for report in [
            row.clone(),
            format!("Message: {row}\n\nBacktrace:\n{trace}"),
            format!("Message: x\n\nBacktrace:\n{trace}\nLog:\nname={row}\n"),
            format!("{trace}{}", "`x".repeat(2000)),
            "``````` ".repeat(500),
            "🎬".repeat(1000),
            "\n".repeat(3000) + "x",
        ] {
            for max in [1000, 2000, 3500] {
                let link = new_issue("ama/app", &report, &report, "x.txt", max);
                assert!(link.len() <= max, "{} of {max}: {report:.40}", link.len());
                let (_, body) = read(&link);
                let marks = body.split_once("text\n").unwrap().0;
                assert!((3..=MAX_ROW + 1).contains(&marks.len()), "{marks}");
                // The block ends where it should, and nowhere before.
                let inside = &body[marks.len()..];
                let (_, after) = inside.split_once(marks).unwrap();
                let cut = after.starts_with("\n\nThe report was cut");
                assert!(cut || after == "\n", "{after}");
            }
        }
    }

    #[test]
    fn only_what_is_shown_counts_for_the_marks() {
        let report = format!("{}\n{}", "a frame\n".repeat(1000), "`".repeat(50));
        let (_, body) = read(&new_issue("ama/app", "x", &report, "x.txt", 2000));
        assert!(body.starts_with("```text\na frame\n"), "{body}");
        // A row that is shown is cut, and says so.
        let (_, body) = read(&new_issue("ama/app", "x", "a ``````````", "x.txt", 2000));
        assert_eq!(body, "`````````text\na ````````…\n`````````\n");
    }
}
