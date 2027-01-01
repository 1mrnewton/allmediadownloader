//! The X extractor end to end through the registry, against a local server
//! standing in for the site's API. Nothing here leaves this machine.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{Format, FormatKind, MediaInfo, PlaylistEntry, Protocol},
};
use allmedia_net::{
    HopHeaders, Net,
    header::{COOKIE, HeaderMap, HeaderValue},
};
use allmedia_testkit::{Page, PageServer, serve_pages, serve_pages_logged};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Barrier,
};

mod common;
use common::{UNREADABLE, default_choice, ids, no_retries};

const CARD_PLAYER: &str = include_str!("fixtures/x-card-player.json");
const GONE: &str = include_str!("fixtures/x-gone.json");
const MIXED: &str = include_str!("fixtures/x-mixed.json");
const PICTURE: &str = include_str!("fixtures/x-picture.json");
const SIGN_IN: &str = include_str!("fixtures/x-sign-in.json");
const VIDEO: &str = include_str!("fixtures/x-video.json");
const VIDEOS: &str = include_str!("fixtures/x-videos.json");

/// A context whose X requests go to `base` instead of the site, with a
/// query short enough to serve by its exact address.
fn cx(base: &str) -> ExtractCx {
    let mut patches = PatchSet::new();
    for (name, value) in [
        ("api_base", base),
        ("query_id", "TestQuery"),
        ("operation", "PostById"),
        ("variables", r#"{"tweetId":"{id}"}"#),
        ("features", "{}"),
        ("field_toggles", "{}"),
    ] {
        patches.set("x", name, value.into());
    }
    ExtractCx::new(Net::new(&no_retries()).expect("net")).with_patches(Arc::new(patches))
}

/// The address the extractor asks for post `id` at, under those patches.
fn query_path(id: &str) -> String {
    let mut url = Url::parse("http://localhost/graphql/TestQuery/PostById").expect("url");
    url.query_pairs_mut()
        .append_pair("variables", &format!(r#"{{"tweetId":"{id}"}}"#))
        .append_pair("features", "{}")
        .append_pair("fieldToggles", "{}");
    format!("{}?{}", url.path(), url.query().expect("query"))
}

/// A stand-in API: hands out a guest token and answers the post query for
/// each `(post id, reply)`. Returns its base address. The videos' own server
/// is another one that has nothing, so their playlists can't be read.
async fn api(replies: &[(&str, &str)]) -> String {
    api_with_videos(replies, Vec::new()).await.0
}

/// [`api`], with these pages on the server the videos are on.
async fn api_with_videos(replies: &[(&str, &str)], videos: Vec<Page>) -> (String, PageServer) {
    let videos = serve_pages_logged(videos).await;
    let mut pages = vec![Page::new(
        "/1.1/guest/activate.json",
        "application/json",
        r#"{"guest_token":"1700000000000000999"}"#,
    )];
    for (id, reply) in replies {
        let reply = reply.replace("https://video.twimg.com", &videos.base);
        pages.push(Page::new(&query_path(id), "application/json", reply));
    }
    (serve_pages(pages).await, videos)
}

/// A server that answers every request the same way and keeps what it was
/// asked (the request heads). For what `serve_pages` cannot do: statuses
/// other than 200 and 404, and a look at the headers sent.
fn answer_all(status: &'static str, body: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else {
                return;
            };
            let mut head = Vec::new();
            let mut chunk = [0u8; 2048];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut chunk) {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            seen.lock()
                .expect("lock")
                .push(String::from_utf8_lossy(&head).into_owned());
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes());
        }
    });
    (base, asked)
}

fn url(s: &str) -> Url {
    Url::parse(s).expect("url")
}

