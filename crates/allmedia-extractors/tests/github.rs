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
            PlaylistEntry::Url { url, .. } => url,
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
    let PlaylistEntry::Url { title, .. } = &list.entries[0] else {
        panic!("expected a link: {:?}", list.entries[0]);
    };
    assert_eq!(
        title.as_deref(),
        Some("ripgrep-16.0.0-aarch64-apple-darwin.tar.gz")
    );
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

/// Extracts `link` with the site itself at `web_base`.
async fn ask(link: &str, web_base: &str) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("github", "web_base", json!(web_base));
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &url(link))
        .await
}

#[tokio::test]
async fn a_file_is_asked_for_and_not_loaded() {
    const LINK: &str = "https://github.com/o/r/releases/download/v1/r-1.0.tar.gz";
    let server = serve(ServerConfig::new(5000)).await;
    *server.state.valid_path.lock().expect("lock") = "/storage/1".into();
    server.redirect("/o/r/releases/download/v1/r-1.0.tar.gz", "/storage/1");
    let got = ask(LINK, &server.base).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    // The link stays the one that was given: the one behind it expires.
    assert_eq!(
        (file.name.as_str(), file.url.as_str(), file.size),
        ("r-1.0.tar.gz", LINK, Some(5000))
    );
    let asked = server.state.requests_to("/storage/1");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].header("range"), Some("bytes=0-0"));
}

#[tokio::test]
async fn an_archive_is_not_made_to_learn_that_it_is_there() {
    let link = "https://github.com/o/r/archive/refs/tags/v1.zip";
    let server = serve(ServerConfig::new(1)).await;
    server.redirect("/o/r/archive/refs/tags/v1.zip", "/o/r/zip/refs/tags/v1");
    server.add_stream("/o/r/zip/refs/tags/v1", 5000);
    let got = ask(link, &server.base).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(
        (file.name.as_str(), file.url.as_str(), file.size),
        ("r-v1.zip", link, None)
    );
    let asked = server.state.requests_to("/o/r/zip/refs/tags/v1");
    let methods: Vec<&str> = asked.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["HEAD"]);

    let got = ask(link, &serve_pages(vec![]).await).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

#[tokio::test]
async fn a_file_that_cannot_be_had() {
    let path = "/o/r/releases/download/v1/a.zip";
    let link = format!("https://github.com{path}");
    let answer = async |status| {
        let page = Page::new(path, "text/plain", "words").with_status(status);
        ask(&link, &serve_pages(vec![page]).await).await
    };
    let got = answer(404).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = answer(451).await;
    assert!(matches!(got, Err(ExtractError::Refused(_))), "{got:?}");
    // Not the hourly limit of the API.
    let got = answer(403).await;
    let status = got.as_ref().err().and_then(ExtractError::http_status);
    assert_eq!(status, Some(403), "{got:?}");
    // A file with nothing in it has no first byte to ask for.
    let got = answer(416).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.size, Some(0));
}

#[tokio::test]
async fn pages_are_named_without_a_request() {
    let registry = allmedia_extractors::registry();
    let cx = offline();
    for (link, words) in [
        (
            "https://github.com/BurntSushi/ripgrep",
            "GitHub repositories aren't supported yet; \
             open a release and copy the link of a file",
        ),
        (
            "https://github.com/BurntSushi/ripgrep/releases",
            "lists of GitHub releases aren't supported yet; \
             open a release and copy the link of a file",
        ),
        (
            "https://github.com/BurntSushi/ripgrep/tree/master/crates",
            "GitHub folders aren't supported yet; \
             open a file and copy the link of its Raw button",
        ),
        (
            "https://github.com/BurntSushi/ripgrep/blob/master/README.md",
            "GitHub file pages aren't supported yet; copy the link of the Raw button",
        ),
        (
            "https://github.com/BurntSushi/ripgrep/issues/1",
            "GitHub issues and pull requests aren't supported yet; \
             copy the link of an attached file",
        ),
    ] {
        let got = registry.extract(&cx, &url(link)).await;
        let Err(error @ ExtractError::NotSupported(_)) = got else {
            panic!("{link}: {got:?}");
        };
        assert_eq!(error.to_string(), words, "{link}");
        // The command line shows this as it is. The desktop app has words of
        // its own for now; 100 characters is what one of its rows can hold.
        assert!(words.len() <= 100, "{words}");
    }
    // The same client does fail as soon as something asks the network.
    for link in [
        "https://github.com/o/r/releases/latest",
        "https://github.com/o/r/releases/download/v1/a.zip",
    ] {
        let got = registry.extract(&cx, &url(link)).await;
        assert!(matches!(got, Err(ExtractError::Net(_))), "{got:?}");
    }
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
