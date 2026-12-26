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

    let text = without_debug_links(&text, Keep::Path);
    // Links are cut before line breaks are escaped: a break ends a link.
    let mut line = one_line(&without_link_secrets(&text, Keep::Path));
    cut(&mut line, MAX_LINE);
    line.push('\n');
    line
}

/// Cuts a text that is longer than `max` bytes, and marks the cut.
pub(crate) fn cut(text: &mut String, max: usize) {
    if text.len() > max {
        let end = (0..=max).rev().find(|&i| text.is_char_boundary(i));
        text.truncate(end.unwrap_or(0));
        text.push('…');
    }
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
        // Debug strings come quoted and stay as they are.
        let plain = !value.is_empty() && !value.contains(|c: char| c.is_whitespace() || c == '"');
        if plain || is_quoted(value) {
            self.fields.push_str(value);
        } else {
            let _ = write!(self.fields, "\"{}\"", value.replace('"', "\\\""));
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

/// Whether a value is one quoted string, from its first character to its
/// last. Another value could end early and pass for more fields.
fn is_quoted(value: &str) -> bool {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return false;
    };
    let mut escaped = false;
    for c in inner.chars() {
        match c {
            '"' if !escaped => return false,
            '\\' => escaped = !escaped,
            _ => escaped = false,
        }
    }
    !escaped
}

/// Line breaks, control characters and marks that change the direction of
/// the text, escaped.
pub(crate) fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 1);
    for c in text.chars() {
        let hidden = matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if c.is_control() || hidden {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// How much of a link stays, besides its scheme and host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// The path as well: the log stays on the user's computer, and says
    /// which download a line is about.
    Path,
    /// Nothing: a crash report may be posted in public.
    Host,
}

impl Keep {
    /// Stands for a link of which nothing may stay.
    fn unknown(self) -> &'static str {
        match self {
            Self::Path => "…",
            Self::Host => "<link>",
        }
    }
}

/// The text without the links that are written as `{:?}` writes a [`Url`], with
/// each part in a field of its own: `Url { scheme: "https", …, password:
/// Some("…"), … }`. `unwrap`, `expect` and `assert_eq!` print a link like that.
/// None of its parts stays: the log is to be given links as they are written.
///
/// [`Url`]: https://docs.rs/url/2/url/struct.Url.html
pub(crate) fn without_debug_links(text: &str, keep: Keep) -> String {
    const NAME: &str = "Url {";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(NAME) {
        let (before, link) = rest.split_at(start);
        let fields = &link[NAME.len()..];
        // `{:#?}` has a line break here, which may be written out as `\n`.
        let first = fields.trim_start_matches(|c: char| c.is_whitespace() || "\\n".contains(c));
        out.push_str(before);
        if first.starts_with("scheme") {
            out.push_str(keep.unknown());
            rest = debug_link_end(fields).map_or("", |end| &fields[end..]);
        } else {
            // Something else of that name, which may have a link inside.
            out.push_str(NAME);
            rest = fields;
        }
    }
    out.push_str(rest);
    out
}

/// Where such a link ends, given what follows its opening bracket. `None` if
/// that cannot be told: the text was cut, or a value has a quote in it.
fn debug_link_end(fields: &str) -> Option<usize> {
    // A bracket in a value, as a query may have one, is not the end. Where the
    // text was quoted again, each quote has backslashes before it: as many as
    // the first one, unless it is part of a value.
    let mut around_values = None;
    let mut in_value = false;
    let mut backslashes = 0;
    for (at, c) in fields.char_indices() {
        match c {
            '\\' => {
                backslashes += 1;
                continue;
            }
            '"' if *around_values.get_or_insert(backslashes) != backslashes => return None,
            '"' => in_value = !in_value,
            '}' if !in_value => return Some(at + 1),
            _ => {}
        }
        backslashes = 0;
    }
    None
}

/// The text with every link reduced to scheme, host and, if wanted, path. A
/// query is where signatures and tokens travel. In a link without a host
/// (`magnet:?…`) it is all there is, so only the scheme stays.
pub(crate) fn without_link_secrets(text: &str, keep: Keep) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(colon) = rest.find(':') {
        let (before, after) = rest.split_at(colon + 1);
        out.push_str(before);
        rest = if let Some(slashes) = two_slashes(after) {
            let (slashes, link) = after.split_at(slashes);
            let (link, after) = link.split_at(link_end(link));
            out.push_str(slashes);
            push_link(link, keep, &mut out);
            after
        } else if after.starts_with('?') {
            &after[link_end(after)..]
        } else {
            after
        };
    }
    out.push_str(rest);
    out
}