#[tokio::test]
async fn a_video_post_through_the_registry() {
    let base = api(&[("1700000000000000001", VIDEO)]).await;
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());
    let link = url("https://x.com/sample_creator/status/1700000000000000001?s=20");
    assert_eq!(registry.find(&link).map(|e| e.id()), Some("x"));

    let Extraction::Media(info) = registry.extract(&cx, &link).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.extractor, "x");
    assert_eq!(info.id, "1700000000000000001-1700000000000000101");
    assert_eq!(info.title, "Morning walk by the lagoon & back 🌅🌅");
    assert_eq!(info.duration_ms, Some(15_488));
    assert_eq!(ids(&info), ["http-288", "http-832", "http-2176"]);

    // The same post by its other addresses, and read a second time: the
    // same media with the same format ids.
    for other in [
        "https://twitter.com/i/web/status/1700000000000000001",
        "https://mobile.twitter.com/someone_else/status/1700000000000000001/video/1",
        "https://x.com/sample_creator/status/1700000000000000001?s=20",
    ] {
        let again = registry.extract(&cx, &url(other)).await.expect(other);
        assert_eq!(again, Extraction::Media(info.clone()), "{other}");
    }
}

#[tokio::test]
async fn pictures_and_picked_attachments() {
    let base = api(&[
        ("1700000000000000004", PICTURE),
        ("1700000000000000006", MIXED),
    ])
    .await;
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());

    // One picture is a plain file.
    let link = url("https://x.com/sample_creator/status/1700000000000000004");
    let Extraction::File(file) = registry.extract(&cx, &link).await.expect("picture") else {
        panic!("expected a file");
    };
    assert_eq!(file.name, "Pc0401iiiiJJJJ.jpg");
    assert_eq!(file.url.query(), Some("name=orig"));

    // A picture and a video: a playlist of a link and a video.
    let post = "https://x.com/sample_creator/status/1700000000000000006";
    let Extraction::Playlist(list) = registry.extract(&cx, &url(post)).await.expect("post") else {
        panic!("expected a playlist");
    };
    let [
        PlaylistEntry::Url { url: picture, .. },
        PlaylistEntry::Media(video),
    ] = list.entries.as_slice()
    else {
        panic!("expected a picture and a video, got {:?}", list.entries);
    };
    assert_eq!(picture.host_str(), Some("pbs.twimg.com"));
    assert_eq!(video.id, "1700000000000000006-1700000000000000602");

    // The video's own page picks it again, under the same id and formats.
    let picked = registry
        .extract(&cx, &video.webpage_url)
        .await
        .expect("picked");
    assert_eq!(picked, Extraction::Media(video.clone()));
    let first = registry
        .extract(&cx, &url(&format!("{post}/photo/1")))
        .await
        .expect("first");
    assert!(matches!(first, Extraction::File(_)), "{first:?}");
}

#[tokio::test]
async fn refusals_by_kind() {
    let base = api(&[
        ("1700000000000000020", SIGN_IN),
        ("1700000000000000021", GONE),
    ])
    .await;
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());
    let extract = async |link: &str| {
        registry
            .extract(&cx, &url(link))
            .await
            .expect_err("refusal")
    };

    let err = extract("https://x.com/a/status/1700000000000000020").await;
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    let err = extract("https://x.com/a/status/1700000000000000021").await;
    assert!(matches!(err, ExtractError::NotFound), "{err}");

    // A query the server does not know (here: a post it has no reply for)
    // is a sign the extractor is out of date, not that the post is gone.
    let err = extract("https://x.com/a/status/1700000000000000022").await;
    assert!(matches!(err, ExtractError::Parse { .. }), "{err}");
    assert!(err.to_string().contains("HTTP 404"), "{err}");

    // Broadcasts and Spaces are turned down before any request is made.
    let nowhere = self::cx("http://127.0.0.1:9");
    for live in [
        "https://x.com/i/broadcasts/1AbCdEfGhIjKl",
        "https://x.com/i/spaces/1AbCdEfGhIjKl",
    ] {
        let err = registry
            .extract(&nowhere, &url(live))
            .await
            .expect_err("live");
        assert_eq!(
            err.to_string(),
            "X broadcasts and Spaces aren't supported yet"
        );
    }
    // So are the pages of accounts.
    let err = registry
        .extract(&nowhere, &url("https://x.com/sample_creator"))
        .await
        .expect_err("profile");
    assert!(
        matches!(err, ExtractError::NotSupported("X profiles")),
        "{err}"
    );
}

