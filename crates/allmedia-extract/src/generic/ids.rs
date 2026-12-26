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

/// Parameters that let a visitor in, whatever they hold. Written like
/// [`plain`] has them, as all the names here.
const SIGNATURES: &[&str] = &[
    "accesstoken",
    "authkey",
    "googleaccessid",
    "hmac",
    "jsessionid",
    "jwt",
    "keypairid",
    "phpsessid",
    "sig",
    "signature",
    "token",
    "txsecret",
    "xsignature",
];
/// The same if their value is a key made by a machine. Otherwise these are
/// words like any other: `sign=aries`.
const WORDS: &[&str] = &["auth", "policy", "sign", "verify"];
/// Those that hold the time as well until which they are good.
const WITH_EXPIRY: &[&str] = &["gda", "hdnea", "hdntl", "hdnts"];
/// How those of cloud storage start.
const STORAGE: &[&str] = &["xamz", "xgoog"];
/// How long they are good.
const EXPIRIES: &[&str] = &["expire", "expires", "expiry", "txtime", "xexpires"];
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

/// Names for servers that all have the same files, with a number each. Those
/// of `stream1.` and `video2.` are not here: a radio may have one for each of
/// its stations.
const SERVERS: &[&str] = &["assets", "cache", "cdn", "dl", "download", "edge", "static"];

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
///
/// Some are known by their names. A short name may mean anything, so it counts
/// only with the others that make up a pass in one of the common forms, and
/// only if its value fits:
///
/// - `st=<digest>&e=<time>` and `md5=<digest>&expires=<time>`, which a common
///   web server checks by itself. Beside another signature, a digest may be
///   that of the file.
/// - `sig=..&e=<time>`, if nothing else says when the link expires.
/// - `sv=<version>&st=<time>&se=<time>&sig=..` of a cloud storage.
///
/// What is never taken for one, though it often is: who asks (`sid`,
/// `session`), which may be a talk of a conference, and when the link was
/// signed (`t`, `ts`), which may be the time of a recording. A video of such a
/// link is not found again.
#[derive(Default)]
struct Passes {
    is_signed: bool,
    /// It is said when the link expires, by another one than `e`.
    expires: bool,
    /// There is an `e` with a time.
    has_e: bool,
    /// There is an `st` or an `md5` with a digest.
    has_digest: bool,
    /// There is an `sv` with a date.
    has_version: bool,
}

impl Passes {
    fn of(url: &Url) -> Self {
        let mut found = Self::default();
        for (name, value) in url.query_pairs() {
            let name = &plain(&name);
            found.is_signed |= is_signature(name, &value);
            found.expires |= is_expiry(name, &value) || has_expiry(name);
            match name.as_str() {
                "e" => found.has_e |= is_time(&value),
                "md5" => found.has_digest |= is_secret(&value),
                "st" => found.has_digest |= is_digest(&value),
                "se" => found.expires |= is_date(&value),
                "sv" => found.has_version |= is_date(&value),
                _ => {}
            }
        }
        found
    }

    fn has(&self, name: &str, value: &str) -> bool {
        // Counts the players of a page, or the visits.
        if name == "_" {
            return true;
        }
        let name = &plain(name);
        let is_storage = self.is_signed && self.has_version;
        is_signature(name, value)
            || is_expiry(name, value)
            || NEW_EACH_TIME.contains(&name.as_str())
            || match name.as_str() {
                "e" => is_time(value) && !self.expires && (self.is_signed || self.has_digest),
                "md5" => is_secret(value) && (self.expires || self.has_e) && !self.is_signed,
                "st" | "se" | "skt" | "ske" if is_storage => is_date(value),
                "st" => is_digest(value) && self.has_e && !self.is_signed,
                _ => false,
            }
    }
}

fn is_signature(name: &str, value: &str) -> bool {
    SIGNATURES.contains(&name) || has_expiry(name) || (WORDS.contains(&name) && is_secret(value))
}

/// Whether a signature by this name says itself when it expires, or has a
/// parameter of its own kind for that.
fn has_expiry(name: &str) -> bool {
    WITH_EXPIRY.contains(&name) || STORAGE.iter().any(|start| name.starts_with(start))
}

fn is_expiry(name: &str, value: &str) -> bool {
    EXPIRIES.contains(&name) || (name == "exp" && is_time(value))
}

