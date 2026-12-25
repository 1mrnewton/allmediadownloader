//! Bluesky posts (bsky.app).
//!
//! Not built yet: this placeholder claims no link, so nothing reaches it.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

/// Bluesky posts (bsky.app).
#[derive(Debug, Clone, Copy, Default)]
pub struct Bluesky;

impl Extractor for Bluesky {
    fn id(&self) -> &'static str {
        "bluesky"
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
