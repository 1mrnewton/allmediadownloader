//! Cookies that a server sets on a redirect.

use std::{
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use reqwest::{
    Request,
    header::{COOKIE, HeaderMap, HeaderValue, SET_COOKIE},
};
use url::{Origin, Url};

use crate::date::parse_http_date;

/// How many cookies are kept, and how long one may be, name and value. The
/// least a browser has to take for one site by RFC 6265. It also ends the
/// growth where a server sets another one with every step.
const MOST: usize = 50;
const LONGEST: usize = 4096;

/// The cookies that servers set on the way to a file, for as long as one piece
/// of work takes. Some file hosts redirect with a cookie and give the file at
/// the next link only to who brings it.
///
/// Pass the same one to every request of that work with
/// [`SendOptions::keep_cookies`]. Clones share what is in it. It is in memory
/// only, and is gone with the last clone.
///
/// It is not the jar of a browser: a cookie goes back to the origin that has
/// set it (scheme, host and port), below the path it is for, and never to
/// another one, whatever its `Domain` says. Only redirects are read. What
/// comes with a file or a page is not kept, because nothing needs it.
///
/// [`SendOptions::keep_cookies`]: crate::SendOptions::keep_cookies
#[derive(Clone, Default)]
pub struct HopCookies(Arc<Mutex<Vec<Kept>>>);

#[derive(Clone, PartialEq, Eq)]
struct Kept {
    origin: Origin,
    path: String,
    name: Vec<u8>,
    value: Vec<u8>,
    until: Option<SystemTime>,
}

impl HopCookies {
    fn kept(&self) -> MutexGuard<'_, Vec<Kept>> {
        // Nothing that runs under this lock can leave a half behind.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what the redirect at `link` sets.
    pub(crate) fn learn(&self, link: &Url, headers: &HeaderMap, now: SystemTime) {
        for value in headers.get_all(SET_COOKIE) {
            let Some(new) = Kept::read(value.as_bytes(), link, now) else {
                continue;
            };
            let mut kept = self.kept();
            kept.retain(|old| {
                (&old.origin, &old.path, &old.name) != (&new.origin, &new.path, &new.name)
            });
            // That is how a server takes one back.
            if new.until.is_none_or(|until| until > now) && kept.len() < MOST {
                kept.push(new);
            }
        }
    }

    /// Adds what is kept for the link of `request` to those cookies it has. In
    /// the place of one with the same name: this one is newer.
    pub(crate) fn add_to(&self, request: &mut Request, now: SystemTime) {
        let kept = self.kept();
        let mut own: Vec<&Kept> = kept
            .iter()
            .filter(|cookie| cookie.is_for(request.url(), now))
            .collect();
        if own.is_empty() {
            return;
        }
        // Of two with one name, the one for the longer path comes first.
        own.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        let headers = request.headers_mut();
        let mut all: Vec<Vec<u8>> = headers
            .get_all(COOKIE)
            .iter()
            .flat_map(|value| value.as_bytes().split(|byte| *byte == b';'))
            .map(<[u8]>::trim_ascii)
            .filter(|pair| {
                let name = pair.split(|byte| *byte == b'=').next().unwrap_or_default();
                !pair.is_empty() && !own.iter().any(|cookie| cookie.name == name.trim_ascii())
            })
            .map(<[u8]>::to_vec)
            .collect();
        all.extend(
            own.iter()
                .map(|cookie| [&cookie.name[..], &cookie.value].join(&b'=')),
        );
        if let Ok(mut value) = HeaderValue::from_bytes(&all.join(&b"; "[..])) {
            // Keeps it out of `Debug` texts, and out of the tables HTTP/2
            // keeps for a connection.
            value.set_sensitive(true);
            headers.insert(COOKIE, value);
        }
    }
}

impl Kept {
    /// Reads a `Set-Cookie` from the server at `link` by the rules of
    /// RFC 6265, section 5.2. `None` if it may not be kept.
    fn read(header: &[u8], link: &Url, now: SystemTime) -> Option<Self> {
        let mut parts = header.split(|byte| *byte == b';');
        let pair = parts.next()?;
        let equals = pair.iter().position(|byte| *byte == b'=')?;
        let (name, value) = (pair[..equals].trim_ascii(), pair[equals + 1..].trim_ascii());
        if name.is_empty() || name.len() + value.len() > LONGEST {
            return None;
        }
        let mut path = None;
        let (mut expires, mut max_age) = (None, None);
        for attribute in parts {
            let text = String::from_utf8_lossy(attribute);
            let (key, value) = text.split_once('=').unwrap_or((&text, ""));
            let value = value.trim();
            match key.trim().to_ascii_lowercase().as_str() {
                "path" => path = Some(value.to_owned()).filter(|path| path.starts_with('/')),
                "expires" => expires = parse_http_date(value).or(expires),
                "max-age" => max_age = seconds(value).or(max_age),
                // Another site's cookie, which it may not set.
                "domain" if !covers(value, link) => return None,
                "secure" if link.scheme() != "https" => return None,
                _ => {}
            }
        }
        Some(Self {
            origin: link.origin(),
            path: path.unwrap_or_else(|| folder(link.path()).to_owned()),
            name: name.to_vec(),
            value: value.to_vec(),
            until: match max_age {
                // Too far away to be written down is for good.
                Some(age) if age > 0 => now.checked_add(Duration::from_secs(age.unsigned_abs())),
                Some(_) => Some(SystemTime::UNIX_EPOCH),
                None => expires,
            },
        })
    }

    fn is_for(&self, url: &Url, now: SystemTime) -> bool {
        let is_below = url.path().strip_prefix(&*self.path).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with('/') || self.path.ends_with('/')
        });
        is_below && url.origin() == self.origin && self.until.is_none_or(|until| until > now)
    }
}