#[tokio::test]
async fn a_player_card_is_handed_to_the_site_it_plays() {
    // The other site is a second local server. The card in the reply has to
    // point at it, so the reply is rewritten for this run.
    let other_site = serve_pages(vec![
        Page::new(
            "/video/551",
            "text/html; charset=utf-8",
            r#"<html><head><title>A short film</title>
               <meta property="og:title" content="A short film">
               <meta property="og:video" content="/files/551.mp4">
               </head></html>"#,
        ),
        Page::new("/files/551.mp4", "video/mp4", vec![0u8; 1024]),
    ])
    .await;
    let reply = CARD_PLAYER.replace(
        "https://player.videos.example/video/551?h=abc",
        &format!("{other_site}/video/551"),
    );
    assert_ne!(reply, CARD_PLAYER);
    let base = api(&[("1700000000000000008", &reply)]).await;
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());

    let link = url("https://x.com/sample_creator/status/1700000000000000008");
    let Extraction::Media(info) = registry.extract(&cx, &link).await.expect("hand-off") else {
        panic!("expected media");
    };
    // Found by the fallback extractor on the other site's page.
    assert_eq!(info.extractor, "generic");
    assert_eq!(info.title, "A short film");
    assert_eq!(
        info.formats[0].url.as_str(),
        format!("{other_site}/files/551.mp4")
    );
}

#[tokio::test]
async fn what_the_api_is_sent() {
    // One reply serves as both: it holds a guest token and (no) post.
    let (base, asked) = answer_all(
        "200 OK",
        r#"{"guest_token":"1700000000000000999","data":{"tweetResult":{}}}"#,
    );
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());
    let link = url("https://x.com/a/status/1700000000000000030");
    let err = registry.extract(&cx, &link).await.expect_err("no post");
    assert!(matches!(err, ExtractError::NotFound), "{err}");

    let asked = asked.lock().expect("lock").clone();
    let [guest, query] = asked.as_slice() else {
        panic!("expected two requests, got {asked:?}");
    };
    // Header names are compared in lowercase: HTTP does not care.
    let (guest, query) = (guest.to_lowercase(), query.to_lowercase());
    assert!(
        guest.starts_with("post /1.1/guest/activate.json http/1.1\r\n"),
        "{guest}"
    );
    assert!(guest.contains("\r\nauthorization: bearer aaaa"), "{guest}");
    assert!(!guest.contains("x-guest-token"), "{guest}");
    assert!(
        query.starts_with(&format!(
            "get {} http/1.1\r\n",
            query_path("1700000000000000030").to_lowercase()
        )),
        "{query}"
    );
    assert!(query.contains("\r\nauthorization: bearer aaaa"), "{query}");
    assert!(
        query.contains("\r\nx-guest-token: 1700000000000000999\r\n"),
        "{query}"
    );
    // No cookie is ever sent: the extractor works signed out.
    assert!(!guest.contains("\r\ncookie:") && !query.contains("\r\ncookie:"));
}

#[tokio::test]
async fn refusals_by_status() {
    let registry = allmedia_extractors::registry();
    let link = url("https://x.com/a/status/1700000000000000031");
    for status in [
        "429 Too Many Requests",
        "403 Forbidden",
        "401 Unauthorized",
        "400 Bad Request",
        "503 Service Unavailable",
    ] {
        let (base, asked) = answer_all(status, "{}");
        let err = registry.extract(&cx(&base), &link).await.expect_err(status);
        match status {
            "429 Too Many Requests" => {
                assert!(matches!(err, ExtractError::RateLimited), "{err}");
            }
            "403 Forbidden" | "401 Unauthorized" => {
                assert!(
                    matches!(err, ExtractError::LoginRequired),
                    "{status}: {err}"
                );
            }
            "400 Bad Request" => {
                assert!(matches!(err, ExtractError::Parse { .. }), "{err}");
                assert!(err.to_string().contains("HTTP 400"), "{err}");
            }
            // Anything else stays the network failure it is.
            _ => assert_eq!(err.http_status(), Some(503), "{err}"),
        }
        // Turned away at the first request: the second is never made.
        assert_eq!(asked.lock().expect("lock").len(), 1, "{status}");
    }

    // A guest token reply without a token is not understood.
    let (base, _) = answer_all("200 OK", "{}");
    let err = registry
        .extract(&cx(&base), &link)
        .await
        .expect_err("no token");
    assert!(matches!(err, ExtractError::Parse { .. }), "{err}");
}

