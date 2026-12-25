//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test mediafire_live -- --ignored`.
//! Four requests.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url};
use allmedia_net::{Net, NetConfig, StatusCode};

/// An 882-byte archive that a small open-source shell script names in its
/// README as the file to try it with.
const FILE: &str = "https://www.mediafire.com/file/jbbbncd27n5mukh/test.zip";
/// A key no file has.
const GONE: &str = "https://www.mediafire.com/file/aaaaaaaaaaaaaaa/x.zip/file";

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
