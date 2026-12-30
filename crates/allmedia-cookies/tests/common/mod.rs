//! What the tests share. All cookies here are made up.

#![allow(dead_code, clippy::unwrap_used)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use allmedia_cookies::{Cookie, CookieJar, CookieList, Url};

/// The day the tests take place.
pub(crate) const NOW: u64 = 1_798_195_200;

pub(crate) fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

pub(crate) fn now() -> SystemTime {
    at(NOW)
}

pub(crate) fn url(link: &str) -> Url {
    Url::parse(link).unwrap()
}

/// The text of a `cookies.txt`, from lines written with spaces for tabs.
pub(crate) fn cookies_txt(lines: &str) -> String {
    let lines: Vec<String> = lines
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join("\t"))
        .collect();
    lines.join("\n")
}

/// The cookies in such lines. None may be refused.
pub(crate) fn cookies(lines: &str) -> Vec<Cookie> {
    let list = CookieList::from_cookies_txt(cookies_txt(lines).as_bytes()).unwrap();
    assert_eq!(list.refused(), []);
    list.cookies().to_vec()
}

/// A jar with those cookies, added in that order.
pub(crate) fn jar(lines: &str) -> CookieJar {
    let mut jar = CookieJar::new();
    for cookie in cookies(lines) {
        jar.add(cookie, now()).unwrap();
    }
    jar
}

/// The `Cookie` header for a link, or an empty text for none.
pub(crate) fn header(jar: &CookieJar, link: &str) -> String {
    jar.header_for(&url(link), now()).unwrap_or_default()
}
