//! One cookie, and the checks every cookie passes on its way in.

use std::{fmt, time::SystemTime};

use crate::{Reason, domain, time};

/// A cookie the user handed over.
///
/// There is no way to make one that would harm a request: whatever it comes
/// from, a [`CookieList`](crate::CookieList) or a saved
/// [`CookieJar`](crate::CookieJar), its fields were checked.
///
/// The value of a cookie is as good as a password. `Debug` leaves it out, and
/// there is no `Display` and no serde on this type, so that it can't end up
/// in a log or a file by the way.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    name: String,
    value: String,
    domain: String,
    host_only: bool,
    path: String,
    secure: bool,
    http_only: bool,
    expires: Option<u64>,
}

/// The fields of a cookie before they are checked.
pub(crate) struct Fields<'a> {
    pub(crate) name: &'a str,
    pub(crate) value: &'a str,
    pub(crate) domain: &'a str,
    pub(crate) host_only: bool,
    pub(crate) path: &'a str,
    pub(crate) secure: bool,
    pub(crate) http_only: bool,
    /// In milliseconds since 1970.
    pub(crate) expires: Option<u64>,
}

impl Cookie {
    /// The most bytes a name and its value have together. Browsers keep no
    /// cookie that is longer.
    pub const MAX_NAME_AND_VALUE: usize = 4096;

    /// The most bytes a path has. Browsers ignore one that is longer.
    pub const MAX_PATH: usize = 1024;

    pub(crate) fn new(fields: &Fields<'_>) -> Result<Self, Reason> {
        let Fields {
            name, value, path, ..
        } = *fields;
        // The lengths come first: they bound what the rest costs.
        if name.len().saturating_add(value.len()) > Self::MAX_NAME_AND_VALUE
            || path.len() > Self::MAX_PATH
        {
            return Err(Reason::TooLong);
        }
        if name.is_empty() {
            return Err(Reason::NoName);
        }
        if [name, value, path]
            .iter()
            .any(|text| text.contains(char::is_control))
        {
            return Err(Reason::ControlCharacter);
        }
        if name.contains([';', '=']) || value.contains(';') {
            return Err(Reason::Separator);
        }
        if !path.starts_with('/') {
            return Err(Reason::Path);
        }
        let domain = domain::canonical(fields.domain)?;
        Ok(Self {
            name: name.to_owned(),
            value: value.to_owned(),
            // Nothing is under an address. What is under `localhost` is
            // another server, as in the browsers.
            host_only: fields.host_only || domain::is_ip(&domain) || domain == "localhost",
            domain,
            path: path.to_owned(),
            secure: fields.secure,
            http_only: fields.http_only,
            expires: fields.expires.map(|expires| expires.min(time::MAX)),
        })
    }

    /// The name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value: a secret. Never log it or show it.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// The host the cookie belongs to, in lower case, without a dot in
    /// front. Names in other scripts are in punycode, IPv6 addresses in
    /// brackets.
    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// Whether only [`domain`](Self::domain) itself gets the cookie, and no
    /// host under it.
    pub fn host_only(&self) -> bool {
        self.host_only
    }

    /// The path under which the cookie is sent.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether the cookie is sent over encrypted connections only.
    pub fn secure(&self) -> bool {
        self.secure
    }

    /// Whether the browser keeps the cookie from the scripts of its pages.
    /// It makes no difference to what is sent.
    pub fn http_only(&self) -> bool {
        self.http_only
    }

    /// When the cookie ends. `None` for a session cookie, which a browser
    /// drops when it is closed.
    pub fn expires(&self) -> Option<SystemTime> {
        self.expires.map(time::from_millis)
    }

    pub(crate) fn expires_millis(&self) -> Option<u64> {
        self.expires
    }

    /// The site the domain is part of, as [`CookieJar::sites`] names it:
    /// `example.com` for `www.example.com`.
    ///
    /// [`CookieJar::sites`]: crate::CookieJar::sites
    pub fn site(&self) -> &str {
        domain::site_of(&self.domain)
    }

    /// Whether the cookie has ended by `now`. A session cookie never has:
    /// when the browser's session ended, nobody told us.
    pub fn is_expired(&self, now: SystemTime) -> bool {
        self.expires
            .is_some_and(|expires| expires <= time::to_millis(now))
    }
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("name", &self.name)
            .field("value", &format_args!("(hidden)"))
            .field("domain", &self.domain)
            .field("host_only", &self.host_only)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("expires", &self.expires)
            .finish()
    }
}

