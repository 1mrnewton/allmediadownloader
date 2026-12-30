//! Against the real sites. Run with
//! `cargo test -p allmedia-extractors --test onedrive_live -- --ignored`.
//! Three requests for the personal share, two for the SharePoint one, nine for
//! the folder and one that is gone.
//! Only the first 100 bytes of each file are asked for.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Url,
    types::{FileInfo, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, StatusCode};

/// Other people's shares, open to anyone for years. They may disappear, and
/// then these tests fail through no fault of the code.
const PERSONAL: &str = "https://1drv.ms/v/s!AtOM4nXMml6LhVtwL9LELS4JOEN7?e=294Cws";
const SHAREPOINT: &str = "https://greaternyace.sharepoint.com/:v:/s/acementornydrive/ETski5eAfNVEoPRZUAyy1wEBpLgVFYWso5bjbZjfBLlPUg?e=PQUfVb";
/// Trained models of an open-source video codec, which its README links.
const FOLDER: &str =
    "https://1drv.ms/f/c/2866592d5c55df8c/IgAalzb_985lQ79GkXyW2P5OASPpZHHcrcGWEVQxO-mQCVg?e=qyvMN6";
/// A folder that was shared once.
const GONE: &str = "https://1drv.ms/f/c/8eb5bd32c534a1d1/QtGhNMUyvbUggI5pAAAAAAAAKjWf9HxrAn-GDQ";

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

#[tokio::test]
#[ignore = "talks to OneDrive"]
async fn public_folder_and_one_that_is_gone() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let link = Url::parse(FOLDER).expect("url");
    let got = registry.extract(&cx, &link).await.expect("extract");
    let Extraction::Playlist(list) = got else {
        panic!("expected a list: {got:?}");
    };
    assert_eq!(list.title.as_deref(), Some("CVPR2026"));
    // Four on 2026-12-25.
    println!("{} entries", list.entries.len());
    let Some(PlaylistEntry::Url { url, .. }) = list.entries.first() else {
        panic!("expected links: {list:?}");
    };
    let file = file_at(url.as_str()).await;
    println!("the first is {}, {:?} bytes", file.name, file.size);
    assert!(file.name.ends_with(".pth.tar"), "{}", file.name);

    let gone = Url::parse(GONE).expect("url");
    let got = registry.extract(&cx, &gone).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}
