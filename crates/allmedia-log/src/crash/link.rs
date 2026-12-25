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

    // In a code block nothing of a report is taken for markup. A row of
    // backticks inside it must not end the block.
    let fence = "`".repeat(longest_row(report).max(2) + 1);
    let report = report.trim_end();
    let around = encoded_len(&format!("{fence}text\n\n{fence}\n"));
    let room = max.saturating_sub(link.len() + around);
    let (shown, note) = if encoded_len(report) <= room {
        (report, String::new())
    } else {
        let note = format!(
            "\nThe report was cut here to fit into a link. \
             Please paste the rest of it from the file {file}.\n"
        );
        let shown = fitting(report, room.saturating_sub(encoded_len(&note)));
        // Not in the middle of a line, unless that is a very long one.
        let end = shown.rfind('\n').filter(|&end| end >= shown.len() / 2);
        (&shown[..end.unwrap_or(shown.len())], note)
    };
    encode(&format!("{fence}text\n{shown}\n{fence}\n{note}"), &mut link);
    link
}

fn longest_row(text: &str) -> usize {
    text.split(|c| c != '`').map(str::len).max().unwrap_or(0)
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
}
