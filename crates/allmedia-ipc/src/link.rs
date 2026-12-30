//! What may be shown of a link: never its login, query or fragment.

use crate::Request;

/// Longer names are not hosts.
const MAX_HOST: usize = 255;
const MAX_SCHEME: usize = 16;

/// The scheme and host of `link`, with `…` for the rest. Where the two can't
/// be told from a login with certainty, less is shown, down to `…` alone: a
/// path may be a file on this machine, and a text without a scheme may be a
/// login.
pub(crate) fn shown(link: &str) -> String {
    let link = link.trim();
    let magnet = link
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("magnet:"));
    if magnet {
        return "magnet:…".to_owned();
    }
    let Some((scheme, rest)) = link.split_once("://") else {
        return "…".to_owned();
    };
    if !is_scheme(scheme) {
        return "…".to_owned();
    }
    let host_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(host_end);
    let host = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        // A password written with a raw `/`, `?` or `#` in it ends the
        // authority early, and what is left looks like a host with a port.
        None if authority.contains(':') && (after.contains('@') || after.contains("%40")) => "",
        None => authority,
    };
    if !is_host(host) {
        return format!("{scheme}://…");
    }
    match after {
        "" | "/" => format!("{scheme}://{host}{after}"),
        _ => format!("{scheme}://{host}/…"),
    }
}

/// Shorter texts are hidden only where they stand alone: a header can have the
/// value `1`.
const DISTINCT: usize = 8;

/// The texts of a request that must not be shown, kept to find them again in
/// what the app says about it. A link may have spaces in it or lack a scheme,
/// so nothing else tells where in a sentence it starts and ends.
#[derive(Default)]
pub(crate) struct Secrets(Vec<Secret>);

struct Secret {
    text: String,
    shown: String,
    link: bool,
}

impl Secrets {
    /// The links of `request` and the values of its headers and cookies.
    pub(crate) fn of(request: &Request) -> Self {
        let mut secrets = Self::default();
        let links = match request {
            Request::Add { links } => links.as_slice(),
            Request::Cookies { cookies, .. } => {
                for cookie in cookies {
                    secrets.add(&cookie.value, false);
                }
                &[]
            }
            Request::Show | Request::Ping => &[],
        };
        for link in links {
            secrets.add(&link.url, true);
            if let Some(url) = &link.page_url {
                secrets.add(url, true);
            }
            for header in &link.headers {
                // A `Referer` is a link.
                secrets.add(&header.value, marker(&header.value).is_some());
            }
        }
        secrets.0.sort_by(|a, b| a.text.cmp(&b.text));
        secrets.0.dedup_by(|a, b| a.text == b.text);
        secrets
    }