/// One link as the log may hold it: scheme, host and path. Events are cleaned
/// of whole links as they are written; this is for a text that is meant to be
/// a link and may lack the scheme, have a space in its query, or be broken in
/// another way. Where it cannot be told whether something is part of a login,
/// `…` stands for the link.
pub fn bare_link(link: &str) -> String {
    let link = link.trim();
    let is_scheme = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    };
    let (scheme, rest) = match link.split_once("://") {
        Some((scheme, rest)) if is_scheme(scheme) => (&link[..scheme.len() + 3], rest),
        _ => ("", link),
    };
    let mut out = scheme.to_owned();
    // A login ends at an `@`, which may be encoded. With a slash, `?` or `#`
    // before it, the login may have ended earlier, or its password holds that
    // character, or what looks like a scheme is its name. Without a colon or
    // a `//` it is only a path with an `@` in it.
    let start = rest.trim_start_matches(SLASHES);
    let unsure = start
        .rfind('@')
        .max(start.rfind("%40"))
        .map(|at| &start[..at])
        .is_some_and(|before| {
            before.contains(['/', '\\', '?', '#'])
                && (before.contains(':') || before.contains("//"))
        });
    if unsure {
        out.push('…');
    } else {
        push_link(rest, Keep::Path, &mut out);
    }
    out
}

/// The length of the two slashes at the start of a text that follows a scheme's
/// colon, if they are there. In the JSON of a page they may be `\/` or `\u002F`,
/// with more backslashes where that was quoted again.
fn two_slashes(text: &str) -> Option<usize> {
    let after_slash = |text: &str| -> Option<usize> {
        let bare = text.trim_start_matches('\\');
        let escapes = text.len() - bare.len();
        let encoded = bare
            .get(..5)
            .is_some_and(|start| escapes > 0 && start.eq_ignore_ascii_case("u002f"));
        let slash = if encoded { 5 } else { 1 };
        (encoded || bare.starts_with('/')).then_some(escapes + slash)
    };
    let first = after_slash(text)?;
    Some(first + after_slash(&text[first..])?)
}

/// Where a link at the start of `text` ends. Brackets and commas may be part
/// of a query, so they do not end it: losing a bracket after a link is better
/// than keeping a token.
fn link_end(text: &str) -> usize {
    text.find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>'))
        .unwrap_or(text.len())
}

/// Browsers and URL parsers take one for the other.
const SLASHES: [char; 2] = ['/', '\\'];

/// Appends what may be known of a link, given without its `scheme://`.
fn push_link(link: &str, keep: Keep, out: &mut String) {
    let mut link = link.split(['?', '#']).next().unwrap_or("");
    loop {
        // More slashes than two do not make the host a part of the path.
        let host = link.trim_start_matches(SLASHES);
        out.push_str(&link[..link.len() - host.len()]);
        link = host;
        let host_end = link.find(SLASHES).unwrap_or(link.len());
        let (host, path) = link.split_at(host_end);
        let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
        // From a report the values of headers go first, and one may have taken
        // the end of a login with it.
        let is_cut = keep == Keep::Host && host.contains('…');
        if is_cut || !is_host(host) {
            out.push_str(keep.unknown());
            return;
        }
        out.push_str(host);
        if keep == Keep::Host {
            return;
        }
        // The path may hold another link, with a login of its own.
        let inner = path.match_indices(':').find_map(|(colon, _)| {
            let start = colon + 1;
            Some(start + two_slashes(&path[start..])?)
        });
        let Some(inner) = inner else {
            out.push_str(path);
            return;
        };
        out.push_str(&path[..inner]);
        link = &path[inner..];
    }
}

/// Whether this can be `host` or `host:port`. Anything else after a colon is
/// a password with a `/`, `?` or `#` in it that cut the link short. With a `%`
/// it is a link that was encoded as a whole, its login and query too.
fn is_host(text: &str) -> bool {
    if text.contains('%') {
        return false;
    }
    match text.rsplit_once(':') {
        // The colons of an IPv6 address are inside brackets.
        Some((host, _)) if host.starts_with('[') && !host.ends_with(']') => true,
        Some((_, port)) => port.bytes().all(|b| b.is_ascii_digit()),
        None => true,
    }
}

