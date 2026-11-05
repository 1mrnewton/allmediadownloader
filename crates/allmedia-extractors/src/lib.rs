//! Site extractors for [`allmedia_extract`], each written from scratch.
//! How each site works is described in `docs/extractors/<site>.md`.

mod tiktok;

use allmedia_extract::{Generic, Registry};

pub use tiktok::TikTok;

/// Every site extractor in this crate, with [`Generic`] as the fallback.
pub fn registry() -> Registry {
    let mut r = Registry::new();
    r.add(TikTok);
    r.set_fallback(Generic);
    r
}