    fn add(&mut self, text: &str, link: bool) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let shown = if link { shown(text) } else { "…".to_owned() };
        // `str::escape_debug` is not the same: it escapes `'` as well.
        let quoted = format!("{text:?}");
        let quoted = &quoted[1..quoted.len() - 1];
        if quoted != text {
            self.0.push(Secret {
                text: quoted.to_owned(),
                shown: shown.clone(),
                link,
            });
        }
        self.0.push(Secret {
            text: text.to_owned(),
            shown,
            link,
        });
    }

    /// The first `max` characters of `message` with the request's own texts as
    /// they may be shown. It ends at the first link that is not one of them,
    /// because the words after it may still belong to it.
    pub(crate) fn hide(&self, message: &str, max: usize) -> String {
        let mut hidden = String::new();
        let mut done = 0;
        let mut marker = marker_from(message, 0);
        loop {
            let rest = &message[done..];
            // Nothing behind these can be in the result.
            let room = max.saturating_sub(hidden.chars().count());
            let ahead = marker.map(|marker| marker - done);
            match self.first_in(rest, room, ahead) {
                Some((at, secret)) => {
                    hidden.push_str(&rest[..at]);
                    hidden.push_str(&secret.shown);
                    done += at + secret.text.len();
                    if secret.link && goes_on(&message[done..]) {
                        // Another link that starts like this one.
                        if !hidden.ends_with('…') {
                            hidden.push('…');
                        }
                        break;
                    }
                    if marker.is_some_and(|marker| marker < done) {
                        marker = marker_from(message, done);
                    }
                }
                None => {
                    let start = ahead.map_or(rest.len(), |marker| link_start(rest, marker));
                    hidden.extend(rest[..start].chars().take(room));
                    if start < rest.len() {
                        hidden.push_str(&shown(&rest[start..]));
                    }
                    break;
                }
            }
        }
        hidden.chars().take(max).collect()
    }

    /// The first of the texts that starts in the first `room` characters of
    /// `message` and not after `marker`, and the longest of those that start
    /// there.
    fn first_in(
        &self,
        message: &str,
        room: usize,
        marker: Option<usize>,
    ) -> Option<(usize, &Secret)> {
        message
            .char_indices()
            .map(|(at, _)| at)
            .take(room)
            .take_while(|&at| marker.is_none_or(|marker| at <= marker))
            .find_map(|at| Some((at, self.longest_at(message, at)?)))
    }

    /// The longest of the texts that stands at `at` in `message`. It needs
    /// them sorted: a request can have tens of thousands.
    fn longest_at(&self, message: &str, at: usize) -> Option<&Secret> {
        let mut text = &message.as_bytes()[at..];
        loop {
            let next = self.0.partition_point(|s| s.text.as_bytes() <= text);
            let secret = &self.0[next.checked_sub(1)?];
            let len = secret.text.len();
            let same = secret.text.bytes().zip(text).take_while(|(a, b)| a == *b);
            let same = same.count();
            if same == len && (len >= DISTINCT || stands_alone(message, at, len)) {
                return Some(secret);
            }
            // Any other that `text` starts with is before this one, and so
            // this one starts with it, too.
            text = &text[..same.min(len - 1)];
        }
    }
}

fn stands_alone(message: &str, at: usize, len: usize) -> bool {
    !message[..at].ends_with(char::is_alphanumeric)
        && !message[at + len..].starts_with(char::is_alphanumeric)
}

/// Where `text` has something that only links have.
fn marker(text: &str) -> Option<usize> {
    let text = text.as_bytes();
    (0..text.len()).find(|&at| {
        let magnet = text.get(at..at + 7);
        text[at..].starts_with(b"://")
            || magnet.is_some_and(|text| text.eq_ignore_ascii_case(b"magnet:"))
    })
}

/// The first marker of `text` that starts at `from` or later.
fn marker_from(text: &str, from: usize) -> Option<usize> {
    marker(&text[from..]).map(|at| from + at)
}

/// The start of the word around `marker`, without a bracket or quote before
/// it.
fn link_start(text: &str, marker: usize) -> usize {
    let word = text[..marker]
        .rfind(char::is_whitespace)
        .map_or(&text[..marker], |at| text[at..marker].trim_start());
    marker
        - word
            .trim_start_matches(['(', '[', '{', '<', '"', '\'', '`'])
            .len()
}

/// Whether the word before `rest` goes on in it with more than the marks that
/// end a sentence or a quote.
fn goes_on(rest: &str) -> bool {
    rest.chars()
        .take_while(|c| !c.is_whitespace())
        .any(|c| !")]}>\"'`,;:.!?…".contains(c))
}

