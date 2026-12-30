//! The form a jar is saved in: JSON with a version, the oldest cookie first.
//!
//! ```json
//! {"version":1,"cookies":[{"name":"sid","value":"made-up","domain":"example.com",
//!  "host_only":false,"path":"/","secure":true,"http_only":true,
//!  "expires":1798195200000,"added":1766700000000,"source":"cookies.txt"}]}
//! ```
//!
//! Fields that are not known are ignored, so new ones can be added without a
//! new version. A new version is for a change that this reader would get
//! wrong.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::{Cookie, Error, Reason, Source, cookie::Fields, json::Items};

const VERSION: u32 = 1;

/// The most bytes that are read: more than a full jar of the longest cookies
/// takes.
pub(crate) const MAX_BYTES: usize = 128 * 1024 * 1024;

#[derive(Serialize)]
struct Saved<'a> {
    version: u32,
    cookies: Vec<SavedCookie<'a>>,
}

/// Read first: the rest may look different in another version.
#[derive(Deserialize)]
struct Head {
    version: u32,
}

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(borrow)]
    cookies: Items<SavedCookie<'a>>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SavedCookie<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(borrow)]
    value: Cow<'a, str>,
    #[serde(borrow)]
    domain: Cow<'a, str>,
    host_only: bool,
    #[serde(borrow)]
    path: Cow<'a, str>,
    secure: bool,
    http_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires: Option<u64>,
    added: u64,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    source: Option<Cow<'a, str>>,
}

impl<'a> SavedCookie<'a> {
    pub(crate) fn new(cookie: &'a Cookie, added: u64, source: Option<Source>) -> Self {
        Self {
            name: cookie.name().into(),
            value: cookie.value().into(),
            domain: cookie.domain().into(),
            host_only: cookie.host_only(),
            path: cookie.path().into(),
            secure: cookie.secure(),
            http_only: cookie.http_only(),
            expires: cookie.expires_millis(),
            added,
            source: source.map(|source| source.name().into()),
        }
    }

    pub(crate) fn check(&self) -> Result<Cookie, Reason> {
        Cookie::new(&Fields {
            name: &self.name,
            value: &self.value,
            domain: &self.domain,
            host_only: self.host_only,
            path: &self.path,
            secure: self.secure,
            http_only: self.http_only,
            expires: self.expires,
        })
    }

    pub(crate) fn added(&self) -> u64 {
        self.added
    }

    /// `None` also for one that only a newer version knows.
    pub(crate) fn source(&self) -> Option<Source> {
        Source::named(self.source.as_deref()?)
    }
}

pub(crate) fn to_bytes(cookies: Vec<SavedCookie<'_>>) -> Vec<u8> {
    let version = VERSION;
    serde_json::to_vec(&Saved { version, cookies }).expect("strings and numbers are always JSON")
}

/// What serde has to say about a file that doesn't fit can quote it, so it
/// goes no further.
pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Vec<SavedCookie<'_>>, Error> {
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge { limit: MAX_BYTES });
    }
    let Head { version } = serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
    if version > VERSION {
        return Err(Error::Newer { version });
    }
    let Body { cookies } = serde_json::from_slice(bytes).map_err(|_| Error::Damaged)?;
    cookies.all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CookieJar;

    /// Otherwise a jar could be saved and never read again.
    #[test]
    fn a_full_jar_of_the_longest_cookies_can_be_read_again() {
        // A quotation mark takes two bytes in JSON, and nothing takes more.
        let value = "\"".repeat(Cookie::MAX_NAME_AND_VALUE - 1);
        let path = format!("/{}", "\"".repeat(Cookie::MAX_PATH - 1));
        let label = "a".repeat(63);
        let cookie = Cookie::new(&Fields {
            name: "n",
            value: &value,
            domain: &format!("{label}.{label}.{label}.{}", &label[2..]),
            host_only: false,
            path: &path,
            secure: false,
            http_only: false,
            expires: Some(u64::MAX),
        })
        .unwrap();
        assert_eq!(cookie.domain().len(), 253);
        let one = to_bytes(vec![SavedCookie::new(
            &cookie,
            u64::MAX,
            Some(Source::CookiesTxt),
        )])
        .len();
        assert!(one > 2 * (Cookie::MAX_NAME_AND_VALUE + Cookie::MAX_PATH));
        assert!(one * CookieJar::MAX_COOKIES < MAX_BYTES);
    }
}
