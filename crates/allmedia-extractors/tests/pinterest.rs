//! The Pinterest extractor end to end, against a local server.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Preset, Url,
    types::{FormatKind, LeftOutReason, MediaInfo, Playlist, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};
use tokio::{net::TcpListener, time::timeout};

mod common;
use common::{UNREADABLE, choice, default_choice, ids, no_retries};

/// A pin whose file is known to be 720 by 1280.
const SCALED: &str = include_str!("fixtures/pinterest-video-scaled.json");
const SCALED_PLAYLIST: &str = "/videos/iht/hls/aa/00/02/aa0002.m3u8";
/// A pin whose file may have any size.
const VIDEO: &str = include_str!("fixtures/pinterest-video.json");
const VIDEO_FILE: &str = "/videos/mc/720p/aa/00/01/aa0001.mp4";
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
    site_on(&no_retries(), pins, videos).await
}

/// [`site`], as asked on this network.
async fn site_on(
    net: &NetConfig,
    pins: &[(&str, &str)],
    videos: Vec<Page>,
) -> (ExtractCx, PageServer, PageServer) {
    let videos = serve_pages_logged(videos).await;
    let pins = pins
        .iter()
        .map(|(id, reply)| pin(id, reply.replace("https://v1.pinimg.com", &videos.base)));
    let site = serve_pages_logged(pins.collect()).await;
    let mut patches = PatchSet::new();
    patches.set("pinterest", "api_base", site.base.clone().into());
    patches.set("pinterest", "field_set", "test_fields".into());
    let net = Net::new(net).expect("net");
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
    video_pin_with(reply, vec![page]).await
}

async fn video_pin_with(
    reply: &str,
    pages: Vec<Page>,
) -> (Result<MediaInfo, ExtractError>, PageServer) {
    let (cx, _, videos) = site(&[("1", reply)], pages).await;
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

/// The start of an MP4 file whose picture has this size.
fn mp4_head(width: u32, height: u32) -> Vec<u8> {
    let boxed = |kind: &[u8], body: &[u8]| {
        let size = u32::try_from(body.len() + 8).expect("size");
        [&size.to_be_bytes(), kind, body].concat()
    };
    let one = 1_u32 << 16;
    // Not turned.
    let turn = [one, 0, 0, 0, one, 0, 0, 0, 1 << 30];
    let mut track = vec![0; 40];
    for number in turn.into_iter().chain([width << 16, height << 16]) {
        track.extend(number.to_be_bytes());
    }
    let index = boxed(b"trak", &boxed(b"tkhd", &track));
    [boxed(b"ftyp", b"isom\0\0\x02\0"), boxed(b"moov", &index)].concat()
}

/// Such a file is mostly the best there is, sometimes 1080 by 1920 where the
/// stream ends at 720 by 1280, and sometimes tiny. Its own index says which.
#[tokio::test]
async fn a_file_whose_size_the_site_does_not_tell() {
    let pages = |file: Option<(u32, u32)>| {
        let file = file.map(|(w, h)| Page::new(VIDEO_FILE, "video/mp4", mp4_head(w, h)));
        let stream = playlist(VIDEO_PLAYLIST, master("one"));
        std::iter::once(stream).chain(file).collect::<Vec<_>>()
    };
    let stream = "hls-720p-1553+hls-audio-eng";
    for (size, takes_720p, want) in [
        (Some((1080, 1920)), false, "v_720p"),
        (Some((720, 1280)), true, "v_720p"),
        (Some((120, 227)), false, stream),
        // A file that is not there tells nothing, and stands for nothing.
        (None, false, stream),
    ] {
        let (info, videos) = video_pin_with(VIDEO, pages(size)).await;
        let info = info.expect("extract");
        let mut all = vec!["hls-234p-388", "hls-540p-970", "hls-720p-1553"];
        all.truncate(if takes_720p { 2 } else { 3 });
        all.extend(["hls-audio-eng", "v_720p"]);
        assert_eq!(ids(&info), all, "{size:?}");
        assert_eq!(default_choice(&info), want, "{size:?}");
        let file = info.formats.last().expect("file");
        assert_eq!(file.width.zip(file.height), size);
        // Someone who wants less gets less.
        let small = Preset::MaxHeight(360).selector();
        assert_eq!(choice(&info, &small), "hls-234p-388+hls-audio-eng");
        // One small part of the file is enough.
        let asked = videos.requests_to(VIDEO_FILE);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].header("range"), Some("bytes=0-65535"));
    }
}

