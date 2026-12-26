//! Thousands of broken files and plain noise. They may be read or refused;
//! what they may not do is cause a panic, or get a cookie in that would harm
//! a request.
//!
//! The inputs come from a small generator with a fixed seed, so a failure can
//! be reproduced. `ALLMEDIA_COOKIES_ROUNDS=10` makes ten times as many.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_cookies::{Cookie, CookieJar, CookieList};
use common::{NOW, at, now, url};

/// A xorshift generator: the same on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound.max(1) as u64) as usize
    }

    fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

/// `usual`, or as many times that as somebody asks for.
fn rounds(usual: usize) -> usize {
    let times = std::env::var("ALLMEDIA_COOKIES_ROUNDS").map_or(1, |times| times.parse().unwrap());
    usual * times
}

/// Cookies of a `cookies.txt` with one of each kind of host that has a rule of
/// its own.
fn seed() -> Vec<u8> {
    let mut seed = include_bytes!("files/cookies.txt").to_vec();
    for host in ["www.localhost", "a.www.localhost", "www.co.uk", "[::1]"] {
        seed.extend_from_slice(format!("\n{host}\tFALSE\t/\tFALSE\t0\tn\tv").as_bytes());
    }
    seed
}

/// What is most likely to hit something.
const PIECES: &[&[u8]] = &[
    b"\t",
    b"\n",
    b"\r\n",
    b"\r",
    b"\0",
    b".",
    b"..",
    b"/",
    b";",
    b"=",
    b"#",
    b"#HttpOnly_",
    b"TRUE",
    b"FALSE",
    b"0",
    b"-1",
    b"1e999",
    b"99999999999999999999",
    b"null",
    b"true",
    b"\"",
    b"\\",
    b"\\u0000",
    b"\\ud800",
    b"{",
    b"}",
    b"[",
    b"]",
    b",",
    b":",
    b"localhost",
    b"www.",
    b"www.localhost",
    b"127.0.0.1",
    b"[::1]",
    b"::",
    b"co.uk",
    b"com",
    b"\xff",
    b"\xef\xbb\xbf",
    b"\xc3\xa9",
    b"xn--",
    b"%00",
    b"%2e",
    b"\xe3\x80\x82",
];

/// The seed with a few pieces put in, put over what is there, or cut out.
fn broken(seed: &[u8], random: &mut Random) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    for _ in 0..=random.below(6) {
        let at = random.below(bytes.len() + 1);
        let end = (at + random.below(12)).min(bytes.len());
        match random.below(4) {
            0 => drop(bytes.drain(at..end)),
            1 => drop(bytes.splice(at..end, random.pick(PIECES).iter().copied())),
            2 => drop(bytes.splice(at..at, random.pick(PIECES).iter().copied())),
            _ => bytes.truncate(if random.below(8) == 0 {
                at
            } else {
                bytes.len()
            }),
        }
    }
    bytes
}

fn check(cookies: &[Cookie]) {
    let mut jar = CookieJar::new();
    for cookie in cookies {
        assert!(!cookie.name().is_empty() && cookie.path().starts_with('/'));
        assert!(!cookie.domain().is_empty() && !cookie.domain().starts_with('.'));
        jar.add(cookie.clone(), now()).unwrap();
    }
    for site in jar.sites() {
        assert!(
            jar.clone().remove_site(&site.name) == site.cookies,
            "{site:?}"
        );
    }
    for cookie in cookies {
        // Every host that is let in is one a link can have.
        let link = url(&format!("https://{}/", cookie.domain()));
        assert_eq!(link.host_str(), Some(cookie.domain()));
        if let Some(header) = jar.header_for(&link, at(NOW)) {
            assert!(!header.contains(char::is_control));
            let sent = jar.cookies_for(&link, now()).len();
            assert_eq!(header.split(';').count(), sent);
        }
    }
    let saved = jar.to_bytes();
    let read = CookieJar::from_bytes(&saved).unwrap();
    assert_eq!(read.to_bytes(), saved);
    jar.drop_expired(now());
}

#[test]
fn broken_cookies_txt() {
    let mut random = Random(0x5eed_0001);
    let seed = seed();
    for _ in 0..rounds(4000) {
        let list = CookieList::from_cookies_txt(&broken(&seed, &mut random)).unwrap();
        check(list.cookies());
        let _ = list.import_for("example.com");
    }
}

#[test]
fn broken_browser_json() {
    let mut random = Random(0x5eed_0002);
    let seed = include_bytes!("files/browser.json");
    let mut read = 0;
    let rounds = rounds(8000);
    for _ in 0..rounds {
        if let Ok(list) = CookieList::from_browser_json(&broken(seed, &mut random)) {
            check(list.cookies());
            read += 1;
        }
    }
    // Some of both, or the test tests nothing.
    assert!((100..rounds - 100).contains(&read), "{read}");
}

#[test]
fn a_broken_jar() {
    let mut random = Random(0x5eed_0003);
    let list = CookieList::from_cookies_txt(&seed()).unwrap();
    let mut jar = CookieJar::new();
    for cookie in list.cookies() {
        jar.add(cookie.clone(), now()).unwrap();
    }
    let seed = jar.to_bytes();
    let mut read = 0;
    let rounds = rounds(8000);
    for _ in 0..rounds {
        if let Ok(jar) = CookieJar::from_bytes(&broken(&seed, &mut random)) {
            let sites = jar.sites();
            assert_eq!(
                sites.iter().map(|site| site.cookies).sum::<usize>(),
                jar.len()
            );
            for site in sites {
                assert_eq!(jar.clone().remove_site(&site.name), site.cookies);
            }
            let saved = jar.to_bytes();
            assert_eq!(CookieJar::from_bytes(&saved).unwrap().to_bytes(), saved);
            read += 1;
        }
    }
    assert!((100..rounds - 100).contains(&read), "{read}");
}

#[test]
fn noise() {
    let mut random = Random(0x5eed_0004);
    for _ in 0..rounds(4000) {
        let mut bytes = Vec::new();
        for _ in 0..random.below(60) {
            bytes.extend_from_slice(random.pick(PIECES));
        }
        check(CookieList::from_cookies_txt(&bytes).unwrap().cookies());
        let _ = CookieList::from_browser_json(&bytes);
        let _ = CookieJar::from_bytes(&bytes);
        let text = String::from_utf8_lossy(&bytes);
        let _ = CookieList::default().import_for(&text);
        CookieJar::new().remove_site(&text);
    }
}
