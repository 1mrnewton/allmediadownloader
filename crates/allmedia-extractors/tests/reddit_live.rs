//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test reddit_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, Extraction, Selection, Selector, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, StatusCode};

/// A post by its community, with a hosted video that has sound.
const VIDEO: &str = "https://www.reddit.com/r/videos/comments/6rrwyj/that_small_heart_attack/";
/// Reddit's own announcement of galleries, by its id alone.
const GALLERY: &str = "https://www.reddit.com/gallery/hrrh23";

#[tokio::test]
#[ignore = "talks to reddit.com"]
async fn public_video_and_gallery() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let url = Url::parse(VIDEO).expect("url");
    let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("video") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "6rrwyj");
    assert_eq!(info.title, "That small heart attack.");
    assert!(info.duration_ms.is_some_and(|d| d > 0));
    for id in ["hls", "dash"] {
        assert!(info.formats.iter().any(|f| f.id == id), "no {id}");
    }
    let Some(Selection::Single(best)) = Selector::parse("b[protocol=http]")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no file with sound: {:?}", info.formats);
    };
    let file = cx
        .get(&best.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(file.status(), StatusCode::PARTIAL_CONTENT);

    let url = Url::parse(GALLERY).expect("url");
    let Extraction::Playlist(list) = registry.extract(&cx, &url).await.expect("gallery") else {
        panic!("expected a playlist");
    };
    assert_eq!(list.entries.len(), 3);
    let PlaylistEntry::Url { url } = &list.entries[0] else {
        panic!("expected a picture");
    };
    cx.get(url, &[]).await.expect("picture");
}
