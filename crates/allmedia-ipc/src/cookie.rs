//! The cookies of one site, which the user has asked the browser extension to
//! hand over. They are as good as a password, so nothing of them is shown but
//! how many there are.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Number;

use crate::request::{Problem, check_text};

/// The most cookies in one request. Browsers keep up to 180 for a site, and
/// apart from those the ones that it has inside other sites.
pub const MAX_COOKIES: usize = 400;
/// The longest name and value of a cookie together, in bytes. Browsers keep
/// no longer one.
pub const MAX_COOKIE: usize = 4096;
/// The longest path of a cookie, in bytes. Browsers ignore a longer one.
pub const MAX_COOKIE_PATH: usize = 1024;
/// The longest name of a host, in bytes, with a dot in front.
pub const MAX_HOST: usize = 254;

/// A cookie with the fields that the browsers' `cookies` interface gives an
/// extension, under the same names. Those that a download has no use for are
/// not here.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub session: bool,
    /// Seconds since 1970, with a fraction. Not there for a session cookie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiration_date: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<PartitionKey>,
}

/// Which site was in the address bar when a cookie was set that is kept apart
/// for each of them.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartitionKey {
    /// That site, as a link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_level_site: Option<String>,
}

impl Cookie {
    fn check(&self) -> Result<(), Problem> {
        // What starts a header of its own when it is sent. No browser has
        // such a cookie. A tab they do have; the app leaves that cookie out.
        let breaks_out = |c: char| c.is_ascii_control() && c != '\t';
        let invalid = Err(Problem::Invalid { what: "a cookie" });
        if self.name.len().saturating_add(self.value.len()) > MAX_COOKIE {
            return Err(Problem::TooLong {
                what: "a cookie",
                max: MAX_COOKIE,
            });
        }
        if self.name.contains(breaks_out) || self.value.contains(breaks_out) {
            return invalid;
        }
        check_text(
            "the path of a cookie",
            &self.path,
            MAX_COOKIE_PATH,
            breaks_out,
        )?;
        check_host("the host of a cookie", &self.domain)?;
        let key = self.partition_key.as_ref();
        match key.and_then(|key| key.top_level_site.as_deref()) {
            // A link to a host.
            Some(site) if site.len() > 2 * MAX_HOST || site.contains(char::is_control) => invalid,
            _ => Ok(()),
        }
    }
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("…")
    }
}

impl fmt::Debug for PartitionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("…")
    }
}

pub(crate) fn check(site: &str, cookies: &[Cookie]) -> Result<(), Problem> {
    check_host("the site", site)?;
    if cookies.is_empty() {
        return Err(Problem::NoCookies);
    }
    if cookies.len() > MAX_COOKIES {
        return Err(Problem::TooMany {
            what: "cookies",
            max: MAX_COOKIES,
        });
    }
    // All or none: half of a login is none, and a list with something in it
    // that no browser has does not come from one.
    cookies.iter().try_for_each(Cookie::check)
}

