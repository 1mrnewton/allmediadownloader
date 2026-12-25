//! Input made to take all memory, all time, or to break out of the header.

#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs::File,
    path::PathBuf,
    time::{Duration, Instant},
};

use allmedia_cookies::{Cookie, CookieJar, CookieList, Error, Reason, Url};
use common::{jar, now};

const MAX: usize = CookieList::MAX_BYTES;

/// Far more than any of it takes, also on a busy machine and without
/// optimization. What grows with the square of the input takes hours.
const LONG: Duration = Duration::from_secs(30);

fn read(bytes: &[u8]) -> Result<CookieList, Error> {
    let start = Instant::now();
    let list = CookieList::from_cookies_txt(bytes);
    let took = start.elapsed();
    assert!(took < LONG, "{took:?}");
    list
}

#[test]
fn a_line_of_100_megabytes_is_not_even_looked_at() {
    let line = vec![b'a'; 100_000_000];
    let start = Instant::now();
    assert!(matches!(
        CookieList::from_cookies_txt(&line),
        Err(Error::TooLarge { limit: MAX })
    ));
    assert!(matches!(
        CookieList::from_browser_json(&line),
        Err(Error::TooLarge { limit: MAX })
    ));
    assert!(start.elapsed() < Duration::from_secs(1));
}

/// A file with a size and nothing in it, so that it takes no room.
struct Sparse(PathBuf);

impl Sparse {
    fn new(name: &str, size: u64) -> Self {
        let name = format!("allmedia-cookies-{}-{name}", std::process::id());
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        File::create(&path).unwrap().set_len(size).unwrap();
        Self(path)
    }
}

