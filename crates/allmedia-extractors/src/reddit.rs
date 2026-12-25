//! Reddit posts (reddit.com, redd.it, v.redd.it).
//!
//! Not built yet: this placeholder claims no link, so nothing reaches it.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url};

/// Reddit posts (reddit.com, redd.it, v.redd.it).
#[derive(Debug, Clone, Copy, Default)]
pub struct Reddit;

impl Extractor for Reddit {
    fn id(&self) -> &'static str {
        "reddit"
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
