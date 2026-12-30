//! Adding, replacing, removing and listing.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_cookies::{Cookie, CookieJar, CookieList, Error, Source};
use common::{NOW, at, cookies, cookies_txt, header, jar, now};

#[test]
fn a_cookie_replaces_one_with_its_name_domain_and_path() {
    let mut jar = jar("
        .example.com TRUE / FALSE 0 sid old
        .example.com TRUE /a FALSE 0 sid path
        www.example.com FALSE / FALSE 0 sid domain
        .example.com TRUE / FALSE 0 SID name");
    assert_eq!(jar.len(), 4);
    for cookie in cookies(".example.com TRUE / TRUE 1893456000 sid new") {
        jar.add(cookie, now()).unwrap();
    }
    assert_eq!(jar.len(), 4);
    assert_eq!(header(&jar, "https://example.com/"), "sid=new; SID=name");
    // The new one is secure, and nothing of the old one is left.
    assert_eq!(header(&jar, "http://example.com/"), "SID=name");
}

/// Browsers keep both and send both.
#[test]
fn a_cookie_for_one_host_and_one_for_all_are_two() {
    let jar = jar("
        .example.com TRUE / FALSE 0 sid all
        example.com FALSE / FALSE 0 sid host");
    assert_eq!(header(&jar, "http://example.com/"), "sid=all; sid=host");
    assert_eq!(header(&jar, "http://www.example.com/"), "sid=all");
}

/// A site that changed from one kind to the other would be sent its old
/// cookie as well.
#[test]
fn an_import_replaces_all_of_the_site() {
    let new = "example.com FALSE / FALSE 0 sid new
        other.example FALSE / FALSE 0 sid other";
    let mut jar = jar(".example.com TRUE / FALSE 0 sid old
        www.example.com FALSE / FALSE 0 b 1
        .example.org TRUE / FALSE 0 c 1");
    let mut added = jar.clone();
    added.add(cookies(new).remove(0), now()).unwrap();
    assert_eq!(header(&added, "http://example.com/"), "sid=old; sid=new");

    let list = CookieList::from_cookies_txt(cookies_txt(new).as_bytes()).unwrap();
    let imported = jar.import(list.clone(), "https://www.example.com/a", at(NOW + 5));
    assert_eq!(header(&jar, "http://example.com/"), "sid=new");
    assert_eq!(header(&jar, "http://www.example.com/"), "");
    assert_eq!(header(&jar, "http://example.org/"), "c=1");
    let [site, other] = &jar.sites()[..] else {
        panic!("two sites");
    };
    assert_eq!(site, &imported.unwrap());
    assert_eq!((site.name.as_str(), site.cookies), ("example.com", 1));
    assert_eq!(site.source, Some(Source::CookiesTxt));
    assert_eq!(site.added, at(NOW + 5));
    assert_eq!(other.source, None);

    // A name under this one is no part of it.
    let local = "localhost FALSE / FALSE 0 a 1
        a.localhost FALSE / FALSE 0 b 1";
    let local = CookieList::from_cookies_txt(cookies_txt(local).as_bytes()).unwrap();
    let imported = CookieJar::new().import(local, "localhost", now()).unwrap();
    assert_eq!((imported.name.as_str(), imported.cookies), ("localhost", 1));

    // What can't be imported takes nothing away.
    let before = jar.to_bytes();
    let error = jar.import(list.clone(), "example.org", now()).unwrap_err();
    assert!(matches!(error, Error::NothingForSite));
    let error = jar.import(list, "co.uk", now()).unwrap_err();
    assert!(matches!(error, Error::NotASite));
    assert_eq!(jar.to_bytes(), before);
}

#[test]
fn a_site_says_when_all_of_it_has_ended() {
    let ends = |lines| {
        let site = jar(lines).sites().remove(0);
        (site.ends, site.is_expired(at(2000)))
    };
    let (one, two) = (
        "a.example.com FALSE / FALSE 1000 a 1",
        "example.com FALSE / FALSE 2000 b 1",
    );
    assert_eq!(ends(one), (Some(at(1000)), true));
    let both = format!("{one}\n{two}");
    assert_eq!(ends(&both), (Some(at(2000)), true));
    let later = format!("{both}\n.example.com TRUE / FALSE 2001 c 1");
    assert_eq!(ends(&later), (Some(at(2001)), false));
    // One that has no end is always there.
    let session = format!("{both}\n.example.com TRUE / FALSE 0 c 1");
    assert_eq!(ends(&session), (None, false));
}

const SITES: &str = "
    .example.com TRUE / FALSE 0 a 1
    www.example.com FALSE / FALSE 0 b 1
    notexample.com FALSE / FALSE 0 c 1
    .example.co.uk TRUE / FALSE 0 d 1
    other.co.uk FALSE / FALSE 1893456000 e 1
    127.0.0.1 FALSE / FALSE 0 f 1
    127.0.0.2 FALSE / FALSE 0 g 1
    localhost FALSE / FALSE 0 h 1
    www.localhost FALSE / FALSE 0 i 1
    .a.www.localhost TRUE / FALSE 0 j 1
    www.www.localhost FALSE / FALSE 0 k 1";

fn listed(jar: &CookieJar) -> Vec<(String, usize)> {
    jar.sites()
        .into_iter()
        .map(|site| (site.name, site.cookies))
        .collect()
}

#[test]
fn sites_are_listed_with_what_they_have() {
    let all = [
        ("127.0.0.1", 1),
        ("127.0.0.2", 1),
        ("example.co.uk", 1),
        ("example.com", 2),
        ("localhost", 1),
        ("notexample.com", 1),
        ("other.co.uk", 1),
        ("www.localhost", 3),
    ];
    assert_eq!(
        listed(&jar(SITES)),
        all.map(|(name, cookies)| (name.to_owned(), cookies))
    );
    assert!(CookieJar::new().sites().is_empty());
}

#[test]
fn a_site_says_when_it_was_added_last() {
    let mut jar = jar(".example.com TRUE / FALSE 0 a 1");
    let add = |jar: &mut CookieJar, line, seconds| {
        for cookie in cookies(line) {
            jar.add(cookie, at(seconds)).unwrap();
        }
    };
    assert_eq!(jar.sites()[0].added, now());
    add(&mut jar, "www.example.com FALSE / FALSE 0 b 1", NOW + 60);
    assert_eq!(jar.sites()[0].added, at(NOW + 60));
    // Replacing is adding, too.
    add(&mut jar, ".example.com TRUE / FALSE 0 a 2", NOW + 120);
    assert_eq!(jar.sites()[0].added, at(NOW + 120));
    // A clock that was set back does not make the site older.
    add(&mut jar, "www.example.com FALSE / FALSE 0 c 1", NOW - 60);
    assert_eq!(jar.sites()[0].added, at(NOW + 120));
}

#[test]
fn removing_a_site_removes_all_of_it_and_nothing_else() {
    let mut jar = jar(SITES);
    assert_eq!(jar.remove_site("example.com"), 2);
    assert_eq!(header(&jar, "http://www.example.com/"), "");
    assert_eq!(header(&jar, "http://notexample.com/"), "c=1");
    assert_eq!(jar.remove_site("example.com"), 0);
    assert_eq!(jar.remove_site("example.co.uk"), 1);
    assert_eq!(header(&jar, "http://other.co.uk/"), "e=1");
    assert_eq!(jar.remove_site("127.0.0.1"), 1);
    assert_eq!(jar.len(), 7);
    // Every name in the list can be removed.
    for site in jar.sites() {
        assert_eq!(jar.remove_site(&site.name), site.cookies, "{site:?}");
    }
    assert!(jar.is_empty());
}

/// Otherwise what the user calls the site and what it is called here would
/// leave the cookies in, and nobody would know.
#[test]
fn a_site_can_be_removed_by_any_of_its_names() {
    for name in [
        "www.example.com",
        "https://www.example.com/a",
        "mail.example.com",
    ] {
        assert_eq!(jar(SITES).remove_site(name), 2, "{name}");
    }
    for name in ["", "com", "co.uk", "not a site"] {
        assert_eq!(jar(SITES).remove_site(name), 0, "{name}");
    }
}

/// `localhost` belongs to nobody else, but it is no public suffix either: what
/// is under it is a site of its own, also when that is called `www`.
#[test]
fn www_localhost_is_not_localhost() {
    for host in ["www.localhost", "a.www.localhost", "www.www.localhost"] {
        let mut jar = jar(&format!(
            "{host} FALSE / FALSE 0 a 1
             localhost FALSE / FALSE 0 b 1"
        ));
        let sites = [("localhost", 1), ("www.localhost", 1)];
        assert_eq!(
            listed(&jar),
            sites.map(|(name, cookies)| (name.to_owned(), cookies))
        );
        assert_eq!(jar.remove_site("www.localhost"), 1, "{host}");
        assert_eq!(header(&jar, &format!("http://{host}/")), "");
        assert_eq!(header(&jar, "http://localhost/"), "b=1");
    }
}

#[test]
fn expired_cookies_are_dropped() {
    let mut jar = jar(SITES);
    assert_eq!(jar.drop_expired(now()), 0);
    assert_eq!(jar.drop_expired(at(1_893_456_000)), 1);
    assert!(listed(&jar).iter().all(|(name, _)| name != "other.co.uk"));
}

#[test]
fn a_full_jar_takes_no_new_cookie_but_a_newer_one() {
    let mut jar = CookieJar::new();
    let mut lines = String::new();
    for number in 0..CookieJar::MAX_COOKIES {
        lines.push_str(&format!(".example.com TRUE / FALSE 0 n{number} old\n"));
    }
    let all: Vec<Cookie> = cookies(&lines);
    for cookie in all {
        jar.add(cookie, now()).unwrap();
    }
    let one = |line| cookies(line).remove(0);
    assert!(matches!(
        jar.add(one(".example.com TRUE / FALSE 0 new 1"), now()),
        Err(Error::TooManyCookies { limit: 10_000 })
    ));
    assert_eq!(jar.len(), CookieJar::MAX_COOKIES);
    jar.add(one(".example.com TRUE / FALSE 0 n0 new"), now())
        .unwrap();
    assert!(header(&jar, "http://example.com/").starts_with("n0=new; n1=old; "));
}
