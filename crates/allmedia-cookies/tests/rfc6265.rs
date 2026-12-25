//! Which cookies go with a request, and in which order: RFC 6265 5.1.3, 5.1.4
//! and 5.4.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_cookies::CookieJar;
use common::{at, cookies, header, jar, now, url};

// 5.1.3, domain match.

#[test]
fn a_domain_cookie_goes_to_the_domain_and_every_host_under_it() {
    let jar = jar(".example.com TRUE / FALSE 0 sid 1");
    for link in [
        "http://example.com/",
        "http://www.example.com/",
        "http://a.b.example.com/",
        // The port and the case of the letters make no difference.
        "http://WWW.Example.com:8080/",
    ] {
        assert_eq!(header(&jar, link), "sid=1", "{link}");
    }
}

#[test]
fn a_host_only_cookie_goes_to_its_host_alone() {
    let jar = jar("www.example.com FALSE / FALSE 0 sid 1");
    assert_eq!(header(&jar, "http://www.example.com/"), "sid=1");
    for link in ["http://a.www.example.com/", "http://example.com/"] {
        assert_eq!(header(&jar, link), "", "{link}");
    }
}

#[test]
fn a_host_that_only_looks_alike_gets_nothing() {
    let jar = jar("
        .example.com TRUE / FALSE 0 domain 1
        example.com FALSE / FALSE 0 host 1");
    for link in [
        "http://notexample.com/",
        "http://not-example.com/",
        "http://example.com.evil.test/",
        "http://www.example.com.evil.test/",
        "http://example.co/",
        "http://example.org/",
        "http://com/",
        // The name is in the link, but it is not the host.
        "http://evil.test/example.com",
        "http://example.com@evil.test/",
        // Another name to the DNS, and to browsers.
        "http://example.com./",
        // The `a` is Cyrillic.
        "http://ex\u{430}mple.com/",
    ] {
        assert_eq!(header(&jar, link), "", "{link}");
    }
}

#[test]
fn an_address_matches_only_itself() {
    let jar = jar("
        192.0.2.7 TRUE / FALSE 0 v4 1
        [2001:db8::7] TRUE / FALSE 0 v6 1");
    assert_eq!(header(&jar, "http://192.0.2.7/"), "v4=1");
    // The same address, written another way.
    assert_eq!(header(&jar, "http://0xc0.0.2.7:8080/"), "v4=1");
    assert_eq!(header(&jar, "http://[2001:db8::7]/"), "v6=1");
    assert_eq!(header(&jar, "http://[2001:DB8:0:0::7]/"), "v6=1");
    for link in [
        "http://192.0.2.70/",
        "http://1.192.0.2/",
        "http://192.0.2.7.example.com/",
        "http://[2001:db8::17]/",
    ] {
        assert_eq!(header(&jar, link), "", "{link}");
    }
}

#[test]
fn a_part_of_an_address_is_no_domain_of_it() {
    // Read as an address, like every host that ends in a number.
    let jar = jar("0.2.7 TRUE / FALSE 0 part 1");
    assert_eq!(header(&jar, "http://192.0.2.7/"), "");
}

// 5.1.4, path match.

#[test]
fn a_path_covers_itself_and_what_is_under_it() {
    let jar = jar("example.com FALSE /foo FALSE 0 sid 1");
    for link in [
        "http://example.com/foo",
        "http://example.com/foo/",
        "http://example.com/foo/bar",
        "http://example.com/foo?a=/b",
    ] {
        assert_eq!(header(&jar, link), "sid=1", "{link}");
    }
    for link in [
        "http://example.com/foobar",
        "http://example.com/",
        "http://example.com",
        "http://example.com/bar/foo",
        "http://example.com/Foo",
        "http://example.com/?/foo",
        // Where the request really goes.
        "http://example.com/foo/../bar",
    ] {
        assert_eq!(header(&jar, link), "", "{link}");
    }
}

#[test]
fn a_path_that_ends_in_a_slash_leaves_out_the_name_without_it() {
    let jar = jar("example.com FALSE /foo/ FALSE 0 sid 1");
    assert_eq!(header(&jar, "http://example.com/foo/"), "sid=1");
    assert_eq!(header(&jar, "http://example.com/foo/bar"), "sid=1");
    assert_eq!(header(&jar, "http://example.com/foo"), "");
}

// 5.4, selection.

#[test]
fn a_secure_cookie_is_not_sent_in_the_clear() {
    let jar = jar("
        .example.com TRUE / TRUE 0 secure 1
        .example.com TRUE / FALSE 0 plain 1");
    assert_eq!(header(&jar, "https://example.com/"), "secure=1; plain=1");
    assert_eq!(header(&jar, "http://example.com/"), "plain=1");
}

#[test]
fn a_secure_cookie_is_sent_to_this_computer() {
    let jar = jar("
        localhost FALSE / TRUE 0 name 1
        app.localhost FALSE / TRUE 0 under 1
        127.0.0.1 FALSE / TRUE 0 v4 1
        ::1 FALSE / TRUE 0 v6 1
        192.168.0.10 FALSE / TRUE 0 lan 1");
    assert_eq!(header(&jar, "http://localhost:3000/"), "name=1");
    assert_eq!(header(&jar, "http://app.localhost/"), "under=1");
    assert_eq!(header(&jar, "http://127.0.0.1:3000/"), "v4=1");
    assert_eq!(header(&jar, "http://[::1]:3000/"), "v6=1");
    // On the same network is not on the same computer.
    assert_eq!(header(&jar, "http://192.168.0.10/"), "");
    assert_eq!(header(&jar, "https://192.168.0.10/"), "lan=1");
}

#[test]
fn a_cookie_of_localhost_is_not_for_the_names_under_it() {
    let jar = jar("localhost TRUE / FALSE 0 sid 1");
    assert_eq!(header(&jar, "http://localhost/"), "sid=1");
    assert_eq!(header(&jar, "http://app.localhost/"), "");
}

#[test]
fn a_cookie_ends_at_its_date() {
    let jar = jar("example.com FALSE / FALSE 1798195200 sid 1");
    let link = url("http://example.com/");
    assert_eq!(
        jar.header_for(&link, at(1_798_195_199)).as_deref(),
        Some("sid=1")
    );
    assert_eq!(jar.header_for(&link, at(1_798_195_200)), None);
    assert_eq!(jar.header_for(&link, at(1_798_195_201)), None);
}

#[test]
fn a_session_cookie_has_no_end() {
    let jar = jar("example.com FALSE / FALSE 0 sid 1");
    let link = url("http://example.com/");
    assert!(jar.header_for(&link, at(u64::from(u32::MAX))).is_some());
}

#[test]
fn only_web_links_get_cookies() {
    let jar = jar("example.com FALSE / FALSE 0 sid 1");
    for link in [
        "ftp://example.com/",
        "ws://example.com/",
        "file://example.com/a",
        "data:text/plain,example.com",
    ] {
        assert_eq!(header(&jar, link), "", "{link}");
    }
}

#[test]
fn no_cookie_is_no_header() {
    let jar = CookieJar::new();
    assert_eq!(jar.header_for(&url("https://example.com/"), now()), None);
}

// 5.4, order.

#[test]
fn longer_paths_come_first_and_then_older_cookies() {
    let jar = jar("
        .example.com TRUE / FALSE 0 root-1 a
        .example.com TRUE /a FALSE 0 a-1 b
        www.example.com FALSE /a/b FALSE 0 b-1 c
        www.example.com FALSE / FALSE 0 root-2 d
        www.example.com FALSE /a FALSE 0 a-2 e
        .example.com TRUE /a/b FALSE 0 b-2 f");
    assert_eq!(
        header(&jar, "http://www.example.com/a/b/c"),
        "b-1=c; b-2=f; a-1=b; a-2=e; root-1=a; root-2=d"
    );
}

#[test]
fn a_cookie_that_is_replaced_keeps_its_place() {
    let mut jar = jar("
        example.com FALSE / FALSE 0 first 1
        example.com FALSE / FALSE 0 second 1");
    for cookie in cookies("example.com FALSE / FALSE 0 first 2") {
        jar.add(cookie, now()).unwrap();
    }
    assert_eq!(header(&jar, "http://example.com/"), "first=2; second=1");
}