/// The seconds of a `Max-Age`, which may be negative.
fn seconds(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let is_number = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    // All that can go wrong with a number is that it is too large.
    is_number.then(|| match text.starts_with('-') {
        true => -1,
        false => text.parse().unwrap_or(i64::MAX),
    })
}

/// Whether the server of `link` may set a cookie for `domain`.
fn covers(domain: &str, link: &Url) -> bool {
    let domain = domain.strip_prefix('.').unwrap_or(domain);
    let host = link.host_str().unwrap_or_default();
    let below = host
        .len()
        .checked_sub(domain.len())
        .and_then(|at| Some((host.get(..at)?, host.get(at..)?)));
    domain.is_empty()
        || below.is_some_and(|(sub, end)| {
            end.eq_ignore_ascii_case(domain) && (sub.is_empty() || sub.ends_with('.'))
        })
}

/// The path a cookie is for that names none: the folder of the link.
fn folder(path: &str) -> &str {
    match path.rfind('/') {
        Some(at) if at > 0 => &path[..at],
        _ => "/",
    }
}

/// Says how many there are, and nothing about them.
impl fmt::Debug for HopCookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HopCookies({})", self.kept().len())
    }
}

/// Two are equal if they hold the same.
impl PartialEq for HopCookies {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || {
            // One lock after the other: two that are compared both ways round
            // at once would wait for each other.
            let own = self.kept().clone();
            own == *other.kept()
        }
    }
}

impl Eq for HopCookies {}

#[cfg(test)]
mod tests {
    use reqwest::Method;

    use super::*;

    const NOW: SystemTime = SystemTime::UNIX_EPOCH;

    fn url(link: &str) -> Url {
        Url::parse(link).unwrap()
    }

    fn now() -> SystemTime {
        NOW + Duration::from_secs(1_800_000_000)
    }

    fn set(cookies: &HopCookies, link: &str, header: &str) {
        let headers = HeaderMap::from_iter([(SET_COOKIE, header.parse().unwrap())]);
        cookies.learn(&url(link), &headers, now());
    }

    /// The `Cookie` header of a request to `link` that has `own` already.
    fn sent_with(cookies: &HopCookies, link: &str, own: &[&str], now: SystemTime) -> Vec<String> {
        let mut request = Request::new(Method::GET, url(link));
        for own in own {
            request.headers_mut().append(COOKIE, own.parse().unwrap());
        }
        cookies.add_to(&mut request, now);
        let values = request.headers().get_all(COOKIE).iter();
        values.map(|v| v.to_str().unwrap().to_owned()).collect()
    }

    fn sent(cookies: &HopCookies, link: &str) -> Vec<String> {
        sent_with(cookies, link, &[], now())
    }

