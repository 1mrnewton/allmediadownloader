//! Reading the cookies a browser extension sends.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_cookies::{CookieList, Error, Place, Reason, Refused};
use common::{at, now};

/// As the browsers give them, with every field they have.
const COOKIES: &str = include_str!("files/browser.json");

fn read(json: &str) -> CookieList {
    CookieList::from_browser_json(json.as_bytes()).unwrap()
}

/// The first cookie of the file with one field given another value, or taken
/// out.
fn with(field: &str, value: Option<&str>) -> CookieList {
    let mut cookies: Vec<serde_json::Map<_, _>> = serde_json::from_str(COOKIES).unwrap();
    let mut cookie = cookies.swap_remove(0);
    match value {
        Some(value) => cookie.insert(field.to_owned(), serde_json::from_str(value).unwrap()),
        None => cookie.remove(field),
    };
    read(&serde_json::to_string(&[cookie]).unwrap())
}

fn reason(list: &CookieList) -> Reason {
    assert_eq!(list.cookies(), []);
    let [Refused { place, reason }] = list.refused() else {
        panic!("one cookie is refused");
    };
    assert_eq!(*place, Place::Item(1));
    *reason
}

#[test]
fn the_fields_of_a_cookie() {
    let list = read(COOKIES);
    assert_eq!(list.refused(), []);
    let [sid, host, apart] = list.cookies() else {
        panic!("three cookies");
    };

    assert_eq!((sid.name(), sid.value()), ("sid", "made-up-1"));
    assert_eq!((sid.domain(), sid.path()), ("example.com", "/"));
    assert!(!sid.host_only() && sid.secure() && sid.http_only());
    // The fraction is kept as far as a millisecond goes.
    let expires = at(1_893_456_000) + std::time::Duration::from_millis(250);
    assert_eq!(sid.expires(), Some(expires));

    assert_eq!((host.name(), host.value()), ("theme", "dark"));
    assert_eq!(
        (host.domain(), host.path()),
        ("www.example.com", "/settings")
    );
    assert!(host.host_only() && !host.secure() && !host.http_only());
    assert_eq!(host.expires(), None);

    assert_eq!(apart.name(), "partitioned");
}

#[test]
fn a_session_cookie_has_no_date_whatever_else_is_there() {
    assert_eq!(with("session", Some("true")).cookies()[0].expires(), None);
    assert_eq!(with("expirationDate", None).cookies()[0].expires(), None);
    assert_eq!(
        with("expirationDate", Some("null")).cookies()[0].expires(),
        None
    );
}

#[test]
fn dates_out_of_range_are_taken_to_its_ends() {
    let past = with("expirationDate", Some("-5.5"));
    assert!(past.cookies()[0].is_expired(now()));
    let whole = with("expirationDate", Some("1893456000"));
    assert_eq!(whole.cookies()[0].expires(), Some(at(1_893_456_000)));
    let never = with("expirationDate", Some("1e300"));
    assert!(!never.cookies()[0].is_expired(at(200_000_000_000)));
}

#[test]
fn a_field_browsers_always_give_has_to_be_there() {
    for field in [
        "name", "value", "domain", "hostOnly", "path", "secure", "httpOnly", "session",
    ] {
        assert_eq!(reason(&with(field, None)), Reason::Missing { field });
        for other in ["null", "5", "[true]", "{}"] {
            let list = with(field, Some(other));
            assert_eq!(reason(&list), Reason::Missing { field }, "{other}");
        }
    }
}

/// A date of a session cookie is not looked at, whatever it is.
#[test]
fn a_date_that_is_no_number_is_refused() {
    let list = with("expirationDate", Some("\"2030-01-01\""));
    assert_eq!(reason(&list), Reason::Expiry);

    let json = COOKIES.replace("1893456000.25", "\"2030-01-01\"");
    let session = json.replace("\"session\": false", "\"session\": true");
    assert_ne!(json, session);
    assert_eq!(read(&json).refused_count(), 1);
    assert_eq!(read(&session).refused(), []);
}

