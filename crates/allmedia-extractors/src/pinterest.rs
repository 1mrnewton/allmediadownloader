//! Pinterest pins (pinterest.com, pin.it). See `docs/extractors/pinterest.md`.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

const ID: &str = "pinterest";

/// Pinterest pins (pinterest.com, pin.it): videos, pictures and players of
/// other sites.
#[derive(Debug, Clone, Copy, Default)]
pub struct Pinterest;

/// What a Pinterest link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The pin with this id.
    Pin(String),
    /// A `pin.it` link, which redirects to a pin (or to something else).
    Short,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if matches!(host, "pin.it" | "www.pin.it") {
        return match parts.as_slice() {
            [code] if code.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(Link::Short),
            _ => None,
        };
    }
    if !is_pinterest(host) {
        return None;
    }
    // Shared links go on after the id: `/pin/<id>/sent/`.
    match parts.as_slice() {
        ["pin", name, ..] => pin_id(name).map(Link::Pin),
        _ => None,
    }
}

/// The id in `<id>` or `<words-of-the-title>--<id>`.
fn pin_id(name: &str) -> Option<String> {
    let word = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    // Signed-out visitors see ids like this; they only mean something to the
    // site, so they are passed on as they are.
    if name.starts_with("e1_") && word(name) {
        return Some(name.to_owned());
    }
    let id = name.rsplit_once("--").map_or(name, |(_, id)| id);
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_owned())
}

/// `pinterest.<tld>` with any subdomain, where the TLD is `com`, `info`, a
/// country (`de`) or a country's commercial zone (`co.uk`, `com.au`).
fn is_pinterest(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let country = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic());
    match labels.as_slice() {
        [.., "pinterest", "com" | "info"] => true,
        [.., "pinterest", tld] => country(tld),
        [.., "pinterest", "co" | "com", tld] => country(tld),
        _ => false,
    }
}

impl Extractor for Pinterest {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move { Err(ExtractError::Unsupported(url.clone())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links() {
        let pin = |id: &str| Some(Link::Pin(id.into()));
        for (link, want) in [
            (
                "https://www.pinterest.com/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://pinterest.com/pin/1000000000000001",
                pin("1000000000000001"),
            ),
            (
                "https://co.pinterest.com/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.de/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://pinterest.co.uk/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com.au/pin/1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/a-walk-by-the-sea--1000000000000001/",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/1000000000000001/sent/?invite_code=abc",
                pin("1000000000000001"),
            ),
            (
                "https://www.pinterest.com/pin/e1_AbC-d--9_x/",
                pin("e1_AbC-d--9_x"),
            ),
            ("https://pin.it/4AbCdEfGh", Some(Link::Short)),
            ("https://pin.it/", None),
            ("https://pin.it/a/b", None),
            ("https://www.pinterest.com/", None),
            ("https://www.pinterest.com/sample/", None),
            ("https://www.pinterest.com/sample/a-board/", None),
            ("https://www.pinterest.com/search/pins/?q=sea", None),
            ("https://www.pinterest.com/pin/create/button/", None),
            ("https://pinterest.com.example/pin/1/", None),
            ("https://pinterest.com.evil.io/pin/1/", None),
            ("https://notpinterest.com/pin/1/", None),
            ("https://my-pinterest.com/pin/1/", None),
            ("https://pinterest.example.com/pin/1/", None),
            ("https://notpin.it/4AbCdEfGh", None),
            ("ftp://www.pinterest.com/pin/1/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }
}