/// The size is a detail. A server that is slow to tell it doesn't hold up the
/// post, although the app asks four times for what it needs and waits as long
/// as a server says.
#[tokio::test]
async fn a_file_that_takes_its_time() {
    let silent = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let silent_base = format!("http://{}", silent.local_addr().expect("address"));
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            open.push(socket);
        }
    });

    let link = "https://www.pinterest.com/pin/1/";
    let file = format!("https://v1.pinimg.com{VIDEO_FILE}");
    let on_silent = VIDEO.replace(&file, &format!("{silent_base}{VIDEO_FILE}"));
    assert_ne!(on_silent, VIDEO);
    for (pin, of_busy, of_silent) in [(VIDEO, 1, 0), (&on_silent, 0, 1)] {
        let busy = Page::new(VIDEO_FILE, "video/mp4", "")
            .with_status(429)
            .with_header("Retry-After", "20");
        let videos = vec![playlist(VIDEO_PLAYLIST, master("one")), busy];
        let (cx, _, videos) = site_on(&NetConfig::default(), &[("1", pin)], videos).await;
        // Four times the wait that the server asks for, or that a silent one
        // is given, would be longer.
        let found = timeout(Duration::from_secs(60), extract(&cx, link)).await;
        let Ok(Ok(Extraction::Media(info))) = found else {
            panic!("expected media, got {found:?}");
        };
        let all = ["hls-234p-388", "hls-540p-970", "hls-720p-1553"];
        assert_eq!(ids(&info)[..3], all);
        assert_eq!(ids(&info)[3..], ["hls-audio-eng", "v_720p"]);
        assert_eq!(videos.requests_to(VIDEO_FILE).len(), of_busy);
        assert_eq!(asked.load(Ordering::SeqCst), of_silent);
    }
}

/// The lesser files of a pin have no size, but the best one does.
#[tokio::test]
async fn files_of_known_and_unknown_size() {
    let mut pin: serde_json::Value = serde_json::from_str(SCALED).expect("json");
    let list = &mut pin["resource_response"]["data"]["videos"]["video_list"];
    for n in 3..=6 {
        let mut file = list["V_720P"].clone();
        let t = n - 2;
        let link = format!("https://v1.pinimg.com/videos/iht/expMp4/aa/00/02/aa0002_t{t}.mp4");
        file["url"] = link.into();
        list[format!("V_EXP{n}")] = file;
    }
    let stream = playlist(SCALED_PLAYLIST, master("one"));
    let (info, videos) = video_pin(&pin.to_string(), stream).await;
    let info = info.expect("extract");
    assert_eq!(
        ids(&info),
        [
            "hls-234p-388",
            "hls-540p-970",
            "hls-audio-eng",
            "v_exp3",
            "v_exp4",
            "v_exp5",
            "v_exp6",
            "v_720p"
        ]
    );
    assert_eq!(default_choice(&info), "v_720p");
    // No file has to be asked.
    let log = videos.request_log.lock().expect("log");
    assert!(log.iter().all(|r| !r.path.ends_with(".mp4")), "{log:?}");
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
    let read = async |page: Page| {
        let (cx, _, _) = site(&[("1", CAROUSEL)], vec![page]).await;
        extract(&cx, link).await.map(|found| match found {
            Extraction::Playlist(list) => (list.title.expect("title"), list.entries),
            other => panic!("expected a playlist, got {other:?}"),
        })
    };
    let all = read(playlist(CAROUSEL_PLAYLIST, master("one"))).await;
    let (title, all) = all.expect("both");
    assert_eq!(title, "Paper boat");
    assert_eq!(all.len(), 2);
    let PlaylistEntry::Media(video) = &all[0] else {
        panic!("expected a video, got {:?}", all[0]);
    };
    assert_eq!(default_choice(video), "hls-720p-1553+hls-audio-eng");

    // Without its only stream there is no video, but still the picture. The
    // title says what is missing.
    let case = |name: &str| {
        let case = UNREADABLE.iter().find(|case| case.name == name);
        let case = case.expect("case");
        playlist(CAROUSEL_PLAYLIST, case.body).with_status(case.status)
    };
    let broken = || playlist(CAROUSEL_PLAYLIST, "").with_status(503);
    let closed = "Paper boat (without 1 video that doesn't open)";
    for (page, want) in [
        (case("protected"), "Paper boat (without 1 protected video)"),
        (case("refused"), closed),
        (broken(), closed),
    ] {
        let (title, rest) = read(page).await.expect("the picture");
        assert_eq!(title, want);
        assert!(matches!(rest.as_slice(), [PlaylistEntry::Url { .. }]));
    }
    // Asked to wait, we do. All of it is there later.
    let error = read(case("too many requests")).await.expect_err("busy");
    assert!(matches!(error, ExtractError::RateLimited), "{error:?}");
}

/// A carousel of streams, each on a path of its own.
fn streams(numbers: &[u32]) -> String {
    let mut pin: serde_json::Value = serde_json::from_str(CAROUSEL).expect("json");
    let slots = &mut pin["resource_response"]["data"]["carousel_data"]["carousel_slots"];
    let example = slots[0].to_string();
    let slot = |n: &u32| {
        let slot = example.replace(CAROUSEL_PLAYLIST, &stream(*n));
        serde_json::from_str::<serde_json::Value>(&slot).expect("json")
    };
    *slots = numbers.iter().map(slot).collect();
    pin.to_string()
}

