//! What a video of a page is known by when the page is read again.
//!
//! The place on the page will not do: when a video is added in front of the
//! others, each of them would have the id of its neighbour. The link to its
//! file tells them apart, without the parts that are new each time, such as a
//! signature.
//!
//! An id that does change finds nothing, and the user is told so. The wrong
//! video would go unnoticed. So a part of a link only goes when it is known to
//! say nothing about the video: whatever is not known stays.

use std::{borrow::Cow, collections::HashMap};

use url::{Position, Url, form_urlencoded::byte_serialize};

/// Parameters that let a visitor in. Written like [`plain`] has them, as all
/// the names here.
const SIGNATURES: &[&str] = &[
    "accesstoken",
    "auth",
    "authkey",
    "gda",
    "googleaccessid",
    "hdnea",
    "hdntl",
    "hdnts",
    "hmac",
    "jwt",
    "keypairid",
    "policy",
    "sessionid",
    "jsessionid",
    "phpsessid",
    "sig",
    "sign",
    "signature",
    "token",
    "txsecret",
    "verify",
    "xsignature",
];
/// How those of cloud storage start.
const STORAGE: &[&str] = &["xamz", "xgoog"];
/// How long they do.
const EXPIRIES: &[&str] = &["exp", "expire", "expires", "expiry", "txtime", "xexpires"];
/// The same if their value is a time, as in `e=1766700000`. In `s=2&e=5` it is
/// an episode.
const TIMED: &[&str] = &["e", "se", "st"];
/// What keeps an old copy from being shown.
const NEW_EACH_TIME: &[&str] = &[
    "cachebuster",
    "cb",
    "nocache",
    "nonce",
    "rand",
    "random",
    "rnd",
];
/// A time in one of these is when the link was signed, if it was. Otherwise it
/// may be that of a recording.
const SIGNED_AT: &[&str] = &["t", "time", "timestamp", "ts"];
/// Who asks, if it is long enough to be a secret. Else a talk of a conference.
const VISITORS: &[&str] = &["session", "sid"];
/// The signature of a link that expires, in the links that a common web server
/// checks by itself. Beside another signature it may be that of the file.
const DIGESTS: &[&str] = &["md5", "st"];

/// Names for servers of which a site has several, with a number each.
const SERVERS: &[&str] = &[
    "assets", "cache", "cdn", "content", "dl", "download", "edge", "file", "files", "hls", "media",
    "node", "s", "server", "srv", "static", "stream", "v", "vid", "video", "videos", "vod",
];

/// How deep a link in a link in a link is looked at.
const MAX_DEPTH: usize = 3;

/// An id for each video, by the link to its file. `page` is where they are.
/// No two are the same, as long as no two videos have the same link.
pub(super) fn of_files(page: &Url, files: &[Option<&Url>]) -> Vec<String> {
    let short: Vec<_> = files
        .iter()
        .map(|url| url.map(|url| lasting(page, url, 0)))
        .collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for id in short.iter().flatten() {
        *uses.entry(id).or_default() += 1;
    }
    let is_own = |id: &str| uses.get(id) == Some(&1);
    files
        .iter()
        .zip(&short)
        .map(|(url, id)| match (url, id) {
            (_, Some(id)) if is_own(id) => id.clone(),
            // Whole, but for the scheme: sites mix up `http` and `https`. The
            // sign in front keeps it apart from the short ones: it must not
            // find another of these files when that is alone on the page.
            (Some(url), _) => format!("={}", &url[Position::BeforeUsername..]),
            _ => String::new(),
        })
        .collect()
}

