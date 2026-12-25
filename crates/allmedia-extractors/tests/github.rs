//! GitHub links through the registry, against a local stand-in for the API.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{Playlist, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use serde_json::{Value, json};

const RELEASE: &str = include_str!("fixtures/github-release.json");

fn url(s: &str) -> Url {
    Url::parse(s).expect("url")
}

/// Extracts `link` with the API answering `reply` at `path`, 404 elsewhere.
async fn extract(link: &str, path: &str, reply: &str) -> Result<Extraction, ExtractError> {
    let base = serve_pages(vec![Page::new(path, "application/json", reply)]).await;
    let mut patches = PatchSet::new();
    patches.set("github", "api_base", json!(base));
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &url(link))
        .await
}

fn links(list: &Playlist) -> Vec<&Url> {
    list.entries
        .iter()
        .map(|e| match e {
            PlaylistEntry::Url { url } => url,
            PlaylistEntry::Media(m) => panic!("expected a link: {m:?}"),
        })
        .collect()
}

#[tokio::test]
async fn several_assets_are_a_playlist() {
    let got = extract(
        "https://github.com/BurntSushi/ripgrep/releases/latest",
        "/repos/BurntSushi/ripgrep/releases/latest",
        RELEASE,
    )
    .await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a playlist: {got:?}");
    };
    assert_eq!(list.extractor, "github");
    assert_eq!(list.id, "16.0.0");
    assert_eq!(list.title.as_deref(), Some("ripgrep 16.0.0"));
    let links = links(&list);
    assert_eq!(links.len(), 3);
    assert_eq!(
        links[0].as_str(),
        "https://github.com/BurntSushi/ripgrep/releases/download/16.0.0/ripgrep-16.0.0-aarch64-apple-darwin.tar.gz"
    );
    let registry = allmedia_extractors::registry();
    for link in links {
        assert_eq!(registry.site_for(link).map(|e| e.id()), Some("github"));
    }
}

#[tokio::test]
async fn one_asset_is_a_file() {
    let mut release: Value = serde_json::from_str(RELEASE).expect("fixture");
    release["assets"]
        .as_array_mut()
        .expect("assets")
        .truncate(1);
    let page = "https://github.com/BurntSushi/ripgrep/releases/tag/16.0.0";
    let got = extract(
        page,
        "/repos/BurntSushi/ripgrep/releases/tags/16.0.0",
        &release.to_string(),
    )
    .await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.extractor, "github");
    assert_eq!(file.name, "ripgrep-16.0.0-aarch64-apple-darwin.tar.gz");
    assert_eq!(file.size, Some(1_750_703));
    assert_eq!(file.webpage_url.as_str(), page);
}

#[tokio::test]
async fn a_missing_release_is_not_found() {
    let got = extract("https://github.com/o/r/releases/tag/v9", "/other", "{}").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

/// Every request of this client goes to a proxy that isn't there.
fn offline() -> ExtractCx {
    let config = NetConfig {
        proxy: Some(url("http://127.0.0.1:1")),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net"))
}

#[tokio::test]
async fn a_direct_link_needs_no_request() {
    let registry = allmedia_extractors::registry();
    let cx = offline();
    for (link, name) in [
        (
            "https://github.com/o/r/releases/download/v1/r-1.0.tar.gz",
            "r-1.0.tar.gz",
        ),
        (
            "https://github.com/o/r/archive/refs/tags/v1.zip",
            "r-v1.zip",
        ),
    ] {
        let got = registry.extract(&cx, &url(link)).await;
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!((file.name.as_str(), file.url.as_str()), (name, link));
    }
    // The same client does fail as soon as something asks the network.
    let page = url("https://github.com/o/r/releases/latest");
    let got = registry.extract(&cx, &page).await;
    assert!(matches!(got, Err(ExtractError::Net(_))), "{got:?}");
}

#[tokio::test]
async fn the_hourly_limit_is_reported_as_such() {
    // This server answers 403 to everything but its own file.
    let server = serve(ServerConfig::new(1)).await;
    let mut patches = PatchSet::new();
    patches.set("github", "api_base", json!(server.base));
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    let page = url("https://github.com/o/r/releases/latest");
    let got = allmedia_extractors::registry().extract(&cx, &page).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");
}