/// The playlist of [`VIDEO`], where the fixture says it is.
const PLAYLIST: &str = "/amplify_video/1700000000000000101/pl/Pl0101aaaaBBBB.m3u8?tag=14&v=cfc";
const POST: &str = "1700000000000000001";

/// A playlist as the site writes them, with a quality above the files. Its
/// links carry `token`.
fn master(token: &str) -> String {
    let sound = |kbps: u32| {
        format!(
            "#EXT-X-MEDIA:NAME=\"Audio\",TYPE=AUDIO,GROUP-ID=\"audio-{kbps}000\",\
             AUTOSELECT=YES,URI=\"/pl/mp4a/{kbps}000/{token}.m3u8\"\n"
        )
    };
    let quality = |average: u32, frame: &str, codec: &str, sound: u32| {
        format!(
            "#EXT-X-STREAM-INF:AVERAGE-BANDWIDTH={average},BANDWIDTH={},RESOLUTION={frame},\
             CODECS=\"mp4a.40.2,{codec}\",FRAME-RATE=30.000,AUDIO=\"audio-{sound}000\"\n\
             /pl/avc1/{frame}/{token}.m3u8\n",
            average * 2
        )
    };
    [
        "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-INDEPENDENT-SEGMENTS\n".to_owned(),
        sound(32),
        sound(64),
        sound(128),
        quality(191_874, "272x270", "avc1.4D400D", 32),
        quality(343_101, "364x360", "avc1.4D4015", 64),
        // Bigger than the best file, although it has fewer bits.
        quality(716_185, "728x720", "avc1.64001F", 128),
        quality(1_402_250, "1092x1080", "avc1.640028", 128),
    ]
    .concat()
}

fn playlist(body: impl Into<Vec<u8>>) -> Page {
    Page::new(PLAYLIST, "application/x-mpegURL", body)
}

/// Extracts the video post with these pages on the videos' server.
async fn video_post(
    reply: &str,
    videos: Vec<Page>,
) -> (Result<MediaInfo, ExtractError>, PageServer) {
    let (base, videos) = api_with_videos(&[(POST, reply)], videos).await;
    let link = url(&format!("https://x.com/sample_creator/status/{POST}"));
    let found = allmedia_extractors::registry()
        .extract(&cx(&base), &link)
        .await;
    let info = found.map(|found| match found {
        Extraction::Media(info) => *info,
        other => panic!("expected media, got {other:?}"),
    });
    (info, videos)
}

#[tokio::test]
async fn the_qualities_inside_the_stream() {
    let (info, videos) = video_post(VIDEO, vec![playlist(master("one"))]).await;
    let info = info.expect("extract");
    // The sizes the files have are not listed twice.
    assert_eq!(
        ids(&info),
        [
            "hls-1080p-1402",
            "hls-audio-audio",
            "hls-audio-audio-2",
            "hls-audio-audio-3",
            "http-288",
            "http-832",
            "http-2176"
        ]
    );
    let best = &info.formats[0];
    assert_eq!(
        (best.kind, best.protocol),
        (FormatKind::VideoOnly, Protocol::Hls)
    );
    assert_eq!((best.width, best.height), (Some(1092), Some(1080)));
    // The picture alone: the stream states 1402 with the 128 of its sound.
    assert_eq!((best.fps, best.tbr_kbps), (Some(30.0), Some(1274)));
    assert_eq!(best.vcodec.as_deref(), Some("avc1.640028"));
    assert_eq!(best.ext, "mp4");
    assert!(best.url.as_str().ends_with("/pl/avc1/1092x1080/one.m3u8"));
    assert_eq!(best.note.as_deref(), Some("no sound"));
    // The site calls them all the same. Their links state the bitrates.
    let sounds = &info.formats[1..4];
    let sounds = sounds
        .iter()
        .map(|f| (f.note.as_deref(), f.tbr_kbps))
        .collect::<Vec<_>>();
    assert_eq!(
        sounds,
        [32, 64, 128].map(|kbps| (Some("Audio"), Some(kbps)))
    );
    // The files have their sound in them.
    assert!(info.formats[4..].iter().all(|f| f.note.is_none()));
    let sound = &info.formats[3];
    assert_eq!(
        (sound.kind, sound.protocol),
        (FormatKind::AudioOnly, Protocol::Hls)
    );
    assert_eq!(sound.acodec.as_deref(), Some("mp4a.40.2"));
    assert_eq!(sound.url.path(), "/pl/mp4a/128000/one.m3u8");
    assert_eq!(default_choice(&info), "hls-1080p-1402+hls-audio-audio-3");
    assert_eq!(videos.requests_to(PLAYLIST).len(), 1);

    // The links are new each time, the ids are not.
    let (again, _) = video_post(VIDEO, vec![playlist(master("two"))]).await;
    let again = again.expect("again");
    assert_eq!(ids(&again), ids(&info));
    assert_ne!(again.formats[0].url.path(), best.url.path());
}