fn is_scheme(text: &str) -> bool {
    text.len() <= MAX_SCHEME
        && text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// A name or an address, and perhaps a port.
fn is_host(text: &str) -> bool {
    let (name, port) = match text.strip_prefix('[').and_then(|t| t.split_once(']')) {
        Some((address, port)) => {
            let valid = address
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'));
            if !valid {
                return false;
            }
            (address, port)
        }
        None => {
            let at = text.find(':').unwrap_or(text.len());
            let (name, port) = text.split_at(at);
            let valid = name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if !valid {
                return false;
            }
            (name, port)
        }
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    !name.is_empty() && name.len() <= MAX_HOST && port_ok
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Secrets, shown};
    use crate::{Header, Link, Request};

    #[test]
    fn a_link_shows_its_scheme_and_host() {
        for (link, expected) in [
            ("https://example.com", "https://example.com"),
            ("https://example.com/", "https://example.com/"),
            (
                "https://example.com/a/b.zip?token=1#x",
                "https://example.com/…",
            ),
            ("https://example.com?token=1", "https://example.com/…"),
            ("http://127.0.0.1:8080/f", "http://127.0.0.1:8080/…"),
            ("http://[::1]:80/f", "http://[::1]:80/…"),
            ("https://bücher.example/f", "https://bücher.example/…"),
            ("https://video.example/@someone", "https://video.example/…"),
            ("magnet:?xt=urn:btih:abc&tr=http://t/key", "magnet:…"),
            ("Magnet:?xt=urn:btih:abc", "magnet:…"),
        ] {
            assert_eq!(shown(link), expected, "{link}");
        }
    }

    #[test]
    fn a_login_never_shows() {
        for link in [
            "https://user:secret@example.com/f",
            "https://user:secret@example.com",
            "https://user:se@cret@example.com/f",
            "https://user:se/cret@example.com/f",
            "https://user:12/secret@example.com/f",
            "https://user:12?secret@example.com/f",
            "https://user:12#secret%40example.com/f",
            "https://user%3Asecret%40example.com/f",
            "https://user:secret%40example.com/f",
            "https:/user:secret@example.com/f",
            "user:secret@example.com/f",
            "user:secret://example.com/f",
            "//user:secret@example.com/f",
            "/home/user/secret.torrent",
        ] {
            let shown = shown(link);
            assert!(
                !shown.contains("user") && !shown.contains("secret"),
                "{link} is shown as {shown}"
            );
        }
    }

    /// What is shown of `message` when it is about a request with this link
    /// and these headers.
    fn about(url: &str, headers: &[&str], message: &str) -> String {
        let mut link = Link::new(url);
        link.headers = headers.iter().map(|v| Header::new("a", *v)).collect();
        Secrets::of(&Request::Add { links: vec![link] }).hide(message, 500)
    }

    #[test]
    fn a_text_ends_at_a_link_it_is_not_about() {
        let hide = |text| Secrets::default().hide(text, 500);
        assert_eq!(
            hide("no room for https://u:p@example.com/f?key=1 s3cr3t"),
            "no room for https://example.com/…"
        );
        assert_eq!(hide("(https://u:12 3@a.example/f)"), "(https://a.example/…");
        assert_eq!(hide("no https://u:12 3?4@a.example/f"), "no https://…");
        assert_eq!(hide("failed (link=https://u:p@a.example/f?k)"), "failed (…");
        assert_eq!(hide("failed: (magnet:?xt=secret)"), "failed: (magnet:…");
        assert_eq!(hide("disk  full"), "disk  full");
        assert_eq!(hide(""), "");
    }

    #[test]
    fn the_links_of_the_request_are_found_whatever_is_in_them() {
        for (url, shown) in [
            (
                "https://u:p@h.example/f?q=my s3cr3t&sig=s3cr3t",
                "https://h.example/…",
            ),
            ("https://u:pa ss@h.example/f", "https://h.example/…"),
            ("https://u:12 3?4@h.example/f", "https://…"),
            ("user:pw@h.example/f?sig=s3cr3t", "…"),
            (" /home/anna/my file.torrent ", "…"),
            ("magnet:?dn=my file&tr=http://t.example/key", "magnet:…"),
        ] {
            let request = url;
            let url = url.trim();
            for (message, expected) in [
                (format!("can't take {url}"), format!("can't take {shown}")),
                (
                    format!("({url}): {url} is full"),
                    format!("({shown}): {shown} is full"),
                ),
                (format!("link={url}, no"), format!("link={shown}, no")),
            ] {
                assert_eq!(about(request, &[], &message), expected);
            }
        }
        // As `{:?}` writes them.
        for (url, shown) in [
            ("https://h.example/f?q=\"my s3cr3t\"", "https://h.example/…"),
            ("user:pw@h.example/f?q='a'&t=\"s3cr3t\"", "…"),
            (
                "https://h.example/f?q=e\u{301}'s \"s3cr3t\"",
                "https://h.example/…",
            ),
        ] {
            assert_eq!(
                about(url, &[], &format!("no {url:?}!")),
                format!("no \"{shown}\"!")
            );
        }
        // With a scheme that the user left out.
        assert_eq!(
            about("u:p@h.example/a b", &[], "no https://u:p@h.example/a b"),
            "no https://h.example/…"
        );
    }

    #[test]
    fn a_link_that_starts_like_one_of_the_request_is_not_shown() {
        for more in ["/private?s3cr3t", ":80/s3cr3t", ".evil.example/s3cr3t"] {
            assert_eq!(
                about(
                    "https://h.example",
                    &[],
                    &format!("moved to https://h.example{more} x")
                ),
                "moved to https://h.example…"
            );
        }
        // The longer one of two that start alike.
        let referer = "https://h.example/";
        assert_eq!(
            about(
                "https://h.example/f?q=my s3cr3t",
                &[referer],
                "no https://h.example/f?q=my s3cr3t here"
            ),
            "no https://h.example/… here"
        );
    }

    #[test]
    fn the_longest_text_that_fits_is_taken() {
        let hide = |message| {
            about(
                "https://h.example/f",
                &["a", "a b", "a bcdefgh", "a c"],
                message,
            )
        };
        assert_eq!(hide("no a bcdefgh."), "no ….");
        assert_eq!(hide("no a b."), "no ….");
        // `a b` does not stand alone here, and `a` does.
        assert_eq!(hide("no a bcd."), "no … bcd.");
        assert_eq!(hide("no a"), "no …");
        assert_eq!(hide("no ab"), "no ab");
    }

    #[test]
    fn it_ends_after_so_many_characters() {
        let request = Request::add(["user:pw@h.example"]);
        let hide = |message, max| Secrets::of(&request).hide(message, max);
        assert_eq!(hide("ééé", 2), "éé");
        assert_eq!(hide("no user:pw@h.example", 5), "no …");
        assert_eq!(hide("no user:pw@h.example", 4), "no …");
        assert_eq!(hide("no user:pw@h.example", 3), "no ");
        assert_eq!(hide("no https://u:p@a.example/f", 12), "no https://a");
        assert_eq!(hide("no", 0), "");
    }

    /// The thread that refuses may be the window's.
    #[test]
    fn a_message_that_lists_the_largest_request_takes_no_time() {
        for (before, headers) in [("https://h.example/", 0), ("user:pw@h.example/", 60)] {
            let links: Vec<_> = (0..1000)
                .map(|n| {
                    let mut link = Link::new(format!("{before}{}{n}", "a".repeat(900)));
                    link.headers = (0..headers)
                        .map(|h| Header::new("a", format!("{n} {h}")))
                        .collect();
                    link
                })
                .collect();
            let urls: Vec<_> = links.iter().map(|l| l.url.as_str()).collect();
            let message = format!("couldn't add: {}", urls.join(", "));
            let secrets = Secrets::of(&Request::Add { links });
            let started = Instant::now();
            let hidden = secrets.hide(&message, 500);
            // Less than a millisecond, even without optimization.
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(hidden.chars().count(), 500);
            assert!(!hidden.contains("aaa") && !hidden.contains("pw"));
        }
    }

    #[test]
    fn header_values_are_not_shown() {
        let hide = |message| about("https://h.example/f", &["session=s3cr3t; a", "1"], message);
        assert_eq!(hide("bad: session=s3cr3t; a!"), "bad: …!");
        // Short ones only where they stand alone.
        assert_eq!(hide("DNT=1, 100 files"), "DNT=…, 100 files");
        let value = "session=s3cr3t; b=\"O'Brien\"";
        for message in [
            format!("bad header {value}"),
            format!("bad header {value:?}"),
        ] {
            let hidden = about("https://h.example/f", &[value], &message);
            assert_eq!(hidden.replace('"', ""), "bad header …");
        }
    }
}