/// The name of a parameter in one of its spellings: `video_id`, `videoId`.
fn plain(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Whether a value can be when a link of these years expires: in seconds from
/// 2025 to 2038, where 32 bits end, or in parts of a second. An id is mostly
/// longer or shorter.
fn is_time(value: &str) -> bool {
    const SECONDS: std::ops::RangeInclusive<u64> = 1_735_689_600..=2_147_483_647;
    let is_number = value.bytes().all(|b| b.is_ascii_digit());
    let number = value.parse::<u64>().ok().filter(|_| is_number);
    let is_in_range = |number: u64| {
        let mut parts = [1, 1_000, 1_000_000].iter();
        parts.any(|part| SECONDS.contains(&(number / part)))
    };
    number.is_some_and(is_in_range)
}

/// Whether a value is like `2026-12-26` or `2026-12-26T10:00:00Z`.
fn is_date(value: &str) -> bool {
    let date = value.split('T').next().unwrap_or_default();
    let shape = date
        .bytes()
        .map(|b| if b.is_ascii_digit() { b'0' } else { b });
    shape.eq(*b"0000-00-00")
}

/// Whether a value is as long and as plain as a key made by a machine.
fn is_secret(value: &str) -> bool {
    // A `+` that was not escaped reads as a space.
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-_=+/.~ ".contains(&b);
    value.len() >= 16 && value.bytes().all(is_plain)
}

/// Whether a value is an MD5 digest, in base64 or in hex.
fn is_digest(value: &str) -> bool {
    let bare = value.trim_end_matches('=');
    let is_mixed = bare.contains(|c: char| c.is_ascii_digit())
        && bare.contains(|c: char| c.is_ascii_alphabetic());
    [22, 32].contains(&bare.len()) && is_mixed && is_secret(bare)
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
            ("/get.php?n=7&_=12&e=1766700000&sig=x", "/get.php?n=7"),
            ("/get.php?n=7&e=1766700000123&sig=x", "/get.php?n=7"),
            ("/get.php?n=7&exp=1766700000", "/get.php?n=7"),
            ("/get.php?exp=7", "/get.php?exp=7"),
            // Nothing says that this is when a link expires.
            ("/get.php?e=1766700000", "/get.php?e=1766700000"),
            (
                "/get.php?e=1766700000&token=x&expires=1766700000",
                "/get.php?e=1766700000",
            ),
            ("/get.php?s=2&e=5", "/get.php?e=5&s=2"),
            ("/get?b=2&a=1", "/get?a=1&b=2"),
            ("/get?b=2&b=1&a", "/get?a&b=2&b=1"),
            ("/play?7f3a", "/play?7f3a"),
            ("/play", "/play"),
            // A time says when the link was signed, or what was recorded.
            ("/cam.mp4?t=1766700000", "/cam.mp4?t=1766700000"),
            ("/a.mp4?ts=1766700000&sig=x", "/a.mp4?ts=1766700000"),
            ("/a.mp4?st=1766700000&sig=x", "/a.mp4?st=1766700000"),
            // A key, or a word.
            ("/a.mp4?sign=0a1b2c3d4e5f6a7b8c9d", "/a.mp4"),
            ("/a.mp4?sign=aries", "/a.mp4?sign=aries"),
            (
                "/a.mp4?hash=0a1b2c3d4e5f6a7b8c9d&expires=1766700000",
                "/a.mp4?hash=0a1b2c3d4e5f6a7b8c9d",
            ),
            // A visitor, or a talk.
            (
                "/a.mp4?sid=0a1b2c3d4e5f6a7b8c9d",
                "/a.mp4?sid=0a1b2c3d4e5f6a7b8c9d",
            ),
            ("/a.mp4?PHPSESSID=0a1b2c3d4e5f6a7b8c9d", "/a.mp4"),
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
                "/a.mp4?sv=2024-11-04&st=2026-12-26T10:00:00Z&se=2026-12-27&sr=b&sig=x",
                "/a.mp4?sr=b&sv=2024-11-04",
            ),
            ("/a.mp4?md5=_e4Nc3iduzkWRm01TBBNYw&e=2147483647", "/a.mp4"),
        ] {
            assert_eq!(id(link), want, "{link}");
        }
    }

    /// Two links on one page at two times. A job for the first must not take
    /// the second.
    #[test]
    fn links_to_two_videos() {
        let talk = "0b9f6c1e-5a43-4c1d-9d0e-6f2f1c7a8b01";
        let other = "7d1c2a90-31be-4f7e-8a55-c0de12345678";
        let (hex, next) = ("65f1a2b3c4d5e6f708192a3b", "65f1a2b3c4d5e6f708192a3c");
        let (long, longer) = ("7000000000000000001", "7000000000000000002");
        let (day, later) = ("1766700000", "1766786400");
        for names in [
            "sid session sessionId session_id",
            "e st se t ts time timestamp",
            "id guid hash key start s",
        ] {
            for name in names.split(' ') {
                for (one, two) in [(talk, other), (hex, next), (long, longer), (day, later)] {
                    for pass in ["", "&token=", "&expires=1766700000&token=", "&hdnts="] {
                        // Signed, this is when it expires.
                        if name == "e" && one == day && pass == "&token=" {
                            continue;
                        }
                        let link = |value, n| match pass {
                            "" => format!("/play.mp4?{name}={value}"),
                            _ => format!("/play.mp4?{name}={value}{pass}{n}"),
                        };
                        let (one, two) = (link(one, 1), link(two, 2));
                        assert_ne!(id(&one), id(&two), "{one}");
                    }
                }
            }
        }
    }

    #[test]
    fn times_of_these_years() {
        for (value, want) in [
            ("1766700000", true),
            ("2147483647", true),
            ("1766700000123", true),
            ("1766700000123456", true),
            // Before there were such links, and ids of several lengths.
            ("1000000001", false),
            ("4000000001", false),
            ("20261226", false),
            ("176670000012", false),
            ("7000000000000000001", false),
            ("99999999999999999999999", false),
            ("+1766700000", false),
            ("", false),
        ] {
            assert_eq!(is_time(value), want, "{value}");
        }
        for (value, want) in [
            ("2026-12-26", true),
            ("2026-12-26T10:00:00Z", true),
            ("2026-12-26 10:00", false),
            ("26-12-2026", false),
            ("T", false),
        ] {
            assert_eq!(is_date(value), want, "{value}");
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
                "https://edge-3.eu.site.example/one.mp4",
                "edge.eu.site.example/one.mp4",
            ),
            // Perhaps one for each station or each camera.
            (
                "https://stream1.site.example/live.mp3",
                "stream1.site.example/live.mp3",
            ),
            (
                "https://video102.site.example/index.m3u8",
                "video102.site.example/index.m3u8",
            ),
            (
                "https://node-2.site.example/live.mp3",
                "node-2.site.example/live.mp3",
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