/// With nothing above them in the stream, the files are the choice, although
/// the stream states a frame rate and they don't.
#[tokio::test]
async fn a_file_goes_before_a_stream_of_its_size() {
    let master = master("one");
    let (up_to_720p, _) = master.rsplit_once("#EXT-X-STREAM-INF").expect("four");
    let (info, _) = video_post(VIDEO, vec![playlist(up_to_720p)]).await;
    let info = info.expect("extract");
    assert_eq!(default_choice(&info), "http-2176");
    let is_video_stream = |f: &&Format| f.kind.has_video() && f.protocol != Protocol::Http;
    assert_eq!(info.formats.iter().find(is_video_stream), None);
}

/// One file without a size says nothing about the others, or the stream.
#[tokio::test]
async fn a_file_whose_link_does_not_tell_its_size() {
    let reply = VIDEO.replace("/avc1/272x270/", "/avc1/");
    assert_ne!(reply, VIDEO);
    let (info, videos) = video_post(&reply, vec![playlist(master("one"))]).await;
    let info = info.expect("extract");
    assert!(ids(&info).starts_with(&["hls-270p-192", "hls-1080p-1402"]));
    assert!(ids(&info).ends_with(&["http-288", "http-832", "http-2176"]));
    assert_eq!(default_choice(&info), "hls-1080p-1402+hls-audio-audio-3");
    // It is not the best file, so nothing of it is read to learn its frame.
    let log = videos.request_log.lock().expect("log");
    let of_files = log.iter().filter(|r| r.path.contains(".mp4"));
    assert!(of_files.map(|r| &r.method).all(|m| m == "HEAD"), "{log:?}");
}

#[tokio::test]
async fn a_stream_that_cannot_be_read() {
    let mut only_stream: serde_json::Value = serde_json::from_str(VIDEO).expect("json");
    let removed = keep_streams(&mut only_stream);
    assert!(removed > 0);
    let only_stream = only_stream.to_string();

    for case in &UNREADABLE {
        let name = case.name;
        let page = || vec![playlist(case.body).with_status(case.status)];
        let (info, _) = video_post(VIDEO, page()).await;
        let info = info.expect(name);
        assert_eq!(ids(&info), ["http-288", "http-832", "http-2176"], "{name}");
        assert_eq!(default_choice(&info), "http-2176", "{name}");

        let (error, _) = video_post(&only_stream, page()).await;
        let error = error.expect_err(name);
        assert!((case.is_reported)(&error), "{name}: {error:?}");
    }
}

/// Takes the files out of every list of variants. Returns how many.
fn keep_streams(value: &mut serde_json::Value) -> usize {
    let mut removed = 0;
    match value {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                match value.as_array_mut().filter(|_| key == "variants") {
                    Some(variants) => {
                        let before = variants.len();
                        variants.retain(|v| v["content_type"] != "video/mp4");
                        removed += before - variants.len();
                    }
                    None => removed += keep_streams(value),
                }
            }
        }
        serde_json::Value::Array(list) => {
            removed += list.iter_mut().map(keep_streams).sum::<usize>()
        }
        _ => {}
    }
    removed
}

/// Where [`VIDEO`] has its files, by their bitrate.
const FILES: [(&str, &str); 3] = [
    ("http-288", "272x270/Vd01011cccDDDD"),
    ("http-832", "364x360/Vd01012cccDDDD"),
    ("http-2176", "728x720/Vd01010cccDDDD"),
];

