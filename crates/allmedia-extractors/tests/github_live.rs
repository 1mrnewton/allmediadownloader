//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test github_live -- --ignored`.
//! Six requests, one of them to the API; without a token GitHub allows 60
//! API requests an hour.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, StatusCode};

const RELEASE: &str = "https://github.com/BurntSushi/ripgrep/releases/tag/14.1.1";
const LARGE_ARCHIVE: &str = "https://github.com/torvalds/linux/archive/refs/tags/v6.1.tar.gz";

#[tokio::test]
#[ignore = "talks to github.com"]
async fn public_release_and_its_first_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let page = Url::parse(RELEASE).expect("url");

    let got = registry.extract(&cx, &page).await.expect("extract");
    let Extraction::Playlist(list) = got else {
        panic!("expected a playlist: {got:?}");
    };
    assert_eq!(list.id, "14.1.1");
    assert!(list.entries.len() > 5, "{:?}", list.entries);

    let PlaylistEntry::Url { url, .. } = &list.entries[0] else {
        panic!("expected a link");
    };
    let got = registry.extract(&cx, url).await.expect("asset");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    assert!(file.name.starts_with("ripgrep"), "{}", file.name);
    assert!(file.size.is_some_and(|size| size > 0), "{:?}", file.size);
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
}

/// GitHub takes half a minute to make this archive, and says at once that it
/// can.
#[tokio::test]
#[ignore = "talks to github.com"]
async fn a_large_source_archive() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let url = Url::parse(LARGE_ARCHIVE).expect("url");
    let got = allmedia_extractors::registry().extract(&cx, &url).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "linux-v6.1.tar.gz");
}

#[tokio::test]
#[ignore = "talks to github.com"]
async fn missing_files() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    for link in [
        "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/nofile.zip",
        "https://github.com/BurntSushi/ripgrep/archive/refs/tags/nothing-here.zip",
    ] {
        let url = Url::parse(link).expect("url");
        let got = registry.extract(&cx, &url).await;
        assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    }
}
