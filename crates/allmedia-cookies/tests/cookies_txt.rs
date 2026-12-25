//! Reading `cookies.txt`, and keeping the cookies of one site.

#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use allmedia_cookies::{Cookie, CookieJar, CookieList, Error, Place, Reason};
use common::{at, cookies, header, now};

/// Every variation of the format, good and bad.
const FILE: &[u8] = include_bytes!("files/cookies.txt");

fn list() -> CookieList {
    CookieList::from_cookies_txt(FILE).unwrap()
}

fn cookie(name: &str) -> Cookie {
    let list = list();
    let mut found = list.cookies().iter().filter(|cookie| cookie.name() == name);
    let cookie = found.next().unwrap_or_else(|| panic!("no cookie {name}"));
    cookie.clone()
}

/// So that no editor or Git setting takes out what is tested.
#[test]
fn the_file_has_the_odd_bytes() {
    assert!(FILE.starts_with(b"\xef\xbb\xbf#"));
    let has = |bytes: &[u8]| FILE.windows(bytes.len()).any(|window| window == bytes);
    assert!(has(b"\r\n") && has(b"\0") && has(b"\xff") && has(b"\n\n"));
    assert!(!FILE.ends_with(b"\n"));
}

#[test]
fn every_good_line_is_read() {
    let names: Vec<_> = list()
        .cookies()
        .iter()
        .map(|cookie| cookie.name().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "sid",
            "host",
            "http",
            "session",
            "no-date",
            "fraction",
            "no-dot",
            "odd-flag",
            "both",
            "empty",
            "cut-off",
            "no-path",
            "odd value",
            "expired",
            "address",
            "sid",
            "last"
        ]
    );
}

#[test]
fn every_bad_line_is_reported_by_its_number() {
    let list = list();
    let refused: Vec<_> = list
        .refused()
        .iter()
        .map(|refused| match refused.place {
            Place::Line(line) => (line, refused.reason),
            Place::Item(_) => panic!("a file has lines"),
        })
        .collect();
    assert_eq!(
        refused,
        [
            (22, Reason::Fields),
            (23, Reason::Fields),
            (24, Reason::Fields),
            (25, Reason::Flag),
            (26, Reason::Flag),
            (27, Reason::Expiry),
            (28, Reason::Expiry),
            (29, Reason::NoName),
            (30, Reason::Path),
            (31, Reason::PublicSuffix),
            (32, Reason::PublicSuffix),
            (33, Reason::Domain),
            (34, Reason::Domain),
            (35, Reason::Separator),
            (36, Reason::ControlCharacter),
            (37, Reason::ControlCharacter),
            (38, Reason::NotText),
            (39, Reason::Fields),
        ]
    );
    assert_eq!(list.refused_count(), refused.len());
    assert_eq!(
        list.refused()[0].to_string(),
        "line 22: not seven fields with tabs between them"
    );
}

#[test]
fn the_fields_of_a_line() {
    let sid = cookie("sid");
    assert_eq!(sid.value(), "made-up-1");
    assert_eq!(sid.domain(), "example.com");
    assert_eq!(sid.path(), "/");
    assert!(!sid.host_only() && sid.secure() && !sid.http_only());
    assert_eq!(sid.expires(), Some(at(1_893_456_000)));

    let host = cookie("host");
    assert_eq!(host.domain(), "www.example.com");
    assert!(host.host_only() && !host.secure());

    let http = cookie("http");
    assert_eq!((http.domain(), http.path()), ("example.com", "/account"));
    assert!(http.http_only() && !http.host_only());

    let both = cookie("both");
    assert_eq!(both.domain(), "example.com");
    assert!(both.http_only() && both.host_only() && both.secure());
}

#[test]
fn session_cookies_have_no_date() {
    for name in ["session", "no-date", "last"] {
        assert_eq!(cookie(name).expires(), None, "{name}");
        assert!(!cookie(name).is_expired(now()), "{name}");
    }
    assert_eq!(cookie("fraction").expires(), Some(at(1_893_456_000)));
    assert!(cookie("expired").is_expired(now()));
}

/// Files disagree about which of the two marks a cookie for all hosts.
#[test]
fn a_dot_or_the_flag_makes_a_cookie_for_all_hosts() {
    for name in ["sid", "no-dot", "odd-flag"] {
        assert!(!cookie(name).host_only(), "{name}");
        assert_eq!(cookie(name).domain(), "example.com", "{name}");
    }
}

