use std::{fmt, future::Future, pin::Pin};

use allmedia_net::Url;

use crate::EngineError;

/// A boxed future, so [`Source`] stays usable as `dyn Source` without an
/// `async-trait` dependency.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What to fetch: a URL plus any headers the server requires (cookies,
/// referer, a specific user agent, ...).
///
/// The headers are meant for the host of `url`. If that link redirects to
/// another host, the ones that carry credentials (`Cookie`, `Authorization`,
/// `Proxy-Authorization`) stay behind; the rest go along.
///
/// A user name and password inside the link (`https://user:password@host/`)
/// are credentials too. They are sent as `Authorization: Basic` with every
/// request for the file on the link's own host, and stay behind like the
/// headers when the link leads to another host. An `Authorization` header
/// given here takes their place.
///
/// The `Debug` form hides the password and the values of the credential
/// headers, so a request can be logged.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceRequest {
    pub url: Url,
    pub headers: Vec<(String, String)>,
}

/// Headers that identify the user to one site and must not travel to
/// another.
pub(crate) fn is_credential(name: &str) -> bool {
    ["cookie", "authorization", "proxy-authorization"]
        .iter()
        .any(|h| name.trim().eq_ignore_ascii_case(h))
}

const HIDDEN: &str = "***";

impl fmt::Debug for SourceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut url = self.url.clone();
        if url.password().is_some() {
            let _ = url.set_password(Some(HIDDEN));
        }
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(name, value)| {
                let shown = if is_credential(name) { HIDDEN } else { value };
                (name.as_str(), shown)
            })
            .collect();
        f.debug_struct("SourceRequest")
            .field("url", &url.as_str())
            .field("headers", &headers)
            .finish()
    }
}

impl SourceRequest {
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Vec::new(),
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Where a download's bytes come from.
///
/// Links from extractors expire (signed CDN URLs, YouTube after ~6 hours), so
/// the engine downloads a `Source` instead of a bare URL. When the server
/// answers 401 or 410, or keeps answering 403 with no other connection
/// getting data from the same link, the engine calls [`Source::refresh`] and
/// continues the same file with the new link. The new link must lead to the same
/// file: if its size or ETag differ, the download stops with
/// [`EngineError::FileChanged`] instead of mixing two files.
pub trait Source: Send + Sync + fmt::Debug {
    /// The request to use right now.
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>>;

    /// A fresh request after the current one expired. The default can't
    /// refresh, so the download fails with [`EngineError::LinkExpired`].
    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        Box::pin(async { Err(EngineError::LinkExpired) })
    }
}

/// A fixed link that never changes. Plain downloads use this.
#[derive(Debug, Clone)]
pub struct UrlSource(pub SourceRequest);

impl UrlSource {
    pub fn new(url: Url) -> Self {
        Self(SourceRequest::new(url))
    }
}

impl Source for UrlSource {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        let req = self.0.clone();
        Box::pin(async move { Ok(req) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_what_identifies_the_user() {
        let req =
            SourceRequest::new(Url::parse("https://user:hunter2@site.example/f?x=1").unwrap())
                .header("Cookie", "sid=abc123")
                .header("authorization", "Bearer tok456")
                .header("Referer", "https://site.example/page");
        let printed = format!("{req:?}");
        for secret in ["hunter2", "abc123", "tok456"] {
            assert!(!printed.contains(secret), "{printed}");
        }
        // What is safe stays readable.
        assert!(
            printed.contains("https://user:***@site.example/f?x=1"),
            "{printed}"
        );
        assert!(printed.contains("https://site.example/page"), "{printed}");
        // The request itself is untouched.
        assert_eq!(req.url.password(), Some("hunter2"));
        assert_eq!(req.headers[0].1, "sid=abc123");
    }

    #[test]
    fn credential_headers_are_recognised_whatever_their_case() {
        for name in ["Cookie", "AUTHORIZATION", " proxy-authorization "] {
            assert!(is_credential(name), "{name}");
        }
        for name in ["Referer", "User-Agent", "X-Cookie"] {
            assert!(!is_credential(name), "{name}");
        }
    }
}
