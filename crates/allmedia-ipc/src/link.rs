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
    /// The links of `request` and the values of its headers.
    pub(crate) fn of(request: &Request) -> Self {
        let mut secrets = Self::default();
        let Request::Add { links } = request else {
            return secrets;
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

    /// `message` with the request's own texts as they may be shown. It ends at
    /// the first link that is not one of them, because the words after it may
    /// still belong to it.
    pub(crate) fn hide(&self, message: &str) -> String {
        let mut hidden = String::new();
        let mut rest = message;
        loop {
            let marker = marker(rest);
            match self.first_in(rest) {
                Some((at, secret)) if marker.is_none_or(|marker| at <= marker) => {
                    hidden.push_str(&rest[..at]);
                    hidden.push_str(&secret.shown);
                    rest = &rest[at + secret.text.len()..];
                    if secret.link && goes_on(rest) {
                        // Another link that starts like this one.
                        if !hidden.ends_with('…') {
                            hidden.push('…');
                        }
                        return hidden;
                    }
                }
                _ => {
                    let start = marker.map_or(rest.len(), |marker| link_start(rest, marker));
                    hidden.push_str(&rest[..start]);
                    if start < rest.len() {
                        hidden.push_str(&shown(&rest[start..]));
                    }
                    return hidden;
                }
            }
        }
    }

    /// The first of the texts in `message`, and the longest of those that
    /// start there.
    fn first_in(&self, message: &str) -> Option<(usize, &Secret)> {
        let alone = |at: usize, len: usize| {
            !message[..at].ends_with(char::is_alphanumeric)
                && !message[at + len..].starts_with(char::is_alphanumeric)
        };
        self.0
            .iter()
            .filter_map(|secret| {
                let len = secret.text.len();
                message
                    .match_indices(&secret.text)
                    .map(|(at, _)| at)
                    .find(|&at| len >= DISTINCT || alone(at, len))
                    .map(|at| (at, secret))
            })
            .min_by_key(|(at, secret)| (*at, std::cmp::Reverse(secret.text.len())))
    }
}

/// Where `text` has something that only links have.
fn marker(text: &str) -> Option<usize> {
    let magnet = text.to_ascii_lowercase().find("magnet:");
    [text.find("://"), magnet].into_iter().flatten().min()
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
        Secrets::of(&Request::Add { links: vec![link] }).hide(message)
    }

    #[test]
    fn a_text_ends_at_a_link_it_is_not_about() {
        let hide = |text| Secrets::default().hide(text);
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