/// What can be a host at all. Whose it is, the app finds out.
fn check_host(what: &'static str, host: &str) -> Result<(), Problem> {
    if host.is_empty() {
        return Err(Problem::Invalid { what });
    }
    check_text(what, host, MAX_HOST, |c| {
        c.is_control() || c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Request;

    fn cookie(name: &str, value: &str) -> Cookie {
        Cookie {
            name: name.into(),
            value: value.into(),
            domain: ".example.com".into(),
            host_only: false,
            path: "/".into(),
            secure: true,
            http_only: true,
            session: false,
            expiration_date: Number::from_f64(1_999_999_999.25),
            partition_key: Some(PartitionKey {
                top_level_site: Some("https://example.com".into()),
            }),
        }
    }

    fn request(cookies: Vec<Cookie>) -> Request {
        Request::Cookies {
            site: "example.com".into(),
            cookies,
        }
    }

    #[test]
    fn it_has_the_fields_of_the_browsers() {
        let json = r#"{"request":"cookies","site":"example.com","cookies":[{"name":"sid","value":"s3cr3t","domain":".example.com","hostOnly":false,"path":"/","secure":true,"httpOnly":true,"session":false,"expirationDate":1999999999.25,"partitionKey":{"topLevelSite":"https://example.com"}}]}"#;
        let made = request(vec![cookie("sid", "s3cr3t")]);
        assert_eq!(serde_json::to_string(&made).unwrap(), json);
        assert_eq!(serde_json::from_str::<Request>(json).unwrap(), made);

        let bare = r#"{"name":"a","value":"","domain":"a.example","hostOnly":true,"path":"/","secure":false,"httpOnly":false,"session":true,"sameSite":"lax","storeId":"0"}"#;
        let bare: Cookie = serde_json::from_str(bare).unwrap();
        assert!(bare.expiration_date.is_none() && bare.partition_key.is_none());
        assert!(!serde_json::to_string(&bare).unwrap().contains("null"));
    }

    #[test]
    fn debug_output_has_only_their_number() {
        let made = request(vec![cookie("s3cr3t", "a"), cookie("a", "s3cr3t")]);
        assert_eq!(
            format!("{made:?}"),
            r#"Cookies { site: "example.com", cookies: […, …] }"#
        );
    }

    #[test]
    fn limits_hold_for_the_list_and_for_each() {
        let with = |change: fn(&mut Cookie)| {
            let mut one = cookie("sid", "a");
            change(&mut one);
            // A good one beside it changes nothing.
            request(vec![cookie("b", "c"), one]).check()
        };
        assert_eq!(request(vec![]).check(), Err(Problem::NoCookies));
        let many = |n| request(vec![cookie("a", "b"); n]).check();
        assert_eq!(many(MAX_COOKIES), Ok(()));
        assert!(matches!(
            many(MAX_COOKIES + 1),
            Err(Problem::TooMany { .. })
        ));

        assert_eq!(with(|c| c.value = "v".repeat(MAX_COOKIE - 3)), Ok(()));
        assert_eq!(with(|c| c.path = "/".repeat(MAX_COOKIE_PATH)), Ok(()));
        for (index, change) in [
            (|c: &mut Cookie| c.value = "v".repeat(MAX_COOKIE - 2)) as fn(&mut Cookie),
            |c| c.path = "/".repeat(MAX_COOKIE_PATH + 1),
            |c| c.domain = "d".repeat(MAX_HOST + 1),
        ]
        .into_iter()
        .enumerate()
        {
            let long = with(change);
            assert!(matches!(long, Err(Problem::TooLong { .. })), "{index}");
        }

        // The app looks at these one by one.
        assert_eq!(with(|c| c.value = "a\tb;é".into()), Ok(()));
        for (index, change) in [
            (|c: &mut Cookie| c.value = "a\r\nX: b".into()) as fn(&mut Cookie),
            |c| c.value = "a\nb".into(),
            |c| c.name = "a\0".into(),
            |c| c.path = "/\n".into(),
            |c| c.domain = "a.example/b".into(),
            |c| c.domain = String::new(),
            |c| c.partition_key.as_mut().unwrap().top_level_site = Some("https://a\n".into()),
        ]
        .into_iter()
        .enumerate()
        {
            let bad = with(change);
            assert!(matches!(bad, Err(Problem::Invalid { .. })), "{index}");
        }
    }

    #[test]
    fn a_site_is_a_host() {
        for (site, is_one) in [
            ("example.com", true),
            ("127.0.0.1", true),
            ("[::1]", true),
            ("", false),
            ("a b", false),
            ("https://example.com", false),
            ("user@example.com", false),
            ("a\n", false),
        ] {
            let cookies = vec![cookie("a", "b")];
            assert_eq!(check(site, &cookies).is_ok(), is_one, "{site:?}");
        }
    }
}
