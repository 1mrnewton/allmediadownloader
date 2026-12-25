//! The Bluesky extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{FormatKind, MediaInfo, Protocol},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};

mod common;
use common::{UNREADABLE, default_choice, ids, no_retries};

const VIDEO: &str = include_str!("fixtures/bluesky-video.json");
const SIGNED_IN: &str = include_str!("fixtures/bluesky-signed-in-only.json");
const DID: &str = include_str!("fixtures/bluesky-did.json");

/// The path the API is asked on for a post.
fn thread(actor: &str, rkey: &str) -> String {
    format!(
        "/xrpc/app.bsky.feed.getPostThread?uri=at%3A%2F%2F{actor}%2Fapp.bsky.feed.post%2F{rkey}&depth=0&parentHeight=0"
    )
}

/// Where the video of [`VIDEO`] is on its server.
const FOLDER: &str = "/watch/did%3Aplc%3Asampleauthor000000000001/bafkreisamplevideo";
const LINK: &str = "https://bsky.app/profile/sample.example/post/3kvideo000001";

/// The site's API and the directory of accounts, both on one server.
async fn cx(pages: Vec<Page>) -> ExtractCx {
    cx_logged(pages).await.0
}

async fn cx_logged(pages: Vec<Page>) -> (ExtractCx, PageServer) {
    let server = serve_pages_logged(pages).await;
    let mut patches = PatchSet::new();
    patches.set("bluesky", "api_base", server.base.clone().into());
    patches.set("bluesky", "did_directory", server.base.clone().into());
    let net = Net::new(&no_retries()).expect("net");
    (ExtractCx::new(net).with_patches(Arc::new(patches)), server)
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

/// The playlist of a video as the site writes them. Its links carry `token`.
fn master(token: &str) -> String {
    format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n\
         #EXT-X-STREAM-INF:PROGRAM-ID=0,BANDWIDTH=1025477,AVERAGE-BANDWIDTH=728365,\
         CODECS=\"avc1.4d401e,mp4a.40.2\",RESOLUTION=360x640\n\
         360p/video.m3u8?session_id={token}\n\
         #EXT-X-STREAM-INF:PROGRAM-ID=0,BANDWIDTH=3564229,AVERAGE-BANDWIDTH=2474861,\
         CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=720x1280\n\
         720p/video.m3u8?session_id={token}\n"
    )
}

fn playlist(body: impl Into<Vec<u8>>) -> Page {
    let path = format!("{FOLDER}/playlist.m3u8");
    Page::new(&path, "application/x-mpegURL", body)
}

/// What the site knows of [`VIDEO`], `original` with the file as uploaded,
/// and `stream` for its playlist.
async fn video(original: bool, stream: Page) -> (Result<MediaInfo, ExtractError>, PageServer) {
    let videos = serve_pages_logged(vec![stream]).await;
    let reply = VIDEO.replace("https://video.bsky.app", &videos.base);
    assert_ne!(reply, VIDEO);
    let json = "application/json";
    let mut pages = vec![Page::new(
        &thread("sample.example", "3kvideo000001"),
        json,
        reply,
    )];
    if original {
        pages.push(Page::new("/did:plc:sampleauthor000000000001", json, DID));
    }
    let info = extract(&cx(pages).await, LINK)
        .await
        .map(|found| match found {
            Extraction::Media(info) => *info,
            other => panic!("expected media, got {other:?}"),
        });
    (info, videos)
}

#[tokio::test]
async fn a_video_post_with_its_original_file() {
    let (info, videos) = video(true, playlist(master("one"))).await;
    let info = info.expect("extract");
    // The upload is 720 by 1280, so the stream's copy of that is needless.
    assert_eq!(ids(&info), ["hls-360p-728", "source"]);
    assert_eq!(default_choice(&info), "source");
    let source = &info.formats[1];
    assert_eq!(source.protocol, Protocol::Http);
    let small = &info.formats[0];
    assert_eq!(
        (small.kind, small.protocol),
        (FormatKind::Muxed, Protocol::Hls)
    );
    assert_eq!((small.width, small.height), (Some(360), Some(640)));
    assert_eq!(small.vcodec.as_deref(), Some("avc1.4d401e"));
    assert_eq!(small.acodec.as_deref(), Some("mp4a.40.2"));
    assert_eq!(small.tbr_kbps, Some(728));
    assert_eq!(small.url.query(), Some("session_id=one"));
    let master = format!("{FOLDER}/playlist.m3u8");
    assert_eq!(videos.requests_to(&master).len(), 1);
}