fn file_path(name: &str) -> String {
    format!("/amplify_video/1700000000000000101/vid/avc1/{name}.mp4?tag=14")
}

/// The sizes of the files, and what is shown of them: where the server doesn't
/// tell, the estimate.
fn sizes(info: &MediaInfo) -> Vec<(&str, Option<u64>, Option<u64>)> {
    let files = info.formats.iter().filter(|f| f.protocol == Protocol::Http);
    files
        .map(|f| (&*f.id, f.filesize, f.estimated_size(info.duration_ms)))
        .collect()
}

#[tokio::test]
async fn files_have_the_size_that_their_server_tells() {
    let file = |n: usize, len: usize| {
        let (_, name) = FILES[n];
        Page::new(&file_path(name), "video/mp4", vec![0; len])
    };
    let missing = Page::new(&file_path(FILES[1].1), "text/plain", "gone").with_status(404);
    let videos = serve_pages_logged(vec![file(0, 70_001), missing, file(2, 1_404_023)]).await;
    let reply = VIDEO.replace("https://video.twimg.com", &videos.base);
    let base = api(&[(POST, &reply)]).await;

    // The user's own headers for the post, and the cookies of every site.
    let link = url(&format!("https://x.com/sample_creator/status/{POST}"));
    let own = [("Cookie".to_owned(), "own=1".to_owned())];
    let cx = cx(&base)
        .with_link_headers(&url(&videos.base), &own)
        .with_hop_headers(HopHeaders::new(|_, _| {
            HeaderMap::from_iter([(COOKIE, HeaderValue::from_static("saved=1"))])
        }));
    let registry = allmedia_extractors::registry();
    let Extraction::Media(info) = registry.extract(&cx, &link).await.expect("post") else {
        panic!("expected media");
    };
    // 832 kbit/s for 15.488 s.
    let estimate = 832 * 15_488 / 8;
    assert_eq!(
        sizes(&info),
        [
            ("http-288", Some(70_001), Some(70_001)),
            ("http-832", None, Some(estimate)),
            ("http-2176", Some(1_404_023), Some(1_404_023)),
        ]
    );

    // Each is asked once, and nobody is told who asks.
    for (_, name) in FILES {
        let asked = videos.requests_to(&file_path(name));
        let [asked] = asked.as_slice() else {
            panic!("expected one request, got {asked:?}");
        };
        assert_eq!(asked.method, "HEAD");
        for name in ["Cookie", "Authorization", "x-guest-token", "Referer"] {
            assert_eq!(asked.header(name), None, "{name}");
        }
    }
}

/// What has a length and is not the file: a page in its place, one that says
/// it is empty, and one that comes packed.
#[tokio::test]
async fn a_length_that_is_not_that_of_the_file_does_not_count() {
    let page = |n: usize, kind: &str, body: &str| Page::new(&file_path(FILES[n].1), kind, body);
    let (info, _) = video_post(
        VIDEO,
        vec![
            page(0, "text/html; charset=utf-8", "<html>Sorry</html>"),
            page(1, "video/mp4", ""),
            page(2, "video/mp4", "packed").with_header("Content-Encoding", "gzip"),
        ],
    )
    .await;
    let info = info.expect("extract");
    assert!(
        sizes(&info)
            .iter()
            .all(|(_, real, shown)| real.is_none() && shown.is_some()),
        "{info:?}"
    );
}

/// The files of the servers that answer have their sizes, also when another
/// one keeps the app waiting until the time is up.
#[tokio::test]
async fn what_came_before_the_time_was_up_counts() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let silent_base = format!("http://{}", silent.local_addr().expect("address"));
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            open.push(silent.accept().await);
        }
    });
    let pages = [0, 2].map(|n| Page::new(&file_path(FILES[n].1), "video/mp4", vec![0; 1000 + n]));
    let silent_file = file_path(FILES[1].1);
    let reply = VIDEO.replace(
        &format!("https://video.twimg.com{silent_file}"),
        &format!("{silent_base}{silent_file}"),
    );
    assert_ne!(reply, VIDEO);
    // It would take half a minute if only the connection had a limit.
    let post = video_post(&reply, pages.into());
    let (info, _) = tokio::time::timeout(std::time::Duration::from_secs(25), post)
        .await
        .expect("the limit for all sizes");
    let info = info.expect("extract");
    let known: Vec<_> = sizes(&info).iter().map(|(_, real, _)| *real).collect();
    assert_eq!(known, [Some(1000), None, Some(1002)]);
}

