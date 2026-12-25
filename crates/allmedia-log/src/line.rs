//! One event as one line of text.

use std::{
    fmt::{self, Write},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tracing::{
    Event,
    field::{Field, Visit},
};

/// A longer line is cut, so that one event cannot fill the file.
const MAX_LINE: usize = 8 * 1024;

/// The event's line, its line break included.
pub(crate) fn line(event: &Event<'_>, now: SystemTime) -> String {
    let meta = event.metadata();
    let mut parts = Parts::default();
    event.record(&mut parts);

    let mut text = String::with_capacity(160);
    // Writing to a string fails only if a value's own formatting does; the
    // line then ends early.
    let _ = write!(
        text,
        "{} {:<5} {}",
        Utc(now),
        meta.level().as_str(),
        meta.target()
    );
    if !parts.message.is_empty() {
        let _ = write!(text, " {}", parts.message);
    }
    text.push_str(&parts.fields);

    // Links are cut before line breaks are escaped: a break ends a link.
    let mut line = one_line(&without_link_secrets(&text));
    if line.len() > MAX_LINE {
        let end = (0..=MAX_LINE).rev().find(|&i| line.is_char_boundary(i));
        line.truncate(end.unwrap_or(0));
        line.push('…');
    }
    line.push('\n');
    line
}

/// The message, and the other fields as ` name=value`.
#[derive(Default)]
struct Parts {
    message: String,
    fields: String,
}

impl Parts {
    fn add(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
            return;
        }
        let _ = write!(self.fields, " {}=", field.name());
        // Already quoted values (debug strings) stay as they are.
        if value.is_empty() || (value.contains(char::is_whitespace) && !value.starts_with('"')) {
            let _ = write!(self.fields, "\"{value}\"");
        } else {
            self.fields.push_str(value);
        }
    }
}

impl Visit for Parts {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.add(field, value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let mut text = String::new();
        let _ = write!(text, "{value:?}");
        self.add(field, &text);
    }
}

/// Line breaks and other control characters, escaped.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 1);
    for c in text.chars() {
        if c.is_control() {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// The text with every `scheme://` link reduced to scheme, host and path.
/// A query is where signatures and tokens travel.
fn without_link_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, link) = rest.split_at(at + 3);
        out.push_str(before);
        // Brackets and commas may be part of a query, so they do not end a
        // link: losing a bracket after one is better than keeping a token.
        let end = link
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
            .unwrap_or(link.len());
        let (link, after) = link.split_at(end);
        let shown = link.split(['?', '#']).next().unwrap_or("");
        let host_end = shown.find(['/', '\\']).unwrap_or(shown.len());
        let host_start = shown[..host_end].rfind('@').map_or(0, |i| i + 1);
        out.push_str(&shown[host_start..]);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A time as `2026-12-25T09:55:19.123Z`.
struct Utc(SystemTime);

impl fmt::Display for Utc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A clock set before 1970 shows as 1970.
        let since: Duration = self.0.duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs = since.as_secs();
        let (year, month, day) = date(secs / 86_400);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
            secs / 3600 % 24,
            secs / 60 % 60,
            secs % 60,
            since.subsec_millis()
        )
    }
}

/// The Gregorian date of a day counted from 1970-01-01. Years are counted
/// from March, so that the leap day is the last day of its year.
fn date(days: u64) -> (u64, u64, u64) {
    const DAYS_IN_400_YEARS: u64 = 146_097;
    // From 0000-03-01 to 1970-01-01.
    let days = days + 719_468;
    let era = days / DAYS_IN_400_YEARS;
    let day_of_era = days % DAYS_IN_400_YEARS;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * from_march + 2) / 5 + 1;
    let month = if from_march < 10 {
        from_march + 3
    } else {
        from_march - 9
    };
    let year = era * 400 + year_of_era + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64, millis: u64) -> String {
        Utc(UNIX_EPOCH + Duration::from_millis(secs * 1000 + millis)).to_string()
    }

    #[test]
    fn times_are_utc_dates() {
        assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(at(951_782_400, 0), "2000-02-29T00:00:00.000Z");
        assert_eq!(at(951_868_800, 0), "2000-03-01T00:00:00.000Z");
        assert_eq!(at(1_798_761_599, 999), "2026-12-31T23:59:59.999Z");
        assert_eq!(at(1_798_761_600, 5), "2027-01-01T00:00:00.005Z");
        assert_eq!(at(4_107_542_400, 0), "2100-03-01T00:00:00.000Z");
    }

    #[test]
    fn links_lose_their_query_and_login() {
        for (given, kept) in [
            (
                "https://a.test/v?sig=1&k=2 failed",
                "https://a.test/v failed",
            ),
            ("(https://u:p@a.test/v#t=1)", "(https://a.test/v"),
            (
                "url=\"https://a.test?x=(1),2\" n=3",
                "url=\"https://a.test\" n=3",
            ),
            ("https://a.test/@name/video", "https://a.test/@name/video"),
            (
                "http://a.test/1?a\nhttp://b.test/2?b",
                "http://a.test/1\nhttp://b.test/2",
            ),
            ("what? no link # here", "what? no link # here"),
            ("ends in ://", "ends in ://"),
        ] {
            assert_eq!(without_link_secrets(given), kept);
        }
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(one_line("a\r\nb\tc\u{1b}é"), "a\\r\\nb\\tc\\u{1b}é");
    }
}
