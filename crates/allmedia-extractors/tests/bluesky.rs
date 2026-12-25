//! The Bluesky extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

const SIGNED_IN: &str = include_str!("fixtures/bluesky-signed-in-only.json");

/// The path the API is asked on for a post.
fn thread(actor: &str, rkey: &str) -> String {
    format!(
        "/xrpc/app.bsky.feed.getPostThread?uri=at%3A%2F%2F{actor}%2Fapp.bsky.feed.post%2F{rkey}&depth=0&parentHeight=0"
    )
}

async fn cx(pages: Vec<Page>) -> ExtractCx {
    let base = serve_pages(pages).await;
    let mut patches = PatchSet::new();
    patches.set("bluesky", "api_base", base.clone().into());
    patches.set("bluesky", "did_directory", base.into());
    ExtractCx::new(Net::new(&NetConfig::default()).expect("net")).with_patches(Arc::new(patches))
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

#[tokio::test]
async fn posts_that_cannot_be_shown() {
    let cx = cx(vec![Page::new(
        &thread("sample.example", "3khidden00001"),
        "application/json",
        SIGNED_IN,
    )])
    .await;
    // The author wants signed-in viewers only.
    let hidden = "https://bsky.app/profile/sample.example/post/3khidden00001";
    assert!(matches!(
        extract(&cx, hidden).await,
        Err(ExtractError::LoginRequired)
    ));
    // Unknown to the server.
    let gone = "https://bsky.app/profile/sample.example/post/3kgone";
    assert!(matches!(
        extract(&cx, gone).await,
        Err(ExtractError::NotFound)
    ));
}