#[tokio::test]
async fn the_stream_is_enough_without_the_data_server() {
    // No DID document: only the original file is missing.
    let (info, _) = video(false, playlist(master("one"))).await;
    let info = info.expect("extract");
    assert_eq!(ids(&info), ["hls-360p-728", "hls-720p-2475"]);
    assert_eq!(default_choice(&info), "hls-720p-2475");

    // The links are new each time, the ids are not.
    let (again, _) = video(false, playlist(master("two"))).await;
    let again = again.expect("again");
    assert_eq!(ids(&again), ids(&info));
    assert_ne!(again.formats[0].url.query(), info.formats[0].url.query());
}

/// Some posts state the shape of a video, not its size. Then the uploaded file
/// is asked for it, and if that doesn't answer, it stands for no quality.
#[tokio::test]
async fn an_upload_of_unknown_size() {
    let reply = VIDEO
        .replace("https://video.bsky.app", "http://video.test")
        .replace(
            "\"width\": 720, \"height\": 1280",
            "\"width\": 9, \"height\": 16",
        );
    let json = "application/json";
    let post = thread("sample.example", "3kvideo000001");
    let mut stream = playlist(master("one"));
    stream.path.insert_str(0, "http://video.test");
    // The server is the client's proxy, so that nothing leaves this machine,
    // and has no answer for the author's data server.
    let server = serve_pages_logged(vec![
        Page::new(&format!("http://api.test{post}"), json, reply),
        Page::new(
            "http://api.test/did:plc:sampleauthor000000000001",
            json,
            DID,
        ),
        stream,
    ])
    .await;
    let mut patches = PatchSet::new();
    patches.set("bluesky", "api_base", "http://api.test".into());
    patches.set("bluesky", "did_directory", "http://api.test".into());
    let config = NetConfig {
        proxy: Some(Url::parse(&server.base).expect("url")),
        ..no_retries()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    let Ok(Extraction::Media(info)) = extract(&cx, LINK).await else {
        panic!("expected media");
    };
    assert_eq!(ids(&info), ["hls-360p-728", "hls-720p-2475", "source"]);
    assert_eq!(info.formats[2].width, None);
    assert_eq!(default_choice(&info), "hls-720p-2475");
    assert_eq!(server.requests_to("data.example:443").len(), 1);
}

#[tokio::test]
async fn a_stream_that_cannot_be_read() {
    for case in &UNREADABLE {
        let name = case.name;
        let page = || playlist(case.body).with_status(case.status);
        let (info, _) = video(true, page()).await;
        assert_eq!(ids(&info.expect(name)), ["source"], "{name}");
        let (error, _) = video(false, page()).await;
        let error = error.expect_err(name);
        assert!((case.is_reported)(&error), "{name}: {error:?}");
    }
}

#[tokio::test]
async fn posts_that_cannot_be_shown() {
    let hidden = thread("sample.example", "3khidden00001");
    let cx = cx(vec![Page::new(&hidden, "application/json", SIGNED_IN)]).await;
    // The author wants signed-in viewers only.
    let hidden = "https://bsky.app/profile/sample.example/post/3khidden00001";
    assert!(matches!(
        extract(&cx, hidden).await,
        Err(ExtractError::LoginRequired)
    ));
    // Unknown to the server.
    let gone = "https://bsky.app/profile/sample.example/post/3kgone";
    assert!(matches!(
        extract(&cx, gone).await,
        Err(ExtractError::NotFound)
    ));
}

#[tokio::test]
async fn pages_with_many_posts_are_named_without_a_request() {
    let (cx, server) = cx_logged(Vec::new()).await;
    for (link, want) in [
        (
            "https://bsky.app/profile/sample.example",
            "Bluesky profiles aren't supported yet",
        ),
        (
            "https://bsky.app/profile/did:plc:sampleauthor000000000001/",
            "Bluesky profiles aren't supported yet",
        ),
        (
            "https://bsky.app/profile/sample.example/lists/3k",
            "Bluesky feeds and lists aren't supported yet",
        ),
    ] {
        let error = extract(&cx, link).await.expect_err(link);
        assert_eq!(error.to_string(), want, "{link}");
    }
    assert!(server.request_log.lock().expect("log").is_empty());
}