#[test]
fn values_are_kept_as_they_are() {
    assert_eq!(cookie("session").value(), "made-up-4");
    assert_eq!(cookie("empty").value(), "");
    assert_eq!(cookie("cut-off").value(), "");
    assert_eq!(cookie("odd value").value(), "a=b \"c\", d==");
    assert_eq!(cookie("no-path").path(), "/");
}

#[test]
fn a_file_is_read_from_the_disk() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files/cookies.txt");
    let read = CookieList::open_cookies_txt(&path).unwrap();
    assert_eq!(read.cookies(), list().cookies());
    let nowhere = path.with_file_name("not-there.txt");
    assert!(matches!(
        CookieList::open_cookies_txt(&nowhere),
        Err(Error::Io(_))
    ));
}

#[test]
fn what_is_no_cookies_file_gives_no_cookies() {
    let page = b"<!DOCTYPE html>\n<html>\n<body>Sign in</body>\n</html>\n";
    let list = CookieList::from_cookies_txt(page).unwrap();
    assert_eq!((list.cookies().len(), list.refused_count()), (0, 4));

    let list = CookieList::from_cookies_txt(b"").unwrap();
    assert_eq!((list.cookies().len(), list.refused_count()), (0, 0));
}

const MANY_SITES: &str = "
    .example.com TRUE / FALSE 0 all 1
    example.com FALSE / FALSE 0 host 1
    www.example.com FALSE / FALSE 0 www 1
    .photos.example.com TRUE / FALSE 0 photos 1
    mail.example.com FALSE / FALSE 0 mail 1
    .notexample.com TRUE / FALSE 0 alike 1
    .example.com.evil.test TRUE / FALSE 0 longer 1
    .example.org TRUE / FALSE 0 other 1
    .example.co.uk TRUE / FALSE 0 british 1
    192.0.2.7 FALSE / FALSE 0 address 1";

fn imported(site: &str) -> Vec<String> {
    let text = MANY_SITES
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join("\t"))
        .collect::<Vec<_>>()
        .join("\n");
    CookieList::from_cookies_txt(text.as_bytes())
        .unwrap()
        .import_for(site)
        .unwrap()
        .iter()
        .map(|cookie| cookie.name().to_owned())
        .collect()
}

#[test]
fn only_the_cookies_of_the_named_site_are_kept() {
    let example = ["all", "host", "www", "photos", "mail"];
    for site in [
        "example.com",
        "www.example.com",
        " Example.com ",
        ".example.com",
        "https://www.example.com/watch?v=1",
    ] {
        assert_eq!(imported(site), example, "{site}");
    }
    assert_eq!(imported("example.org"), ["other"]);
    assert_eq!(imported("example.co.uk"), ["british"]);
    assert_eq!(imported("192.0.2.7"), ["address"]);
    assert_eq!(imported("example.net"), [""; 0]);
}

/// The host gets what its domain set for all hosts, and nothing that is only
/// for its neighbours or for the domain itself.
#[test]
fn a_host_named_as_the_site_brings_no_neighbours() {
    assert_eq!(imported("photos.example.com"), ["all", "photos"]);
    assert_eq!(imported("a.photos.example.com"), ["all", "photos"]);
}

#[test]
fn a_name_many_sites_share_is_no_site() {
    for site in [
        "",
        "com",
        "co.uk",
        ".co.uk",
        "example",
        "not a site",
        "https://",
    ] {
        let list = CookieList::from_cookies_txt(FILE).unwrap();
        assert!(
            matches!(list.import_for(site), Err(Error::NotASite)),
            "{site}"
        );
    }
}

#[test]
fn from_the_file_to_the_header() {
    let mut jar = CookieJar::new();
    for cookie in list().import_for("example.com").unwrap() {
        jar.add(cookie, now()).unwrap();
    }
    jar.drop_expired(now());
    assert_eq!(
        header(&jar, "https://www.example.com/account/posts"),
        "http=made-up-3; sid=made-up-1; host=made-up-2; session=made-up-4; \
         no-date=made-up-5; fraction=made-up-6; no-dot=made-up-7; odd-flag=made-up-8; \
         empty=; cut-off=; no-path=made-up-10; odd value=a=b \"c\", d==; last=made-up-15"
    );
    assert_eq!(header(&jar, "https://example.org/"), "");
}

#[test]
fn letters_that_are_not_ascii_are_kept() {
    let cookie = &cookies("example.com FALSE / FALSE 0 n\u{e4}me \u{44f}")[0];
    assert_eq!((cookie.name(), cookie.value()), ("n\u{e4}me", "\u{44f}"));
}
