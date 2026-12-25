//! Film and TV streaming services whose video is DRM-protected. They are
//! never downloaded: a link to one is answered with "DRM-protected".
//!
//! Not built yet: this placeholder claims no link, so nothing reaches it.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

/// Film and TV streaming services whose video is DRM-protected.
#[derive(Debug, Clone, Copy, Default)]
pub struct Streaming;

impl Extractor for Streaming {
    fn id(&self) -> &'static str {
        "streaming"
    }

    fn matches(&self, _url: &Url) -> bool {
        false
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move { Err(ExtractError::Unsupported(url.clone())) })
    }
}
