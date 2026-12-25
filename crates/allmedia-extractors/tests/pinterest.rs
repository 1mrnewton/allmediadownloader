//! The Pinterest extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{FormatKind, MediaInfo, PlaylistEntry, Protocol},
};
use allmedia_net::Net;
use allmedia_testkit::{Page, PageServer, serve_pages_logged};

mod common;
use common::{UNREADABLE, default_choice, ids, no_retries};

/// A pin whose file is known to be 720 by 1280.
const SCALED: &str = include_str!("fixtures/pinterest-video-scaled.json");
const SCALED_PLAYLIST: &str = "/videos/iht/hls/aa/00/02/aa0002.m3u8";
/// A pin whose file may have any size.
const VIDEO: &str = include_str!("fixtures/pinterest-video.json");
const VIDEO_PLAYLIST: &str = "/videos/mc/hls/aa/00/01/aa0001.m3u8";
/// A video that is only a stream, and a picture.
const CAROUSEL: &str = include_str!("fixtures/pinterest-carousel.json");
const CAROUSEL_PLAYLIST: &str = "/videos/mc/hls/ff/00/06/ff0006.m3u8";

/// The path a pin's data is asked on.
fn resource(id: &str) -> String {
    format!(
        "/resource/PinResource/get/?data=%7B%22options%22%3A%7B%22field_set_key%22%3A%22test_fields%22%2C%22id%22%3A%22{id}%22%7D%7D"
    )
}

fn pin(id: &str, body: impl Into<Vec<u8>>) -> Page {
    Page::new(&resource(id), "application/json", body)
}