/// A time as `2026-12-25T09:55:19.123Z`.
pub(crate) struct Utc(pub(crate) SystemTime);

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
            // Ports and addresses are no logins.
            (
                "http://[::1]:80/a http://[::1] http://a.test:8080: refused",
                "http://[::1]:80/a http://[::1] http://a.test:8080: refused",
            ),
            // Slashes that are too many.
            (
                "https:///u:p@a.test/v?t=1 file:///C:/a.mp4",
                "https:///a.test/v file:///C:/a.mp4",
            ),
            // A link inside another one's path.
            (
                "https://old.test/web/https://u:p@a.test/v?t=1 n=1",
                "https://old.test/web/https://a.test/v n=1",
            ),
            // A password with a character that ends the host: where the login
            // ends is anybody's guess, so nothing of the link stays.
            ("https://u:pa?ss@a.test/v n=1", "https://… n=1"),
            ("https://u:pa/ss@a.test/v n=1", "https://… n=1"),
            ("https://u:pa#ss@a.test/v n=1", "https://… n=1"),
            ("https://u%3Apass%40a.test%2Fv%3Ft=1 n=1", "https://… n=1"),
            // Links without a host carry everything in the query.
            (
                "magnet:?xt=urn:btih:ab&tr=http://t.test/key/announce n=1",
                "magnet: n=1",
            ),
            ("MAGNET:?xt=1", "MAGNET:"),
            // As JSON writes them, and that quoted again.
            (
                r#"{"url":"https:\/\/u:p@a.test\/v?t=1","n":1}"#,
                r#"{"url":"https:\/\/a.test\/v","n":1}"#,
            ),
            (
                r#"\"https:\\/\\/a.test\\/web\\/https:\\/\\/u:p@a.test\\/v?t=1\""#,
                r#"\"https:\\/\\/a.test\\/web\\/https:\\/\\/a.test\\/v""#,
            ),
            (
                r"https:\u002F\u002fu:p@a.test\u002Fv?t=1\u0026k=2 n=1",
                r"https:\u002F\u002fa.test\u002Fv n=1",
            ),
            // No links.
            (r"C:\\a\u002Fb?c D:\/a?b", r"C:\\a\u002Fb?c D:\/a?b"),
        ] {
            assert_eq!(without_link_secrets(given, Keep::Path), kept);
        }
    }

    #[test]
    fn a_link_in_a_report_is_its_scheme_and_host() {
        for (given, kept) in [
            (
                "https://u:p@a.test:81/v/w?sig=1#t failed",
                "https://a.test:81 failed",
            ),
            ("(https://a.test/v), then", "(https://a.test then"),
            ("https:///u:p@a.test/v", "https:///a.test"),
            (
                "https://old.test/web/https://u:p@a.test/v n=1",
                "https://old.test n=1",
            ),
            ("https://u:pa?ss@a.test/v n=1", "https://<link> n=1"),
            ("https://u:pa/ss@a.test/v n=1", "https://<link> n=1"),
            (
                "https://u%3Apass%40a.test%2Fv%3Ft=1 n=1",
                "https://<link> n=1",
            ),
            // The end of it was a header's value.
            ("https://u_cookie… n=1", "https://<link> n=1"),
            ("https://a.test/u_cookie… n=1", "https://a.test n=1"),
            (
                "magnet:?xt=urn:btih:ab&tr=http://t.test/key n=1",
                "magnet: n=1",
            ),
            ("http://[::1]:80/a", "http://[::1]:80"),
            (
                r#""https:\/\/u:p@a.test\/v\/w?sig=1", "n""#,
                r#""https:\/\/a.test", "n""#,
            ),
            (
                r"https:\\u002F\\u002Fa.test\\u002Fv",
                r"https:\\u002F\\u002Fa.test",
            ),
        ] {
            assert_eq!(without_link_secrets(given, Keep::Host), kept);
        }
    }

    #[test]
    fn a_link_in_its_debug_form_is_left_out() {
        let url = url::Url::parse("https://u:SECRET@a.test:81/SECRET?t=}SECRET#}SECRET").unwrap();
        let entry = Some(("n", &url));
        for (given, kept) in [
            (format!("{url:?} n=1"), "<link> n=1"),
            (format!("{url:#?}\nn=1"), "<link>\nn=1"),
            (format!("{entry:?}"), "Some((\"n\", <link>))"),
            (
                format!("{entry:#?}"),
                "Some(\n    (\n        \"n\",\n        <link>,\n    ),\n)",
            ),
            (format!("{url:?} {url:?}."), "<link> <link>."),
            // Quoted, once and twice, and with its line breaks written out.
            (format!("{:?} n=1", format!("{url:?}")), "\"<link>\" n=1"),
            (
                format!("{:?} n=1", format!("{:?}", format!("{url:#?}"))),
                r#""\"<link>\"" n=1"#,
            ),
            (one_line(&format!("{url:#?}\nn=1")), "<link>\\nn=1"),
            // Cut, and with a quote in a value: nobody knows where it ends.
            (format!("a {}", &format!("{url:?}")[..160]), "a <link>"),
            (
                format!("{:?} n=1", url::Url::parse("a:\"SECRET}").unwrap()),
                "<link>",
            ),
            // Something else with the same name.
            (
                format!("Url {{ url: {url:?}, n: 1 }}"),
                "Url { url: <link>, n: 1 }",
            ),
            ("Url { id: 1 } Url {".to_owned(), "Url { id: 1 } Url {"),
        ] {
            assert_eq!(without_debug_links(&given, Keep::Host), kept, "{given}");
        }
        assert_eq!(without_debug_links(&format!("{url:?}"), Keep::Path), "…");
    }

    #[test]
    fn a_link_alone_needs_no_scheme() {
        for (link, kept) in [
            ("https://u:p@a.test/v?t=1", "https://a.test/v"),
            ("a.test/v?t=1&u=https://b.test/", "a.test/v"),
            ("a.test/v?q=two words", "a.test/v"),
            ("u:p@a.test/v#t=1", "a.test/v"),
            ("u:p?w@a.test/v", "…"),
            ("magnet:?xt=1", "magnet:"),
            ("not a link", "not a link"),
            ("", ""),
            ("  https://u:p@a.test/v ", "https://a.test/v"),
            ("git+https://u:p@a.test/v", "git+https://a.test/v"),
            ("//u:p@a.test/v?t=1", "//a.test/v"),
            ("https:///u:p@a.test/v", "https:///a.test/v"),
            ("\\\\u:p@a.test\\v", "\\\\a.test\\v"),
            ("u:p@a.test", "a.test"),
            ("//token@a.test/v", "//a.test/v"),
            // Without a login there is nothing to be unsure about.
            ("ftp:/a.test/v?t=1", "ftp:/a.test/v"),
            (
                "view-source:https://a.test/v?t=1",
                "view-source:https://a.test/v",
            ),
            // An `@` in a path, with no colon that could be a login's.
            ("a.test/@name/v", "a.test/@name/v"),
            ("https://a.test/pkg@1.2/v", "https://a.test/pkg@1.2/v"),
            ("a.test/v?mail=me@b.test", "a.test/v"),
        ] {
            assert_eq!(bare_link(link), kept, "{link}");
        }
    }

    #[test]
    fn a_broken_link_that_may_hold_a_login_is_left_out() {
        for link in [
            "ftp:/user:SECRET@h.test/x?token=1",
            "https:/user:SECRET@h.test/v",
            "https:\\\\user:SECRET@h.test\\v",
            "view-source:https://user:SECRET@h.test/v",
            "\"https://user:SECRET@h.test/v\"",
            "ht\ttps://user:SECRET@h.test/v",
            "https//SECRET@h.test/v",
            // A password with a character that ends the host.
            "user:12/SECRET@h.test/v",
            "user:12?SECRET@h.test/v",
            "user:12#SECRET@h.test/v",
            "user:/SECRET@h.test/v",
            // The whole link percent-encoded, its query with it.
            "https%3A%2F%2Fuser%3ASECRET%40h.test%2Fv%3Ftoken%3DSECRET",
            "https:%2F%2Fuser:SECRET%40h.test/v",
            "https:/user:SECRET%40h.test/v",
        ] {
            assert_eq!(bare_link(link), "…", "{link}");
        }
        for link in [
            "https://user:12/SECRET@h.test/v",
            "https://user:12?SECRET@h.test/v",
            "https://a.test/web/https://user:SECRET@h.test/v",
        ] {
            assert_eq!(bare_link(link), "https://…", "{link}");
        }
    }

    #[test]
    fn many_links_in_one_text_take_no_time() {
        for part in [
            "://",
            ":?",
            "https://u:p@a.test/",
            "https://a.test/?q ",
            "Url {",
            "Url {scheme}",
            ":\\",
            "a://b/:\\",
        ] {
            let text = part.repeat(200_000);
            let start = std::time::Instant::now();
            without_link_secrets(&text, Keep::Path);
            without_debug_links(&text, Keep::Path);
            assert!(start.elapsed() < Duration::from_secs(5), "{part}");
        }
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(one_line("a\r\nb\tc\u{1b}é"), "a\\r\\nb\\tc\\u{1b}é");
        // Some viewers break a line at these, or show what follows in
        // another order.
        assert_eq!(
            one_line("a\u{2028}b\u{85}c\u{202e}d\u{2066}e\u{61c}f"),
            "a\\u{2028}b\\u{85}c\\u{202e}d\\u{2066}e\\u{61c}f"
        );
    }

    #[test]
    fn a_value_cannot_pass_for_two() {
        assert!(is_quoted(r#""a \"b\" c""#));
        assert!(is_quoted(r#""""#));
        for value in [r#"""#, r#""a" ok="b""#, r#""a\""#, "a", r#"a""#] {
            assert!(!is_quoted(value), "{value}");
        }
    }
}
