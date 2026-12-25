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

fn ids(info: &MediaInfo) -> Vec<&str> {
    info.formats.iter().map(|f| f.id.as_str()).collect()
}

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
    let has_file = ids(&info).iter().any(|id| id.starts_with("mp4-"));
    assert!(has_file, "no mp4 file: {:?}", ids(&info));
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

    // The same video by its direct link. Where Reddit doesn't say which post it
    // belongs to, the streams are all there is, and their note points to the
    // post. Where it does, this is the post, and there is nothing to note.
    let url = Url::parse(VIDEO_FILE).expect("url");
    let Extraction::Media(direct) = registry.extract(&cx, &url).await.expect("direct link") else {
        panic!("expected media");
    };
    let found_post = direct.id == info.id;
    println!("post: {:?}", ids(&info));
    println!("direct link: {:?}, post found: {found_post}", ids(&direct));
    if !found_post {
        assert_eq!(direct.id, "zv89llsvexdz");
        assert_eq!(direct.title, "Reddit video zv89llsvexdz");
    }
    for id in ["hls", "dash"] {
        let format = direct.formats.iter().find(|f| f.id == id);
        let note = format.unwrap_or_else(|| panic!("no {id}")).note.as_deref();
        let expected = (!found_post).then_some("the post's own link offers files with sound");
        assert_eq!(note, expected, "{id}");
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
