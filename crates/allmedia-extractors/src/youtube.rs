//! Videos on YouTube (youtube.com, youtu.be).
//!
//! Not built yet: this placeholder claims no link, so nothing reaches it.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

/// Videos on YouTube (youtube.com, youtu.be).
#[derive(Debug, Clone, Copy, Default)]
pub struct YouTube;

impl Extractor for YouTube {
    fn id(&self) -> &'static str {
        "youtube"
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