/// The site with these pins, and the server its videos are on with those
/// pages.
async fn site(pins: &[(&str, &str)], videos: Vec<Page>) -> (ExtractCx, PageServer, PageServer) {
    let videos = serve_pages_logged(videos).await;
    let pins = pins
        .iter()
        .map(|(id, reply)| pin(id, reply.replace("https://v1.pinimg.com", &videos.base)));
    let site = serve_pages_logged(pins.collect()).await;
    let mut patches = PatchSet::new();
    patches.set("pinterest", "api_base", site.base.clone().into());
    patches.set("pinterest", "field_set", "test_fields".into());
    let net = Net::new(&no_retries()).expect("net");
    let cx = ExtractCx::new(net).with_patches(Arc::new(patches));
    (cx, site, videos)
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

#[tokio::test]
async fn pins_through_the_registry() {
    let signed_out = r#"{"resource_response":{"error":{"http_status":401},"data":null}}"#;
    let pins = [
        ("1", VIDEO),
        ("2", include_str!("fixtures/pinterest-picture.json")),
        ("3", include_str!("fixtures/pinterest-story.json")),
        ("4", include_str!("fixtures/pinterest-not-found.json")),
        ("5", signed_out),
    ];
    let (cx, _, _) = site(&pins, Vec::new()).await;

    let Ok(Extraction::Media(info)) = extract(&cx, "https://www.pinterest.com/pin/1/").await else {
        panic!("expected media");
    };
    assert_eq!(info.extractor, "pinterest");
    assert_eq!(ids(&info), ["v_720p"]);

    // A country's own domain and a link with the title in it.
    assert!(matches!(
        extract(&cx, "https://www.pinterest.co.uk/pin/paper-boat--2/").await,
        Ok(Extraction::File(file)) if file.name == "Paper boat.png"
    ));
    assert!(matches!(
        extract(&cx, "https://pinterest.com/pin/3").await,
        Ok(Extraction::Playlist(list)) if list.entries.len() == 3
    ));

    // 4 says so in the reply, 6 with the HTTP status.
    for id in ["4", "6"] {
        let link = format!("https://www.pinterest.com/pin/{id}/");
        assert!(matches!(
            extract(&cx, &link).await,
            Err(ExtractError::NotFound)
        ));
    }
    // Nothing is asked for these, the site doesn't resolve them.
    assert!(matches!(
        extract(&cx, "https://www.pinterest.com/pin/e1_AbC/").await,
        Err(ExtractError::NotSupported(_))
    ));
    assert!(matches!(
        extract(&cx, "https://www.pinterest.com/pin/5/").await,
        Err(ExtractError::LoginRequired)
    ));
}

/// A playlist as the site writes them, with the sound apart. Its links carry
/// `token`.
fn master(token: &str) -> String {
    let quality = |average: u32, codec: &str, frame: &str| {
        format!(
            "\n#EXT-X-STREAM-INF:BANDWIDTH={},AVERAGE-BANDWIDTH={average},\
             CODECS=\"{codec},mp4a.40.29\",RESOLUTION={frame},FRAME-RATE=24,AUDIO=\"audio1\"\n\
             aa0002_{frame}.m3u8?t={token}\n",
            average * 2
        )
    };
    [
        format!(
            "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-INDEPENDENT-SEGMENTS\n\n\
             #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio1\",NAME=\"1\",LANGUAGE=\"eng\",\
             AUTOSELECT=YES,URI=\"aa0002_audio.m3u8?t={token}\",CHANNELS=\"2\"\n"
        ),
        quality(388_241, "avc1.64080D", "234x416"),
        quality(969_546, "avc1.64081F", "540x960"),
        quality(1_553_300, "avc1.64081F", "720x1280"),
    ]
    .concat()
}

fn playlist(path: &str, body: impl Into<Vec<u8>>) -> Page {
    Page::new(path, "application/x-mpegURL", body)
}

/// Extracts one pin with one page on the videos' server.
async fn video_pin(reply: &str, page: Page) -> (Result<MediaInfo, ExtractError>, PageServer) {
    let (cx, _, videos) = site(&[("1", reply)], vec![page]).await;
    let found = extract(&cx, "https://www.pinterest.com/pin/1/").await;
    let info = found.map(|found| match found {
        Extraction::Media(info) => *info,
        other => panic!("expected media, got {other:?}"),
    });
    (info, videos)
}

#[tokio::test]
async fn the_qualities_inside_the_stream() {
    let (info, videos) = video_pin(SCALED, playlist(SCALED_PLAYLIST, master("one"))).await;
    let info = info.expect("extract");
    // The file is 720 by 1280 as well, and goes before the stream.
    assert_eq!(
        ids(&info),
        ["hls-234p-388", "hls-540p-970", "hls-audio-eng", "v_720p"]
    );
    assert_eq!(default_choice(&info), "v_720p");
    let quality = &info.formats[1];
    assert_eq!(
        (quality.kind, quality.protocol),
        (FormatKind::VideoOnly, Protocol::Hls)
    );
    assert_eq!((quality.width, quality.height), (Some(540), Some(960)));
    assert_eq!((quality.fps, quality.tbr_kbps), (Some(24.0), Some(970)));
    assert_eq!(quality.vcodec.as_deref(), Some("avc1.64081F"));
    let sound = &info.formats[2];
    assert_eq!(sound.kind, FormatKind::AudioOnly);
    assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.29"));
    // Two names for one stream are one request.
    assert_eq!(videos.requests_to(SCALED_PLAYLIST).len(), 1);

    // Other links, the same ids.
    let (again, _) = video_pin(SCALED, playlist(SCALED_PLAYLIST, master("two"))).await;
    let again = again.expect("again");
    assert_eq!(ids(&again), ids(&info));
    assert_ne!(again.formats[0].url.query(), info.formats[0].url.query());
}

/// Such a file is mostly the best there is, sometimes 1080 by 1920, and the
/// stream ends at 720 by 1280. Beside sizes that are known the selector would
/// never take it.
#[tokio::test]
async fn a_file_of_unknown_size_is_the_choice() {
    let (info, _) = video_pin(VIDEO, playlist(VIDEO_PLAYLIST, master("one"))).await;
    let info = info.expect("extract");
    assert_eq!(ids(&info), ["hls-audio-eng", "v_720p"]);
    assert_eq!(default_choice(&info), "v_720p");
}

#[tokio::test]
async fn a_stream_that_cannot_be_read() {
    let mut only_stream: serde_json::Value = serde_json::from_str(SCALED).expect("json");
    let list = &mut only_stream["resource_response"]["data"]["videos"]["video_list"];
    let file = list.as_object_mut().and_then(|list| list.remove("V_720P"));
    assert!(file.is_some());
    let only_stream = only_stream.to_string();

    let (info, _) = video_pin(&only_stream, playlist(SCALED_PLAYLIST, master("one"))).await;
    assert_eq!(
        default_choice(&info.expect("extract")),
        "hls-720p-1553+hls-audio-eng"
    );
    for case in &UNREADABLE {
        let name = case.name;
        let page = || playlist(SCALED_PLAYLIST, case.body).with_status(case.status);
        let (info, _) = video_pin(SCALED, page()).await;
        assert_eq!(ids(&info.expect(name)), ["v_720p"], "{name}");
        let (error, _) = video_pin(&only_stream, page()).await;
        let error = error.expect_err(name);
        assert!((case.is_reported)(&error), "{name}: {error:?}");
    }
}

#[tokio::test]
async fn a_stream_among_several_items() {
    let link = "https://www.pinterest.com/pin/1/";
    let entries = async |page: Page| {
        let (cx, _, _) = site(&[("1", CAROUSEL)], vec![page]).await;
        extract(&cx, link).await.map(|found| match found {
            Extraction::Playlist(list) => list.entries,
            other => panic!("expected a playlist, got {other:?}"),
        })
    };
    let all = entries(playlist(CAROUSEL_PLAYLIST, master("one"))).await;
    let all = all.expect("both");
    assert_eq!(all.len(), 2);
    let PlaylistEntry::Media(video) = &all[0] else {
        panic!("expected a video, got {:?}", all[0]);
    };
    assert_eq!(default_choice(video), "hls-720p-1553+hls-audio-eng");

    // Without its only stream there is no video, but still the picture.
    let refused = playlist(CAROUSEL_PLAYLIST, "").with_status(403);
    let rest = entries(refused).await.expect("the picture");
    assert!(matches!(rest.as_slice(), [PlaylistEntry::Url { .. }]));
    // It may be there later.
    let busy = playlist(CAROUSEL_PLAYLIST, "").with_status(503);
    let error = entries(busy).await.expect_err("busy");
    assert_eq!(error.http_status(), Some(503));
}

#[tokio::test]
async fn profiles_and_boards_are_named_without_a_request() {
    let (cx, site, _) = site(&[], Vec::new()).await;
    for (link, want) in [
        (
            "https://www.pinterest.com/samplepinner/",
            "Pinterest profiles aren't supported yet",
        ),
        (
            "https://www.pinterest.co.uk/samplepinner/_created/",
            "Pinterest profiles aren't supported yet",
        ),
        (
            "https://www.pinterest.com/samplepinner/paper-boats/",
            "Pinterest boards aren't supported yet",
        ),
    ] {
        let error = extract(&cx, link).await.expect_err(link);
        assert_eq!(error.to_string(), want, "{link}");
    }
    assert!(site.request_log.lock().expect("log").is_empty());
}
