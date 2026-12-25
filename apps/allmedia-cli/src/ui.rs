//! Terminal progress output.

use std::io::Write;

use allmedia_core::JobProgress;

/// `1536` → `1.5 KiB`.
pub(crate) fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// `75` → `1:15`, `3725` → `1:02:05`.
pub(crate) fn duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Text from a site on one line, without the control characters that could
/// drive the terminal.
pub(crate) fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The core's words for a failure as a sentence: they start with a small
/// letter and have no full stop.
pub(crate) fn sentence(words: &str) -> String {
    let words = one_line(words);
    let mut letters = words.chars();
    match letters.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), letters.as_str()),
        None => String::new(),
    }
}

/// One status line. A live one redraws in place on a terminal; otherwise it
/// prints a new line each time (for files, CI and `-v`).
pub(crate) fn draw(p: &JobProgress, live: bool) {
    let percent = match p.total {
        None => "   ?  ".to_owned(),
        Some(0) => "100.0%".to_owned(),
        Some(t) => format!("{:5.1}%", (p.downloaded as f64 / t as f64).min(1.0) * 100.0),
    };
    let size = match p.total {
        Some(t) => format!("{} / {}", bytes(p.downloaded), bytes(t)),
        None => bytes(p.downloaded),
    };
    let eta = p
        .eta_secs
        .map_or(String::new(), |s| format!("  ETA {}", duration(s)));
    let line = format!(
        "{percent}  {size}  {}/s  {} conn{eta}",
        bytes(p.speed),
        p.connections
    );
    let mut err = std::io::stderr().lock();
    if live {
        // \r + clear-to-end-of-line, so a shorter line leaves no leftovers.
        let _ = write!(err, "\r{line}\x1b[K");
    } else {
        let _ = writeln!(err, "{line}");
    }
    let _ = err.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5.0 GiB");
        assert_eq!(duration(75), "1:15");
        assert_eq!(duration(3725), "1:02:05");
        assert_eq!(one_line(" a\n b\u{1b}[2J\t"), "a b [2J");
        assert_eq!(sentence("it is a\nstream"), "It is a stream.");
    }
}
