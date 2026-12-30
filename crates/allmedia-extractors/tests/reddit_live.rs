//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test reddit_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{
    ExtractCx, Extraction, Selection, Selector, Url,
    types::{FormatKind, MediaInfo, PlaylistEntry, Protocol},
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

/// The sound of this video is apart, and its best picture is in the stream.
fn check_stream(info: &MediaInfo) {
    let selector = Selector::parse("bv*+ba").expect("selector");
    let Some(Selection::Merge { video, audio }) = selector.select(&info.formats, info.duration_ms)
    else {
        panic!("no picture and sound: {:?}", info.formats);
    };
    assert_eq!((video.width, video.height), (Some(352), Some(640)));
    assert_eq!(audio.kind, FormatKind::AudioOnly);
    for format in [video, audio] {
        assert_eq!(format.protocol, Protocol::Hls, "{}", format.id);
    }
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
    check_stream(&info);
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
    // belongs to, the streams are all there is, with sound.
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
    check_stream(&direct);
    for format in info.formats.iter().chain(&direct.formats) {
        let is_silent = format.kind == FormatKind::VideoOnly;
        let expected = is_silent.then_some("no sound");
        if format.kind.has_video() {
            assert_eq!(format.note.as_deref(), expected, "{}", format.id);
        }
    }
    // Its sound tracks have one name, and differ in what is shown of them.
    let sounds = direct.formats.iter().filter(|f| !f.kind.has_video());
    let sounds: Vec<_> = sounds.map(|f| (f.note.as_deref(), f.tbr_kbps)).collect();
    println!("sounds: {sounds:?}");
    let different: std::collections::HashSet<_> = sounds.iter().collect();
    assert_eq!(different.len(), sounds.len());
    assert!(sounds.iter().all(|(_, kbps)| kbps.is_some()));

    let url = Url::parse(GALLERY).expect("url");
    let Extraction::Playlist(list) = registry.extract(&cx, &url).await.expect("gallery") else {
        panic!("expected a playlist");
    };
    assert_eq!(list.entries.len(), 3);
    let PlaylistEntry::Url { url, .. } = &list.entries[0] else {
        panic!("expected a picture");
    };
    cx.get(url, &[]).await.expect("picture");
}
