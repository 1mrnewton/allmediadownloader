//! The Bluesky extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

async fn cx(pages: Vec<Page>) -> ExtractCx {
    let base = serve_pages(pages).await;
    let mut patches = PatchSet::new();
    patches.set("bluesky", "api_base", base.into());
    ExtractCx::new(Net::new(&NetConfig::default()).expect("net")).with_patches(Arc::new(patches))
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

#[tokio::test]
async fn posts_that_cannot_be_shown() {
    let cx = cx(Vec::<Page>::new()).await;
    // Unknown to the server.
    let gone = "https://bsky.app/profile/sample.example/post/3kgone";
    assert!(matches!(
        extract(&cx, gone).await,
        Err(ExtractError::NotFound)
    ));
}
