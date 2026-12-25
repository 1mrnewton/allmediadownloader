//! Shared OneDrive links.
//!
//! Not built yet: this placeholder claims no link, so nothing reaches it.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

/// Shared OneDrive links.
#[derive(Debug, Clone, Copy, Default)]
pub struct OneDrive;

impl Extractor for OneDrive {
    fn id(&self) -> &'static str {
        "onedrive"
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
