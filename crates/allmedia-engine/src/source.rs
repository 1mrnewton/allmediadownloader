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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRequest {
    pub url: Url,
    pub headers: Vec<(String, String)>,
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
/// answers 401/403/410, the engine calls [`Source::refresh`] and continues
/// the same file with the new link. The new link must lead to the same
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
