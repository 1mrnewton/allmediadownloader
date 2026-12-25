//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test dropbox_live -- --ignored`.
//! It makes a handful of requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url};
use allmedia_net::{Net, NetConfig, StatusCode};

/// A public drone video of 3.5 GB; only its first bytes are read.
const FILE: &str = "https://www.dropbox.com/scl/fi/r2kd2skcy5ylbbta5y1pz/DJI_0003.MP4\
                    ?dl=0&rlkey=wcdgqangn7t3lnmmv6li9mu9h";
const GONE: &str = "https://www.dropbox.com/scl/fi/aaaaaaaaaaaaaaaaaaaaa/nothing.txt\
                    ?rlkey=aaaaaaaaaaaaaaaaaaaaaaaaa&dl=0";

#[tokio::test]
#[ignore = "talks to dropbox.com"]
async fn public_file_and_a_dead_link() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let url = Url::parse(FILE).expect("url");
    let Extraction::File(file) = registry.extract(&cx, &url).await.expect("extract") else {
        panic!("expected a file");
    };
    assert_eq!(file.name, "DJI_0003.MP4");
    assert_eq!(file.size, Some(3_774_375_295));
    assert_eq!(file.url.host_str(), Some("www.dropbox.com"));
    assert!(file.http_headers.is_empty());

    // The link handed back redirects to the bytes, and serves ranges.
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let start = response.bytes().await.expect("bytes");
    // An MP4 starts with an `ftyp` box.
    assert_eq!(&start[4..8], b"ftyp");

    let gone = Url::parse(GONE).expect("url");
    let err = registry.extract(&cx, &gone).await.expect_err("dead link");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
}