/// RFC 6265 5.1.4: whether a cookie with the path `cookie` goes with a
/// request for the path `request`.
pub(crate) fn path_matches(request: &str, cookie: &str) -> bool {
    match request.strip_prefix(cookie) {
        Some(rest) => rest.is_empty() || cookie.ends_with('/') || rest.starts_with('/'),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: Fields<'static> = Fields {
        name: "sid",
        value: "made-up",
        domain: ".example.com",
        host_only: false,
        path: "/",
        secure: true,
        http_only: true,
        expires: None,
    };

    /// RFC 6265 5.1.4, condition by condition.
    #[test]
    fn path_match() {
        // Identical.
        assert!(path_matches("/", "/"));
        assert!(path_matches("/foo", "/foo"));
        // A prefix that ends in `/`.
        assert!(path_matches("/foo", "/"));
        assert!(path_matches("/foo/bar", "/foo/"));
        // A prefix, with a `/` right after it.
        assert!(path_matches("/foo/", "/foo"));
        assert!(path_matches("/foo/bar", "/foo"));
        // A prefix, with something else after it.
        assert!(!path_matches("/foobar", "/foo"));
        assert!(!path_matches("/foo.bar", "/foo"));
        // No prefix.
        assert!(!path_matches("/foo", "/foo/"));
        assert!(!path_matches("/", "/foo"));
        assert!(!path_matches("/bar/foo", "/foo"));
        assert!(!path_matches("/Foo", "/foo"));
    }

    #[test]
    fn a_header_cannot_be_split() {
        for bad in [
            "a\nb", "a\rb", "a\0b", "a\tb", "a\u{7f}b", "a\u{85}b", "\r\n",
        ] {
            let refused = Err(Reason::ControlCharacter);
            assert_eq!(Cookie::new(&Fields { name: bad, ..GOOD }), refused);
            assert_eq!(Cookie::new(&Fields { value: bad, ..GOOD }), refused);
            let path = &format!("/{bad}");
            assert_eq!(Cookie::new(&Fields { path, ..GOOD }), refused);
        }
        let refused = Err(Reason::Separator);
        for name in ["a;b", "a=b", "="] {
            assert_eq!(Cookie::new(&Fields { name, ..GOOD }), refused);
        }
        let value = "a; admin=1";
        assert_eq!(Cookie::new(&Fields { value, ..GOOD }), refused);
    }

    #[test]
    fn values_are_kept_as_they_are() {
        for value in [
            "",
            "a=b=c",
            "\"quoted, with spaces\"",
            "%3B",
            "\u{e9}t\u{e9}",
        ] {
            let cookie = Cookie::new(&Fields { value, ..GOOD }).unwrap();
            assert_eq!(cookie.value(), value);
        }
    }

    #[test]
    fn lengths_are_bounded() {
        let value = &"v".repeat(Cookie::MAX_NAME_AND_VALUE - GOOD.name.len());
        assert!(Cookie::new(&Fields { value, ..GOOD }).is_ok());
        let value = &format!("{value}v");
        let refused = Err(Reason::TooLong);
        assert_eq!(Cookie::new(&Fields { value, ..GOOD }), refused);

        let path = &format!("/{}", "p".repeat(Cookie::MAX_PATH - 1));
        assert!(Cookie::new(&Fields { path, ..GOOD }).is_ok());
        let path = &format!("{path}p");
        assert_eq!(Cookie::new(&Fields { path, ..GOOD }), refused);
    }

    #[test]
    fn a_cookie_needs_a_name_and_a_path_from_the_root() {
        let name = "";
        assert_eq!(Cookie::new(&Fields { name, ..GOOD }), Err(Reason::NoName));
        for path in ["", "foo", "foo/"] {
            assert_eq!(Cookie::new(&Fields { path, ..GOOD }), Err(Reason::Path));
        }
    }

    #[test]
    fn addresses_and_localhost_stand_alone() {
        for domain in ["192.0.2.7", "[::1]", "localhost"] {
            let cookie = Cookie::new(&Fields { domain, ..GOOD }).unwrap();
            assert!(cookie.host_only(), "{domain}");
        }
    }
}