    #[test]
    fn a_cookie_goes_back_to_its_own_origin_and_to_no_other() {
        let cookies = HopCookies::default();
        let header = "a=1; Path=/; Domain=.files.example; Secure; HttpOnly";
        set(&cookies, "https://www.files.example/get", header);
        assert_eq!(sent(&cookies, "https://www.files.example/x/y?z"), ["a=1"]);
        for other in [
            "http://www.files.example/x",
            "https://www.files.example:8443/x",
            "https://files.example/x",
            "https://cdn.www.files.example/x",
            "https://elsewhere.example/x",
        ] {
            assert_eq!(sent(&cookies, other), [""; 0], "{other}");
        }
    }

    #[test]
    fn a_path_covers_what_is_below_it() {
        for (link, header, below, beside) in [
            ("/a/b/get", "c=1", "/a/b/file", "/a/bc"),
            ("/a/b/get", "c=1; path=/a", "/a", "/ab"),
            ("/a/b/get", "c=1; Path=/a/", "/a/x", "/a"),
            ("/a/b/get", "c=1; Path=", "/a/b", "/a"),
        ] {
            let cookies = HopCookies::default();
            set(&cookies, &format!("http://h.example{link}"), header);
            let sent = |path| sent(&cookies, &format!("http://h.example{path}"));
            assert_eq!(sent(below), ["c=1"], "{header}");
            assert_eq!(sent(beside), [""; 0], "{header}");
        }
        let cookies = HopCookies::default();
        set(&cookies, "http://h.example/get", "c=1");
        assert_eq!(sent(&cookies, "http://h.example/"), ["c=1"]);
        // Of one name, the closer one first.
        set(&cookies, "http://h.example/a/get", "c=2");
        assert_eq!(sent(&cookies, "http://h.example/a/b"), ["c=2; c=1"]);
    }

    #[test]
    fn what_may_not_be_kept_is_not() {
        for (link, header) in [
            ("http://h.example/", "a=1; Secure"),
            ("https://h.example/", "a=1; Domain=other.example"),
            ("https://h.example/", "a=1; Domain=www.h.example"),
            ("https://xh.example/", "a=1; Domain=h.example"),
            ("https://h.example/", "a=1; Max-Age=0"),
            ("https://h.example/", "a=1; Max-Age=-5"),
            (
                "https://h.example/",
                "a=1; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
            ),
            ("https://h.example/", "no name"),
            ("https://h.example/", "=1"),
        ] {
            let cookies = HopCookies::default();
            set(&cookies, link, header);
            assert_eq!(sent(&cookies, link), [""; 0], "{header}");
        }
        let cookies = HopCookies::default();
        set(
            &cookies,
            "https://h.example/",
            &format!("a={}", "x".repeat(LONGEST)),
        );
        assert_eq!(format!("{cookies:?}"), "HopCookies(0)");
        for n in 0..2 * MOST {
            set(&cookies, "https://h.example/", &format!("a{n}=1"));
        }
        assert_eq!(format!("{cookies:?}"), format!("HopCookies({MOST})"));
    }

    #[test]
    fn a_cookie_ends_when_the_server_says_so() {
        let link = "https://h.example/";
        let cookies = HopCookies::default();
        set(
            &cookies,
            link,
            "a=1; Max-Age=60; Expires=Wed, 21 Oct 2015 07:28:00 GMT",
        );
        set(&cookies, link, "b=1; Max-Age=99999999999999999999");
        let sent_in = |cookies: &HopCookies, seconds| {
            sent_with(cookies, link, &[], now() + Duration::from_secs(seconds))
        };
        assert_eq!(sent_in(&cookies, 59), ["a=1; b=1"]);
        assert_eq!(sent_in(&cookies, 60), ["b=1"]);
        set(&cookies, link, "b=2");
        assert_eq!(sent(&cookies, link), ["a=1; b=2"]);
        set(&cookies, link, "b=; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(sent(&cookies, link), ["a=1"]);
    }

    #[test]
    fn the_cookies_of_the_request_stay_unless_there_is_a_newer_one() {
        let link = "https://h.example/";
        let cookies = HopCookies::default();
        let own = ["a=own; b=own", "c=own"];
        assert_eq!(sent_with(&cookies, link, &own, now()), own);
        set(&cookies, link, "b=new");
        assert_eq!(
            sent_with(&cookies, link, &own, now()),
            ["a=own; c=own; b=new"]
        );
        let mut request = Request::new(Method::GET, url(link));
        cookies.add_to(&mut request, now());
        assert!(!format!("{request:?} {cookies:?}").contains("new"));
        assert_eq!(cookies, cookies.clone());
        assert_ne!(cookies, HopCookies::default());
    }
}
