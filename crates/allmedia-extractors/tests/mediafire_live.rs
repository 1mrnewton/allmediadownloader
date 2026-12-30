//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test mediafire_live -- --ignored`.
//! Four requests for the file, eight for the folder.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, StatusCode};

/// An 882-byte archive that a small open-source shell script names in its
/// README as the file to try it with.
const FILE: &str = "https://www.mediafire.com/file/jbbbncd27n5mukh/test.zip";
/// A key no file has.
const GONE: &str = "https://www.mediafire.com/file/aaaaaaaaaaaaaaa/x.zip/file";
/// The releases of the open-source Dynamic Audio Normalizer, as its README
/// links them. Older ones are in folders inside.
const FOLDER: &str = "https://www.mediafire.com/folder/flrb14nitnh8i/Dynamic_Audio_Normalizer";
/// A key no folder has.
const NO_FOLDER: &str = "https://www.mediafire.com/folder/aaaaaaaaaaaaa/x";

#[tokio::test]
#[ignore = "talks to mediafire.com"]
async fn public_file_and_a_missing_one() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let link = Url::parse(FILE).expect("url");
    let got = registry.extract(&cx, &link).await.expect("extract");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "test.zip");
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);

    let gone = Url::parse(GONE).expect("url");
    let got = registry.extract(&cx, &gone).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

#[tokio::test]
#[ignore = "talks to mediafire.com"]
async fn public_folder_and_a_missing_one() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let link = Url::parse(FOLDER).expect("url");
    let got = registry.extract(&cx, &link).await.expect("extract");
    let Extraction::Playlist(list) = got else {
        panic!("expected a list: {got:?}");
    };
    assert_eq!(list.title.as_deref(), Some("Dynamic Audio Normalizer"));
    // Ten of its own on 2026-12-25, and 24 in two folders.
    assert!(list.entries.len() > 20, "{}", list.entries.len());
    let Some(PlaylistEntry::Url { url, .. }) = list.entries.last() else {
        panic!("expected links: {list:?}");
    };
    let got = registry.extract(&cx, url).await.expect("entry");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    println!("{} entries, the last is {}", list.entries.len(), file.name);
    assert!(file.name.contains('.'), "{}", file.name);

    let gone = Url::parse(NO_FOLDER).expect("url");
    let got = registry.extract(&cx, &gone).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}
