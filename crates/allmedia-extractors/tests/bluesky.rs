//! The Bluesky extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Selection, Selector, Url, types::Protocol,
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

const VIDEO: &str = include_str!("fixtures/bluesky-video.json");
const SIGNED_IN: &str = include_str!("fixtures/bluesky-signed-in-only.json");
const DID: &str = include_str!("fixtures/bluesky-did.json");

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
async fn a_video_post_with_its_original_file() {
    let json = "application/json";
    let cx = cx(vec![
        Page::new(&thread("sample.example", "3kvideo000001"), json, VIDEO),
        Page::new("/did:plc:sampleauthor000000000001", json, DID),
        Page::new(&thread("sample.example", "3khidden00001"), json, SIGNED_IN),
    ])
    .await;

    let found = extract(
        &cx,
        "https://bsky.app/profile/sample.example/post/3kvideo000001",
    )
    .await
    .expect("extract");
    let Extraction::Media(info) = found else {
        panic!("expected media");
    };
    let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["hls", "source"]);
    // What the app picks today must be the plain file.
    let selector = Selector::parse("b").expect("selector");
    assert!(matches!(
        selector.select(&info.formats, info.duration_ms),
        Some(Selection::Single(f)) if f.id == "source" && f.protocol == Protocol::Http
    ));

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

#[tokio::test]
async fn the_stream_is_enough_without_the_data_server() {
    // No DID document: only the original file is missing.
    let cx = cx(vec![Page::new(
        &thread("sample.example", "3kvideo000001"),
        "application/json",
        VIDEO,
    )])
    .await;
    let found = extract(
        &cx,
        "https://bsky.app/profile/sample.example/post/3kvideo000001",
    )
    .await
    .expect("extract");
    let Extraction::Media(info) = found else {
        panic!("expected media");
    };
    assert_eq!(info.formats.len(), 1);
    assert_eq!(info.formats[0].protocol, Protocol::Hls);
}
