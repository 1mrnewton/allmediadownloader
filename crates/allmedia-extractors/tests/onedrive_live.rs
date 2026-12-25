//! Against the real sites. Run with
//! `cargo test -p allmedia-extractors --test onedrive_live -- --ignored`.
//! Three requests for the personal share, two for the SharePoint one.
//! Only the first 100 bytes of each file are asked for.

use allmedia_extract::{ExtractCx, Extraction, Url, types::FileInfo};
use allmedia_net::{Net, NetConfig, StatusCode};

/// Other people's shares, open to anyone for years. They may disappear, and
/// then these tests fail through no fault of the code.
const PERSONAL: &str = "https://1drv.ms/v/s!AtOM4nXMml6LhVtwL9LELS4JOEN7?e=294Cws";
const SHAREPOINT: &str = "https://greaternyace.sharepoint.com/:v:/s/acementornydrive/ETski5eAfNVEoPRZUAyy1wEBpLgVFYWso5bjbZjfBLlPUg?e=PQUfVb";

async fn file_at(link: &str) -> FileInfo {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let link = Url::parse(link).expect("url");
    let got = allmedia_extractors::registry()
        .extract(&cx, &link)
        .await
        .expect("extract");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.extractor, "onedrive");
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    *file
}

#[tokio::test]
#[ignore = "talks to OneDrive"]
async fn public_personal_share() {
    let file = file_at(PERSONAL).await;
    assert_eq!(file.name, "LG New York HDR UHD 4K Demo.ts");
    assert_eq!(file.size, Some(469_857_120));
}

#[tokio::test]
#[ignore = "talks to sharepoint.com"]
async fn public_sharepoint_share() {
    let file = file_at(SHAREPOINT).await;
    assert_eq!(file.name, "930103681233985536.mp4");
    assert_eq!(file.size, Some(351_866_951));
}
