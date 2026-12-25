//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test gdrive_live -- --ignored`.
//! It makes a handful of requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, Extraction, Url, types::FileInfo};
use allmedia_net::{Net, NetConfig, StatusCode};

/// Five bytes of text.
const SMALL: &str = "https://drive.google.com/file/d/0B9P1L--7Wd2vU3VUVlFnbTgtS2c/view";
/// Big Buck Bunny (an open film), too large for the virus scan.
const LARGE: &str = "https://drive.google.com/uc?id=0ByeS4oOUV-49Zzh4R1J6R09zazQ&export=download";

async fn find(cx: &ExtractCx, link: &str) -> FileInfo {
    let url = Url::parse(link).expect("url");
    match allmedia_extractors::registry().extract(cx, &url).await {
        Ok(Extraction::File(file)) => *file,
        other => panic!("{link}: {other:?}"),
    }
}

/// The first 100 bytes, asked for the way a download does.
async fn start_of(cx: &ExtractCx, file: &FileInfo) -> Vec<u8> {
    assert!(file.http_headers.is_empty());
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    response.bytes().await.expect("bytes").to_vec()
}

#[tokio::test]
#[ignore = "talks to drive.google.com"]
async fn public_files_small_and_large() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));

    let small = find(&cx, SMALL).await;
    assert_eq!((small.name.as_str(), small.size), ("spam.txt", Some(5)));
    assert_eq!(start_of(&cx, &small).await.len(), 5);

    let large = find(&cx, LARGE).await;
    assert_eq!(large.name, "Big Buck Bunny.mp4");
    assert_eq!(large.size, Some(185_972_864));
    assert!(large.url.query().is_some_and(|q| q.contains("confirm=")));
    // An MP4 starts with an `ftyp` box.
    assert_eq!(&start_of(&cx, &large).await[4..8], b"ftyp");
}
