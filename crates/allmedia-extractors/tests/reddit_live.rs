//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test reddit_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{
    ExtractCx, Extraction, Selection, Selector, Url,
    types::{MediaInfo, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, StatusCode};

/// A post by its community, with a hosted video that has sound.
const VIDEO: &str = "https://www.reddit.com/r/videos/comments/6rrwyj/that_small_heart_attack/";
/// The video of that post, by its own id.
const VIDEO_FILE: &str = "https://v.redd.it/zv89llsvexdz";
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

    // The same video by its direct link. Reddit tells some networks which post
    // it belongs to, and then both links offer the same formats. It refuses
    // others, and then only the streams can be found.
    let url = Url::parse(VIDEO_FILE).expect("url");
    let Extraction::Media(direct) = registry.extract(&cx, &url).await.expect("direct link") else {
        panic!("expected media");
    };
    let ids =
        |info: &MediaInfo| -> Vec<String> { info.formats.iter().map(|f| f.id.clone()).collect() };
    println!("post: {:?}, direct link: {:?}", ids(&info), ids(&direct));
    if direct.id == info.id {
        assert_eq!(ids(&direct), ids(&info));
    } else {
        assert_eq!(direct.id, "zv89llsvexdz");
        assert_eq!(ids(&direct), ["hls", "dash"]);
        // Streams of the same video.
        for (a, b) in direct.formats.iter().zip(&info.formats) {
            assert_eq!((&a.id, a.url.path()), (&b.id, b.url.path()));
        }
    }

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
