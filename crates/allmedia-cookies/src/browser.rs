//! Cookies as the browsers' `cookies` interface gives them to an extension.

use serde::Deserialize;

use crate::{Cookie, CookieList, Error, Place, Reason, cookie::Fields, domain, json::Items};

/// `cookies.Cookie` of the WebExtensions interface.
///
/// `sameSite` is not here: it is about requests one site makes to another,
/// and a download is the user's own. Neither are the fields that name the
/// browser's own store. What serde has to say about a field that doesn't fit
/// can quote it, so it never leaves this module.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserCookie {
    name: Option<String>,
    value: Option<String>,
    domain: Option<String>,
    host_only: Option<bool>,
    path: Option<String>,
    secure: Option<bool>,
    http_only: Option<bool>,
    session: Option<bool>,
    /// Seconds since 1970, with a fraction. Not there for a session cookie.
    expiration_date: Option<f64>,
    partition_key: Option<PartitionKey>,
}

/// Cookies that are kept apart by the site in the address bar.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartitionKey {
    /// That site, as a link.
    top_level_site: Option<String>,
}

pub(crate) fn read(bytes: &[u8]) -> Result<CookieList, Error> {
    let items: Items<BrowserCookie> =
        serde_json::from_slice(bytes).map_err(|error| Error::NotAList {
            line: error.line(),
            column: error.column(),
        })?;
    let mut list = CookieList::default();
    for (index, item) in items.all()?.iter().enumerate() {
        list.push(Place::Item(index + 1), item.check());
    }
    Ok(list)
}

impl BrowserCookie {
    fn check(&self) -> Result<Cookie, Reason> {
        fn given<T>(value: Option<T>, field: &'static str) -> Result<T, Reason> {
            value.ok_or(Reason::Missing { field })
        }
        let session = given(self.session, "session")?;
        let cookie = Cookie::new(&Fields {
            name: given(self.name.as_deref(), "name")?,
            value: given(self.value.as_deref(), "value")?,
            domain: given(self.domain.as_deref(), "domain")?,
            host_only: given(self.host_only, "hostOnly")?,
            path: given(self.path.as_deref(), "path")?,
            secure: given(self.secure, "secure")?,
            http_only: given(self.http_only, "httpOnly")?,
            // The conversion stops at 0 and at the largest number there is.
            expires: self
                .expiration_date
                .filter(|_| !session)
                .map(|seconds| (seconds * 1000.0) as u64),
        })?;
        if let Some(PartitionKey { top_level_site }) = &self.partition_key {
            let site = top_level_site.as_deref().and_then(domain::named);
            if !site.is_some_and(|site| domain::matches(cookie.domain(), &site)) {
                return Err(Reason::OtherPartition);
            }
        }
        Ok(cookie)
    }
}