impl Drop for Sparse {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn a_huge_file_is_read_no_further_than_the_limit() {
    let file = Sparse::new("huge", 1 << 30);
    let start = Instant::now();
    assert!(matches!(
        CookieList::open_cookies_txt(&file.0),
        Err(Error::TooLarge { limit: MAX })
    ));
    assert!(matches!(
        CookieJar::load(&file.0),
        Err(Error::TooLarge { .. })
    ));
    assert!(start.elapsed() < LONG);
}

#[test]
fn a_file_of_the_greatest_size_is_read() {
    let file = Sparse::new("greatest", MAX as u64);
    let list = CookieList::open_cookies_txt(&file.0).unwrap();
    assert_eq!((list.cookies().len(), list.refused_count()), (0, 1));
}

#[test]
fn one_long_line_is_one_bad_line() {
    let start = "example.com\tFALSE\t/\tFALSE\t0\tsid\t";
    for (before, filler, reason) in [
        ("", "a", Reason::Fields),
        ("", "\t", Reason::Fields),
        ("", "\r", Reason::Fields),
        ("", "\0", Reason::Fields),
        ("", "\u{e9}", Reason::Fields),
        ("#HttpOnly_", "a", Reason::Fields),
        (start, "a", Reason::TooLong),
        (start, "\0", Reason::TooLong),
        ("example.com\tFALSE\t/\tFALSE\t0\t", "a\tb", Reason::Fields),
        ("example.com\tFALSE\t/\tFALSE\t", "9", Reason::Fields),
        ("example.com\tFALSE\t/", "a", Reason::Fields),
        ("example.com\t", "TRUE", Reason::Fields),
    ] {
        let mut line = before.to_owned();
        line.push_str(&filler.repeat((MAX - before.len()) / filler.len()));
        // Blank, for a line of nothing but white space.
        if line.trim().is_empty() {
            assert_eq!(read(line.as_bytes()).unwrap().refused_count(), 0);
            line.pop();
            line.push('a');
        }
        let list = read(line.as_bytes()).unwrap();
        assert_eq!(list.refused_count(), 1);
        assert_eq!(list.refused()[0].reason, reason, "{before:?} {filler:?}");
    }
}

#[test]
fn a_long_field_in_a_whole_line_is_refused() {
    let long = "a".repeat(MAX / 2);
    let dots = "a.".repeat(MAX / 4);
    for (domain, path, expires, name, reason) in [
        (long.as_str(), "/", "0", "n", Reason::Domain),
        (dots.as_str(), "/", "0", "n", Reason::Domain),
        ("example.com", long.as_str(), "0", "n", Reason::TooLong),
        ("example.com", "/", long.as_str(), "n", Reason::Expiry),
        ("example.com", "/", "0", long.as_str(), Reason::TooLong),
    ] {
        let line = format!("{domain}\tTRUE\t{path}\tFALSE\t{expires}\t{name}\tv");
        let list = read(line.as_bytes()).unwrap();
        assert_eq!(list.refused()[0].reason, reason);
    }
}

#[test]
fn a_million_cookies_are_refused() {
    // As a file somebody could write.
    let mut text = String::new();
    for number in 0..1_000_000 {
        text.push_str(&format!(".example.com\tTRUE\t/\tTRUE\t0\tn{number}\tv\n"));
    }
    assert!(matches!(
        read(text.as_bytes()),
        Err(Error::TooLarge { limit: MAX })
    ));
    // As many as go into the greatest file.
    let line = "a.b\tTRUE\t\tTRUE\t\tn\n";
    assert!(MAX / line.len() > 900_000);
    assert!(matches!(
        read(line.repeat(MAX / line.len()).as_bytes()),
        Err(Error::TooManyCookies { limit: 10_000 })
    ));
}

#[test]
fn the_most_cookies_a_list_holds() {
    let line = "a.b\tTRUE\t\tTRUE\t\tn\n";
    let list = read(line.repeat(CookieList::MAX_COOKIES).as_bytes()).unwrap();
    assert_eq!(list.cookies().len(), CookieList::MAX_COOKIES);
}

#[test]
fn millions_of_bad_lines_are_counted_and_not_kept() {
    // The second takes all checks there are.
    for line in ["x\n", "b\u{fc}cher.\tTRUE\t/\tTRUE\t1\tn\tv\n"] {
        let count = MAX / line.len();
        let list = read(line.repeat(count).as_bytes()).unwrap();
        assert_eq!(list.refused_count(), count);
        assert_eq!(list.refused().len(), CookieList::MAX_REFUSED);
    }
}

#[test]
fn json_without_end() {
    for item in ["{},", "[],", "{\"a\":{}},"] {
        let mut json = String::from("[");
        json.push_str(&item.repeat((MAX - 3) / item.len()));
        json.push_str("{}]");
        let start = Instant::now();
        assert!(CookieList::from_browser_json(json.as_bytes()).is_err());
        assert!(start.elapsed() < LONG);
    }
    // Nested as deep as it goes.
    for json in ["[".repeat(MAX), "[{\"a\":".repeat(MAX / 6)] {
        assert!(matches!(
            CookieList::from_browser_json(json.as_bytes()),
            Err(Error::NotAList { .. })
        ));
    }
    let json = format!("[{}{{}}]", "{},".repeat(CookieList::MAX_COOKIES));
    assert!(matches!(
        CookieList::from_browser_json(json.as_bytes()),
        Err(Error::TooManyCookies { limit: 10_000 })
    ));
}

/// Whatever gets in, the header is one header, and has one cookie for each
/// that was let in.
#[test]
fn no_value_splits_the_header() {
    for number in 0..=0x2ff_u32 {
        let Some(odd) = char::from_u32(number) else {
            continue;
        };
        for (name, value) in [
            (format!("a{odd}b"), "v".to_owned()),
            ("n".to_owned(), format!("a{odd}X-Header: b")),
            ("n".to_owned(), format!("{odd}")),
        ] {
            let cookie = serde_json::json!([{
                "name": name, "value": value, "domain": "example.com", "path": "/",
                "hostOnly": true, "secure": false, "httpOnly": false, "session": true,
            }]);
            let list = CookieList::from_browser_json(cookie.to_string().as_bytes()).unwrap();
            let mut jar = CookieJar::new();
            for cookie in list.cookies() {
                jar.add(cookie.clone(), now()).unwrap();
            }
            let link = Url::parse("http://example.com/").unwrap();
            let header = jar.header_for(&link, now());
            assert_eq!(header.is_none(), list.refused_count() == 1);
            let Some(header) = header else { continue };
            assert!(!header.contains(char::is_control), "{number:#x}");
            assert_eq!(header.split(';').count(), 1, "{number:#x}");
            assert_eq!(header.split_once('='), Some((&*name, &*value)));
        }
    }
}

#[test]
fn a_link_with_a_host_without_end() {
    let jar = jar(".example.com TRUE / FALSE 0 sid 1");
    let link = format!("http://{}example.com/", "a.".repeat(1_000_000));
    // Whether such a link is one is up to the `url` crate.
    if let Ok(link) = Url::parse(&link) {
        let start = Instant::now();
        jar.header_for(&link, now());
        assert!(start.elapsed() < LONG);
    }
}

#[test]
fn a_full_jar_answers_quickly() {
    let mut jar = CookieJar::new();
    let list = {
        let value = "v".repeat(1000);
        let mut text = String::new();
        for number in 0..CookieJar::MAX_COOKIES {
            text.push_str(&format!(
                ".example.com\tTRUE\t/a\tTRUE\t0\tn{number}\t{value}\n"
            ));
        }
        read(text.as_bytes()).unwrap()
    };
    let start = Instant::now();
    let cookies: Vec<Cookie> = list.import_for("example.com").unwrap();
    for cookie in cookies {
        jar.add(cookie, now()).unwrap();
    }
    let read = CookieJar::from_bytes(&jar.to_bytes()).unwrap();
    assert_eq!(read.len(), CookieJar::MAX_COOKIES);
    let link = Url::parse("https://example.com/a").unwrap();
    assert_eq!(read.cookies_for(&link, now()).len(), read.len());
    assert_eq!(read.sites().len(), 1);
    assert!(start.elapsed() < LONG);
}
