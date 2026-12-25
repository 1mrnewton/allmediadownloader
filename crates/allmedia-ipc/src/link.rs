//! What may be shown of a link: never its login, query or fragment.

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

/// `text` with every link in it as [`shown`].
pub(crate) fn shown_in(text: &str) -> String {
    let is_link = |word: &str| {
        word.contains("://")
            || word
                .to_ascii_lowercase()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != ':')
                .any(|part| part.starts_with("magnet:"))
    };
    if !text.split_whitespace().any(is_link) {
        return text.to_owned();
    }
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            if is_link(word) {
                shown(word)
            } else {
                word.to_owned()
            }
        })
        .collect();
    words.join(" ")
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
    use super::{shown, shown_in};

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

    #[test]
    fn links_inside_a_text_are_shortened() {
        assert_eq!(
            shown_in("no room for https://u:p@example.com/f?key=1 here"),
            "no room for https://example.com/… here"
        );
        let glued = shown_in("failed (link=https://u:p@example.com/f?key=1)");
        assert!(!glued.contains("u:p") && !glued.contains("key"), "{glued}");
        let magnet = shown_in("failed: (magnet:?xt=secret)");
        assert!(!magnet.contains("secret"), "{magnet}");
        assert_eq!(shown_in("disk  full"), "disk  full");
    }
}