fn stream(n: u32) -> String {
    format!("/videos/mc/hls/ff/00/{n}/ff00{n}.m3u8")
}

#[tokio::test]
async fn one_broken_video_does_not_fail_the_others() {
    let pin = streams(&[11, 12, 13, 14]);
    let master = master("one");
    let fine = (200, master.as_str());
    let protected = UNREADABLE.iter().find(|case| case.name == "protected");
    let protected = protected.map(|case| (200, case.body)).expect("case");
    let read = async |answers: [(u16, &str); 4]| {
        let pages = (11..).zip(answers);
        let pages = pages.map(|(n, (status, body))| playlist(&stream(n), body).with_status(status));
        let (cx, _, videos) = site(&[("1", &pin)], pages.collect()).await;
        let found = extract(&cx, "https://www.pinterest.com/pin/1/").await;
        let list = found.map(|found| match found {
            Extraction::Playlist(list) => list,
            other => panic!("expected a playlist, got {other:?}"),
        });
        (list, videos)
    };
    let known = |list: &Playlist| -> Vec<String> {
        let videos = list.entries.iter().map(|entry| match entry {
            PlaylistEntry::Media(info) => {
                assert_eq!(default_choice(info), "hls-720p-1553+hls-audio-eng");
                info.id.clone()
            }
            other => panic!("expected a video, got {other:?}"),
        });
        videos.collect()
    };

    let (all, _) = read([fine; 4]).await;
    let all = all.expect("four");
    let ids = known(&all);
    assert_eq!(ids.len(), 4);
    assert_eq!(all.title.as_deref(), Some("Paper boat"));
    let (rest, _) = read([fine, (500, ""), fine, fine]).await;
    let rest = rest.expect("three");
    assert_eq!(known(&rest), [&ids[..1], &ids[2..]].concat());
    let title = "Paper boat (without 1 video that doesn't open)";
    assert_eq!(rest.title.as_deref(), Some(title));

    // With none left, the reason that may be gone later is told.
    let (none, _) = read([protected, (403, ""), (500, ""), (502, "")]).await;
    assert_eq!(none.expect_err("none").http_status(), Some(500));
    // Told to slow down, we ask for no more.
    let (none, videos) = read([fine, (429, ""), fine, fine]).await;
    assert!(matches!(none, Err(ExtractError::RateLimited)), "{none:?}");
    let asked = |n: u32| videos.requests_to(&stream(n)).len();
    assert_eq!([11, 12, 13, 14].map(asked), [1, 1, 0, 0]);
}

/// Five videos and a picture, and nothing behind the videos: as patient as the
/// app is with one request, this must not add up.
#[tokio::test]
async fn a_carousel_whose_server_is_down() {
    let numbers = [21, 22, 23, 24, 25];
    let mut pin: serde_json::Value = serde_json::from_str(&streams(&numbers)).expect("json");
    let example: serde_json::Value = serde_json::from_str(CAROUSEL).expect("json");
    let slots = |pin: &serde_json::Value| {
        pin["resource_response"]["data"]["carousel_data"]["carousel_slots"].clone()
    };
    let mut all = slots(&pin).as_array().expect("slots").clone();
    all.push(slots(&example)[1].clone());
    pin["resource_response"]["data"]["carousel_data"]["carousel_slots"] = all.into();

    let pages = numbers.map(|n| playlist(&stream(n), "").with_status(503));
    let net = NetConfig {
        retry: RetryPolicy {
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let (cx, _, videos) = site_on(&net, &[("1", &pin.to_string())], pages.into()).await;
    let found = extract(&cx, "https://www.pinterest.com/pin/1/").await;
    let Ok(Extraction::Playlist(list)) = found else {
        panic!("expected a playlist, got {found:?}");
    };
    let asked = numbers.map(|n| videos.requests_to(&stream(n)).len());
    assert_eq!(asked, [4, 1, 0, 0, 0]);
    assert_eq!(videos.request_log.lock().expect("log").len(), 5);

    assert!(matches!(
        list.entries.as_slice(),
        [PlaylistEntry::Url { .. }]
    ));
    let places: Vec<_> = list.left_out.iter().map(|item| item.index).collect();
    assert_eq!(places, [0, 1, 2, 3, 4]);
    for item in &list.left_out {
        assert_eq!(item.reason, LeftOutReason::ServerError);
        assert!(item.message.contains("503"), "{}", item.message);
        assert_eq!(list.why_left_out(&item.id), Some(item));
    }
}

#[tokio::test]
async fn pages_of_many_pins_are_named_without_a_request() {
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
        // They have a video, for their looks.
        (
            "https://www.pinterest.com/ideas/",
            "Pinterest ideas pages aren't supported yet",
        ),
        (
            "https://www.pinterest.com/ideas/art/961238559656/",
            "Pinterest ideas pages aren't supported yet",
        ),
    ] {
        let error = extract(&cx, link).await.expect_err(link);
        assert_eq!(error.to_string(), want, "{link}");
    }
    assert!(site.request_log.lock().expect("log").is_empty());
}