/// Of a post with six videos the first four are asked, six files at a time.
/// The server answers only when six are waiting for it.
#[tokio::test]
async fn a_post_with_many_videos() {
    const ID: &str = "1700000000000000002";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("address"));
    // How many are waiting now, the most there were, and who was asked for.
    let seen = Arc::new(Mutex::new((0, 0, Vec::new())));
    let (six, log) = (Arc::new(Barrier::new(6)), seen.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (six, log) = (six.clone(), log.clone());
            tokio::spawn(async move {
                let mut head = vec![0; 4096];
                let read = socket.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..read]).into_owned();
                let mut answer = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n";
                if let Some(path) = head.strip_prefix("HEAD ") {
                    {
                        let (now, most, asked) = &mut *log.lock().expect("lock");
                        *now += 1;
                        *most = (*most).max(*now);
                        asked.push(path.split(' ').next().unwrap_or_default().to_owned());
                    }
                    six.wait().await;
                    log.lock().expect("lock").0 -= 1;
                    answer = "HTTP/1.1 200 OK\r\nContent-Length: 4321\r\n";
                }
                let answer = format!("{answer}Connection: close\r\n\r\n");
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });

    let mut post: serde_json::Value = serde_json::from_str(VIDEOS).expect("json");
    let media = &mut post["data"]["tweetResult"]["result"]["legacy"]["extended_entities"]["media"];
    let media = media.as_array_mut().expect("videos");
    let first = media[0].to_string();
    for n in 3..=6 {
        let next = first.replace("1700000000000000201", &format!("170000000000000020{n}"));
        media.push(serde_json::from_str(&next).expect("json"));
    }
    let post = post.to_string().replace("https://video.twimg.com", &base);
    let api = api(&[(ID, &post)]).await;
    let (cx, registry) = (cx(&api), allmedia_extractors::registry());
    let link = format!("https://x.com/sample_creator/status/{ID}");

    let Extraction::Playlist(list) = registry.extract(&cx, &url(&link)).await.expect("post") else {
        panic!("expected a list");
    };
    let known = list.entries.iter().map(|entry| match entry {
        PlaylistEntry::Media(info) => sizes(info).iter().filter(|s| s.1 == Some(4321)).count(),
        other => panic!("expected a video, got {other:?}"),
    });
    assert_eq!(known.collect::<Vec<_>>(), [3, 3, 3, 3, 0, 0]);
    let (_, most, asked) = std::mem::take(&mut *seen.lock().expect("lock"));
    assert_eq!((most, asked.len()), (6, 12), "{asked:?}");
}

/// Of the video that a link picks, all files are asked, wherever it stands.
#[tokio::test]
async fn the_chosen_video_has_its_sizes() {
    const ID: &str = "1700000000000000002";
    let videos = serve_pages_logged(vec![Page::new(
        "/ext_tw_video/1700000000000000202/pu/vid/720x1280/Vd02020cccDDDD.mp4?tag=14",
        "video/mp4",
        vec![0; 2345],
    )])
    .await;
    let reply = VIDEOS.replace("https://video.twimg.com", &videos.base);
    let base = api(&[(ID, &reply)]).await;
    let link = url(&format!("https://x.com/sample_creator/status/{ID}/video/2"));
    let found = allmedia_extractors::registry()
        .extract(&cx(&base), &link)
        .await;
    let Ok(Extraction::Media(info)) = found else {
        panic!("expected a video, got {found:?}");
    };
    let known: Vec<_> = sizes(&info).iter().map(|(_, real, _)| *real).collect();
    assert_eq!(known, [None, None, Some(2345)]);
    let log = videos.request_log.lock().expect("log");
    assert!(log.iter().all(|r| !r.path.contains("0000201")), "{log:?}");
}
