//! Against the real site. Run with `cargo test -p allmedia-extractors -- --ignored`.
//! Each test makes a handful of requests; don't run them in a loop.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selection, Selector, Url, types::MediaInfo,
};
use allmedia_net::{Net, NetConfig, StatusCode};

const VIDEO: &str = "https://www.tiktok.com/@scout2015/video/6718335390845095173";

/// A video with a licensed song. The one above has a sound of its own.
const SONG: &str = "https://www.tiktok.com/@patroxofficial/video/6742501081818877190";

/// A short link that leads nowhere: the site redirects it to its home page.
const DEAD_SHORT_LINK: &str = "https://www.tiktok.com/t/ZTRC5xgJp";

#[tokio::test]
#[ignore = "talks to tiktok.com"]
async fn public_video_and_its_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("tiktok"));

    let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "6718335390845095173");
    assert!(!info.title.is_empty());
    assert!(info.duration_ms.is_some_and(|d| d > 0));
    assert!(info.formats.len() > 1, "{:?}", info.formats);
    assert_eq!(sound(&info), "mp3");

    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format");
    };
    // The first 100 bytes, with the headers the extractor said are needed.
    let headers: Vec<(&str, &str)> = info
        .http_headers
        .iter()
        .chain(&best.http_headers)
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain([("Range", "bytes=0-99")])
        .collect();
    let response = cx.get(&best.url, &headers).await.expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
}

/// The extension of the post's sound.
fn sound(info: &MediaInfo) -> &str {
    let sound = info.formats.iter().find(|f| f.id == "sound");
    &sound.expect("a sound").ext
}

#[tokio::test]
#[ignore = "talks to tiktok.com"]
async fn a_song_is_another_kind_of_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let url = Url::parse(SONG).expect("url");
    let found = allmedia_extractors::registry().extract(&cx, &url).await;
    let Extraction::Media(info) = found.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(sound(&info), "m4a");
}

#[tokio::test]
#[ignore = "talks to tiktok.com"]
async fn dead_short_link() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let url = Url::parse(DEAD_SHORT_LINK).expect("url");
    let err = allmedia_extractors::registry()
        .extract(&cx, &url)
        .await
        .expect_err("dead link");
    assert!(matches!(err, ExtractError::NotFound), "{err}");
}
