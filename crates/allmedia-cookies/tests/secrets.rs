//! The value of a cookie never shows: not in the `Debug` of anything public,
//! not in an error.

#![allow(clippy::unwrap_used)]

mod common;

use std::fmt::{Debug, Display};

use allmedia_cookies::{CookieJar, CookieList, Error};
use common::{jar, now, url};

/// Stands wherever a value could, and nowhere else.
const SECRET: &str = "HUNTER2";

fn debug(thing: &impl Debug) {
    for shown in [format!("{thing:?}"), format!("{thing:#?}")] {
        assert!(!shown.to_uppercase().contains(SECRET), "{shown}");
        // Nor how long it is, or a part of it.
        assert!(!shown.contains("HUNT"), "{shown}");
    }
}

fn shown(thing: &(impl Debug + Display)) {
    debug(thing);
    let text = thing.to_string();
    assert!(!text.is_empty() && !text.contains("HUNT"), "{text}");
}

fn error(error: &Error) {
    shown(error);
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        shown(&error);
        cause = error.source();
    }
}

#[test]
fn not_in_what_holds_it() {
    let jar = jar(&format!(
        "#HttpOnly_.example.com TRUE / TRUE 1893456000 sid {SECRET}
         .example.org TRUE / FALSE 0 sid {SECRET}"
    ));
    // It is there.
    let link = url("https://example.com/");
    assert!(jar.header_for(&link, now()).unwrap().contains(SECRET));

    debug(&jar);
    debug(&jar.clone());
    let seen = format!("{jar:?}");
    assert!(
        seen.contains("example.com") && !seen.contains("sid"),
        "{seen}"
    );
    for site in jar.sites() {
        debug(&site);
    }
    let cookies = jar.cookies_for(&link, now());
    assert_eq!(cookies.len(), 1);
    debug(&cookies);
    debug(cookies[0]);
    // What is no secret can be seen.
    let seen = format!("{:?}", cookies[0]);
    assert!(seen.contains("sid") && seen.contains("example.com") && seen.contains("(hidden)"));
}

#[test]
fn not_in_a_list_or_its_bad_lines() {
    let mut lines = vec![format!("example.com\tFALSE\t/\tFALSE\t0\tsid\t{SECRET}")];
    // In every field of a line, because in a broken line nobody knows which
    // field it is in.
    for field in 0..7 {
        let mut fields = ["exam ple.com", "maybe", "path", "maybe", "never", "", "a;b"];
        fields[field] = SECRET;
        lines.push(fields.join("\t"));
        lines.push(fields.join(" "));
        lines.push(fields[..=field].join("\t"));
    }
    // And with each kind of fault in the value itself.
    for value in [
        format!("{SECRET};"),
        format!("{SECRET}\r{SECRET}"),
        format!("{SECRET}\0"),
        SECRET.repeat(1000),
        format!("{SECRET}\t{SECRET}"),
    ] {
        lines.push(format!("example.com\tFALSE\t/\tFALSE\t0\tsid\t{value}"));
    }
    lines.push(format!("{SECRET}\tFALSE\t/\tFALSE\t0\tsid\t{SECRET}"));

    let list = CookieList::from_cookies_txt(lines.join("\n").as_bytes()).unwrap();
    assert_eq!(list.cookies().len(), 1);
    assert_eq!(list.refused_count(), lines.len() - 1);
    debug(&list);
    for refused in list.refused() {
        shown(refused);
        shown(&refused.place);
        shown(&refused.reason);
    }
    error(&list.import_for(SECRET).unwrap_err());
}

#[test]
fn not_in_what_is_said_about_bad_json() {
    let cookie = r#""name":"sid","domain":"example.com","path":"/""#;
    for json in [
        format!(r#""{SECRET}""#),
        format!(r#"{{"value":"{SECRET}"}}"#),
        format!(r#"[{SECRET}]"#),
        format!(r#"["{SECRET}" "{SECRET}"]"#),
        format!(r#"[{{{cookie},"value":"{SECRET}"#),
        format!("[{{{cookie},\"value\":\"{SECRET}\n\"}}]"),
    ] {
        error(&CookieList::from_browser_json(json.as_bytes()).unwrap_err());
    }
}

/// The list can be read, and the one cookie in it is refused.
#[test]
fn not_in_what_is_said_about_a_refused_cookie() {
    let refused = |cookie: &str| {
        let json = format!("[{cookie}]");
        let list = CookieList::from_browser_json(json.as_bytes()).unwrap();
        assert_eq!(list.cookies(), [], "{cookie}");
        assert_eq!(list.refused_count(), 1, "{cookie}");
        debug(&list);
        for refused in list.refused() {
            shown(refused);
            shown(&refused.place);
            shown(&refused.reason);
        }
        error(&list.import_for(SECRET).unwrap_err());
    };
    refused(&format!(r#""{SECRET}""#));
    refused(&format!(r#"["{SECRET}"]"#));
    refused(&format!(r#"{{"{SECRET}":"{SECRET}"}}"#));
    refused(&format!(r#"{{"value":"{SECRET}","value":"{SECRET}"}}"#));

    // A whole one, with the secret in each field: as a text where there is
    // none, in a list, in an object, and cut in the middle of a character.
    let fields = [
        ("name", r#""sid""#),
        ("value", r#""made-up""#),
        ("domain", r#"".example.com""#),
        ("hostOnly", "false"),
        ("path", r#""/""#),
        ("secure", "true"),
        ("httpOnly", "true"),
        ("session", "false"),
        ("expirationDate", "1893456000"),
        ("partitionKey", "null"),
    ];
    for (wrong, _) in fields {
        for value in [
            format!(r#""{SECRET};""#),
            format!(r#"["{SECRET}"]"#),
            format!(r#"{{"{SECRET}":"{SECRET}"}}"#),
            format!(r#"{{"topLevelSite":"{SECRET}"}}"#),
            format!(r#""{SECRET}\ud83d""#),
        ] {
            let cookie = fields.map(|(field, right)| {
                let value = if field == wrong { &value } else { right };
                format!(r#""{field}":{value}"#)
            });
            refused(&format!("{{{}}}", cookie.join(",")));
        }
    }
}

#[test]
fn not_in_what_is_said_about_a_damaged_jar() {
    let whole = jar(&format!("example.com FALSE / FALSE 0 sid {SECRET}")).to_bytes();
    let text = String::from_utf8(whole).unwrap();
    assert!(text.contains(SECRET));
    for end in 0..text.len() {
        error(&CookieJar::from_bytes(&text.as_bytes()[..end]).unwrap_err());
    }
    for (is, becomes) in [
        ("\"secure\":false", format!("\"secure\":\"{SECRET}\"")),
        ("\"version\":1", format!("\"version\":\"{SECRET}\"")),
        ("\"version\":1", "\"version\":2".to_owned()),
        ("\"added\":", format!("\"added\":\"{SECRET}\",\"a\":")),
    ] {
        let damaged = text.replace(is, &becomes);
        assert_ne!(damaged, text);
        error(&CookieJar::from_bytes(damaged.as_bytes()).unwrap_err());
    }
}