#[test]
fn a_bad_cookie_does_not_spoil_the_rest() {
    let mut cookies: Vec<serde_json::Value> = serde_json::from_str(COOKIES).unwrap();
    cookies[1]["value"] = "a\r\nX-Header: b".into();
    let list = read(&serde_json::to_string(&cookies).unwrap());
    assert_eq!(list.cookies().len(), 2);
    let refused = Refused {
        place: Place::Item(2),
        reason: Reason::ControlCharacter,
    };
    assert_eq!(list.refused(), [refused]);
    assert_eq!(
        refused.to_string(),
        "cookie 2: a line break or another control character"
    );
}

/// Those before and after it are read, and the one is named by its place.
#[test]
fn a_cookie_of_the_wrong_kind_is_the_only_one_refused() {
    let cookies: Vec<serde_json::Value> = serde_json::from_str(COOKIES).unwrap();
    let [first, second, third] = &cookies[..] else {
        panic!("three cookies");
    };
    let missing = |field| Reason::Missing { field };
    for (wrong, why) in [
        ("null", Reason::NotAnObject),
        ("5", Reason::NotAnObject),
        ("\"sid=made-up\"", Reason::NotAnObject),
        ("[]", Reason::NotAnObject),
        // As many as a cookie has fields.
        ("[1,2,3,4,5,6,7,8,9,10]", Reason::NotAnObject),
        (r#"{"name":"a","name":"b"}"#, Reason::NotAnObject),
        ("{}", missing("session")),
        (
            &second.to_string().replace("\"dark\"", "5"),
            missing("value"),
        ),
        // Half of a surrogate pair, from a script that cut a text.
        (
            &second.to_string().replace("dark", r"dark\ud83d"),
            missing("value"),
        ),
    ] {
        let list = read(&format!("[{first},{wrong},{third}]"));
        let names: Vec<_> = list.cookies().iter().map(|cookie| cookie.name()).collect();
        assert_eq!(names, ["sid", "partitioned"], "{wrong}");
        let refused = Refused {
            place: Place::Item(2),
            reason: why,
        };
        assert_eq!(list.refused(), [refused], "{wrong}");
    }
    // Nothing else came: the list is one all the same.
    assert_eq!(reason(&read("[1]")), Reason::NotAnObject);
    let said = Reason::NotAnObject.to_string();
    assert_eq!(said, "not an object with the fields of a cookie");
}

#[test]
fn the_same_rules_as_for_a_file() {
    for (field, value, why) in [
        ("domain", "\".co.uk\"", Reason::PublicSuffix),
        ("domain", "\"\"", Reason::Domain),
        ("path", "\"\"", Reason::Path),
        ("name", "\"\"", Reason::NoName),
        ("value", "\"a;b\"", Reason::Separator),
    ] {
        assert_eq!(reason(&with(field, Some(value))), why);
    }
}

/// What a site stored while it was shown inside another says who somebody is
/// there, not here.
#[test]
fn a_cookie_kept_for_another_site_is_left_out() {
    let inside = |site| with("partitionKey", Some(site));
    assert_eq!(inside("null").cookies().len(), 1);
    let own = r#"{"topLevelSite":"https://example.com"}"#;
    assert_eq!(inside(own).cookies().len(), 1);
    for other in [
        r#"{"topLevelSite":"https://example.org"}"#,
        r#"{"topLevelSite":"https://notexample.com"}"#,
        r#"{"topLevelSite":""}"#,
        "{}",
        // Of a kind that says nothing about the site.
        r#"{"topLevelSite":5}"#,
        "\"https://example.com\"",
        "true",
    ] {
        assert_eq!(reason(&inside(other)), Reason::OtherPartition, "{other}");
    }
}

#[test]
fn what_is_no_list_of_cookies_is_an_error() {
    for json in [
        "",
        "null",
        "{}",
        "[",
        "[1",
        "[{}] []",
        "[{},]",
        "[{]",
        "\"[]\"",
        r#"[{"name":1]"#,
        "[{\"name\":\"a\nb\"}]",
        r#"[{"name":"\x"}]"#,
        "\u{feff}[]",
    ] {
        let read = CookieList::from_browser_json(json.as_bytes());
        assert!(matches!(read, Err(Error::NotAList { .. })), "{json}");
    }
    assert!(read("[]").cookies().is_empty());
}