/// The parts of a link that say which file is meant: its server if that is not
/// the page's, its path, and every parameter but the passes.
fn lasting(page: &Url, url: &Url, depth: usize) -> String {
    let passes = Passes::of(url);
    let mut kept: Vec<_> = url
        .query_pairs()
        .filter(|(name, value)| !passes.has(name, value))
        .collect();
    // Not by value: the order of two with one name may mean something.
    kept.sort_by(|(a, _), (b, _)| a.cmp(b));
    let mut id = server(page, url) + url.path();
    for (i, (name, value)) in kept.iter().enumerate() {
        id.push(if i == 0 { '?' } else { '&' });
        id.extend(byte_serialize(name.as_bytes()));
        if !value.is_empty() {
            // Perhaps a link itself, with passes of its own.
            let value = match link_in(url, value).filter(|_| depth < MAX_DEPTH) {
                Some(link) => Cow::Owned(lasting(page, &link, depth + 1)),
                None => Cow::Borrowed(value.as_ref()),
            };
            id.push('=');
            id.extend(byte_serialize(value.as_bytes()));
        }
    }
    id
}

/// The server in a link, as far as it says which file is meant. Empty for that
/// of the page. The number in `cdn2.` of the page's site goes: such sites name
/// another one each time.
fn server(page: &Url, url: &Url) -> String {
    let whole = || url[Position::BeforeHost..Position::AfterPort].to_owned();
    let (Some(host), Some(own)) = (url.host_str(), page.host_str()) else {
        return whole();
    };
    let bare = |host: &str| host.strip_prefix("www.").unwrap_or(host).to_owned();
    let own = bare(own);
    if url.port() != page.port() {
        return whole();
    }
    if bare(host) == own {
        return String::new();
    }
    let sub = host
        .strip_suffix(&own)
        .and_then(|sub| sub.strip_suffix('.'));
    let Some(sub) = sub else {
        return whole();
    };
    let (first, others) = sub.split_once('.').unwrap_or((sub, ""));
    let name = first.trim_end_matches(|c: char| c.is_ascii_digit());
    let name = name.trim_end_matches('-');
    if !SERVERS.contains(&name) {
        return whole();
    }
    [name, others, &own]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

/// The link that a parameter of `url` holds.
fn link_in(url: &Url, value: &str) -> Option<Url> {
    let link = if value.starts_with('/') && value.contains('?') {
        url.join(value).ok()?
    } else {
        Url::parse(value).ok()?
    };
    matches!(link.scheme(), "http" | "https").then_some(link)
}

/// Tells the passes among the parameters of a link.
struct Passes {
    is_signed: bool,
    expires: bool,
}

impl Passes {
    fn of(url: &Url) -> Self {
        let mut found = Self {
            is_signed: false,
            expires: false,
        };
        for (name, value) in url.query_pairs() {
            let name = plain(&name);
            found.is_signed |= is_signature(&name);
            found.expires |= is_expiry(&name, &value);
        }
        found
    }

    fn has(&self, name: &str, value: &str) -> bool {
        let name = &plain(name);
        let is_in = |names: &[&str]| names.contains(&name.as_str());
        // `_`, which counts the players of a page or the visits.
        name.is_empty()
            || is_signature(name)
            || is_expiry(name, value)
            || is_in(NEW_EACH_TIME)
            || (is_in(SIGNED_AT) && (self.is_signed || self.expires) && is_time(value))
            || (is_in(VISITORS) && is_secret(value))
            || (is_in(DIGESTS) && self.expires && !self.is_signed && is_secret(value))
    }
}

fn is_signature(name: &str) -> bool {
    SIGNATURES.contains(&name) || STORAGE.iter().any(|start| name.starts_with(start))
}

fn is_expiry(name: &str, value: &str) -> bool {
    EXPIRIES.contains(&name) || (TIMED.contains(&name) && is_time(value))
}

/// The name of a parameter in one of its spellings: `video_id`, `videoId`.
fn plain(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Whether a value can be a time of these years: in seconds or less, or as in
/// `2026-12-26T10:00:00Z`.
fn is_time(value: &str) -> bool {
    let is_number = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let is_date = || {
        let (date, _) = value.split_once('T')?;
        Some(date.len() == 10 && date.split('-').all(is_number))
    };
    value.len() >= 10 && (is_number(value) || is_date().unwrap_or(false))
}

/// Whether a value is as long and as plain as a key made by a machine.
fn is_secret(value: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-_=+/.".contains(&b);
    value.len() >= 16 && value.bytes().all(is_plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> Url {
        Url::parse("https://www.site.example/watch/42").expect("url")
    }

    fn url(link: &str) -> Url {
        page().join(link).expect("link")
    }

    fn id(link: &str) -> String {
        lasting(&page(), &url(link), 0)
    }

    #[test]
    fn what_lasts_of_a_link() {
        for (link, want) in [
            // A pass, the count of an old copy, or the place on the page.
            ("/v/one.mp4?token=abc&expires=1766700000", "/v/one.mp4"),
            ("/a.mp3?_=3", "/a.mp3"),
            // Whatever else there is may say which one it is.
            ("/v/one.mp4?hx=8f3a&st=99", "/v/one.mp4?hx=8f3a&st=99"),
            ("/a.mp4?v=20261224", "/a.mp4?v=20261224"),
            ("/play.mp4?guid=aaa&sig=x", "/play.mp4?guid=aaa"),
            ("/hls/master.m3u8?id=7&token=x", "/hls/master.m3u8?id=7"),
            ("/video.mp4?rnd=1&VideoID=ab_c", "/video.mp4?VideoID=ab_c"),
            ("/get.php?token=x&clip=7", "/get.php?clip=7"),
            ("/get.php?n=7&X-Amz-Signature=x", "/get.php?n=7"),
            ("/get.php?n=7&_=12&e=1766700000", "/get.php?n=7"),
            ("/get.php?s=2&e=5", "/get.php?e=5&s=2"),
            ("/get?b=2&a=1", "/get?a=1&b=2"),
            ("/get?b=2&b=1&a", "/get?a&b=2&b=1"),
            ("/play?7f3a", "/play?7f3a"),
            ("/play", "/play"),
            // A time says when the link was signed, or what was recorded.
            ("/cam.mp4?t=1766700000", "/cam.mp4?t=1766700000"),
            ("/a.mp4?ts=1766700000&sign=8f3a", "/a.mp4"),
            ("/a.mp4?t=90&sign=8f3a", "/a.mp4?t=90"),
            (
                "/a.mp4?hash=0a1b2c3d4e5f6a7b8c9d&expires=1766700000",
                "/a.mp4?hash=0a1b2c3d4e5f6a7b8c9d",
            ),
            // A visitor, or a talk.
            ("/a.mp4?sid=0a1b2c3d4e5f6a7b8c9d", "/a.mp4"),
            ("/a.mp4?session=12", "/a.mp4?session=12"),
            // The signature of an expiry, or the name of a file.
            (
                "/a.mp4?md5=_e4Nc3iduzkWRm01TBBNYw&expires=2147483647",
                "/a.mp4",
            ),
            ("/a.mp4?st=_e4Nc3iduzkWRm01TBBNYw&e=2147483647", "/a.mp4"),
            (
                "/a.mp4?md5=0a1b2c3d4e5f6a7b8c9d&exp=1766700000&sig=x",
                "/a.mp4?md5=0a1b2c3d4e5f6a7b8c9d",
            ),
            (
                "/a.mp4?md5=0a1b2c3d4e5f6a7b8c9d",
                "/a.mp4?md5=0a1b2c3d4e5f6a7b8c9d",
            ),
            (
                "/a.mp4?sv=2024-11-04&st=2026-12-26T10:00:00Z&se=2026-12-27T10:00:00Z&sr=b&sig=x",
                "/a.mp4?sr=b&sv=2024-11-04",
            ),
        ] {
            assert_eq!(id(link), want, "{link}");
        }
    }

    #[test]
    fn links_in_links() {
        for (link, want) in [
            (
                "/proxy?url=https%3A%2F%2Fcdn.example%2Fa.mp4%3Ftoken%3Dx&sig=y",
                "/proxy?url=cdn.example%2Fa.mp4",
            ),
            // The first of two parameters named the file, and still does.
            (
                "/proxy?url=https%3A%2F%2Fcdn.example%2Fplay.mp4%3Fguid%3Daaa%26token%3Dx",
                "/proxy?url=cdn.example%2Fplay.mp4%3Fguid%3Daaa",
            ),
            (
                "/get.php?file=/v/play.mp4?n%3D1%26token%3Dx",
                "/get.php?file=%2Fv%2Fplay.mp4%3Fn%3D1",
            ),
            ("/get.php?file=/v/one.mp4", "/get.php?file=%2Fv%2Fone.mp4"),
            ("/get.php?src=mailto:a", "/get.php?src=mailto%3Aa"),
        ] {
            assert_eq!(id(link), want, "{link}");
        }
        // However many there are, there is an end.
        let many = "/a?u=http://b".repeat(20_000);
        assert!(id(&many).len() > many.len());
    }

    #[test]
    fn which_server_a_file_is_on() {
        for (link, want) in [
            ("/one.mp4", "/one.mp4"),
            ("http://site.example/one.mp4", "/one.mp4"),
            ("https://WWW.site.example/one.mp4", "/one.mp4"),
            // One of several that the site has for its files.
            (
                "https://cdn1.site.example/one.mp4",
                "cdn.site.example/one.mp4",
            ),
            (
                "https://cdn22.site.example/one.mp4",
                "cdn.site.example/one.mp4",
            ),
            (
                "https://cdn.site.example/one.mp4",
                "cdn.site.example/one.mp4",
            ),
            (
                "https://media-3.eu.site.example/one.mp4",
                "media.eu.site.example/one.mp4",
            ),
            // One for each account.
            (
                "https://anna.site.example/one.mp4",
                "anna.site.example/one.mp4",
            ),
            (
                "https://user7.site.example/one.mp4",
                "user7.site.example/one.mp4",
            ),
            // Other sites.
            ("https://anna.example/one.mp4", "anna.example/one.mp4"),
            ("https://cdn1.example/one.mp4", "cdn1.example/one.mp4"),
            ("https://notsite.example/one.mp4", "notsite.example/one.mp4"),
            ("https://site.example:81/one.mp4", "site.example:81/one.mp4"),
        ] {
            assert_eq!(id(link), want, "{link}");
        }
    }

    #[test]
    fn no_two_files_have_one_id() {
        let links = [
            "/a.mp4",
            "/a.mp4?sig=1",
            "/a.mp4?sig=2",
            "https://cdn1.site.example/a.mp4?sig=2",
            "https://cdn2.site.example/a.mp4?sig=2",
            "https://me@anna.example/a.mp4",
            "https://anna.example/a.mp4",
            "/b.mp4?sig=1",
            "/get?x=1%26y=2",
            "/get?x=1&y=2",
            "/get?x=1&y=3",
            "/a.mp4#t=9",
        ]
        .map(url);
        let mut files: Vec<_> = links.iter().map(Some).collect();
        files.insert(3, None);
        let ids = of_files(&page(), &files);
        assert_eq!(ids[0], "=www.site.example/a.mp4");
        assert_eq!(ids[3], "", "it has no file");
        assert_eq!(ids[8], "/b.mp4");
        assert_eq!(ids[9], "/get?x=1%26y%3D2");
        assert_eq!(ids[10], "/get?x=1&y=2");
        let different: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(different.len(), ids.len(), "{ids:?}");
        assert!(of_files(&page(), &[]).is_empty());
        // One that a short id doesn't tell from its neighbours is not found
        // when it is alone: any of them could be the one that is left.
        for file in files.iter().flatten() {
            let alone = of_files(&page(), &[Some(file)]);
            let found: Vec<_> = (0..ids.len()).filter(|n| ids[*n] == alone[0]).collect();
            assert!(found.iter().all(|n| files[*n] == Some(file)), "{file}");
        }
    }
}
