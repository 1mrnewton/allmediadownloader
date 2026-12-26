//! Cookies as the browsers' `cookies` interface gives them to an extension.
//!
//! What serde has to say about a text that doesn't fit can quote it, so it
//! never leaves this module.

use serde::Deserialize;
use serde_json::value::RawValue;

use crate::{Cookie, CookieList, Error, Place, Reason, cookie::Fields, domain, json::Items};

/// `cookies.Cookie` of the WebExtensions interface, with each field as it
/// stands in the text. They are read one by one, so that one of the wrong kind
/// can be named and refuses no other cookie. `null` is the same as no field.
///
/// `sameSite` is not here: it is about requests one site makes to another,
/// and a download is the user's own. Neither are the fields that name the
/// browser's own store.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BrowserCookie<'a> {
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(borrow)]
    value: Option<&'a RawValue>,
    #[serde(borrow)]
    domain: Option<&'a RawValue>,
    #[serde(borrow)]
    host_only: Option<&'a RawValue>,
    #[serde(borrow)]
    path: Option<&'a RawValue>,
    #[serde(borrow)]
    secure: Option<&'a RawValue>,
    #[serde(borrow)]
    http_only: Option<&'a RawValue>,
    #[serde(borrow)]
    session: Option<&'a RawValue>,
    /// Seconds since 1970, with a fraction. Not there for a session cookie.
    #[serde(borrow)]
    expiration_date: Option<&'a RawValue>,
    #[serde(borrow)]
    partition_key: Option<&'a RawValue>,
}

/// Cookies that are kept apart by the site in the address bar.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartitionKey {
    /// That site, as a link.
    top_level_site: Option<String>,
}

pub(crate) fn read(bytes: &[u8]) -> Result<CookieList, Error> {
    let items: Items<&RawValue> =
        serde_json::from_slice(bytes).map_err(|error| Error::NotAList {
            line: error.line(),
            column: error.column(),
        })?;
    let mut list = CookieList::default();
    for (index, item) in items.all()?.into_iter().enumerate() {
        list.push(Place::Item(index + 1), read_cookie(item));
    }
    Ok(list)
}

fn read_cookie(item: &RawValue) -> Result<Cookie, Reason> {
    // serde also takes a list of the right length for an object.
    if !item.get().starts_with('{') {
        return Err(Reason::NotAnObject);
    }
    let item: BrowserCookie = parse(item).ok_or(Reason::NotAnObject)?;
    let session: bool = given(item.session, "session")?;
    let expires = match item.expiration_date {
        Some(date) if !session => Some(parse::<f64>(date).ok_or(Reason::Expiry)?),
        _ => None,
    };
    let text = |value, field| given::<String>(value, field);
    let cookie = Cookie::new(&Fields {
        name: &text(item.name, "name")?,
        value: &text(item.value, "value")?,
        domain: &text(item.domain, "domain")?,
        host_only: given(item.host_only, "hostOnly")?,
        path: &text(item.path, "path")?,
        secure: given(item.secure, "secure")?,
        http_only: given(item.http_only, "httpOnly")?,
        // The conversion stops at 0 and at the largest number there is.
        expires: expires.map(|seconds| (seconds * 1000.0) as u64),
    })?;
    if let Some(key) = item.partition_key {
        let site = parse::<PartitionKey>(key).and_then(|key| key.top_level_site);
        let site = site.as_deref().and_then(domain::named);
        if !site.is_some_and(|site| domain::matches(cookie.domain(), &site)) {
            return Err(Reason::OtherPartition);
        }
    }
    Ok(cookie)
}

fn parse<'a, T: Deserialize<'a>>(text: &'a RawValue) -> Option<T> {
    serde_json::from_str(text.get()).ok()
}

/// A field the browsers always give.
fn given<'a, T: Deserialize<'a>>(
    value: Option<&'a RawValue>,
    field: &'static str,
) -> Result<T, Reason> {
    value.and_then(parse).ok_or(Reason::Missing { field })
}
