//! Protected streams through the generic extractor, against a local server.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Extractor, Generic, Url,
    types::{LeftOut, LeftOutReason, MediaInfo, Playlist, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};

const HLS: &str = "application/vnd.apple.mpegurl";
const DASH: &str = "application/dash+xml";
const FAIRPLAY: &str = r#"METHOD=SAMPLE-AES,URI="skd://keys.test/1",KEYFORMAT="com.apple.streamingkeydelivery",KEYFORMATVERSIONS="1""#;
const WIDEVINE: &str = r#"METHOD=SAMPLE-AES-CTR,URI="data:text/plain;base64,AAAA",KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed""#;
const PLAYREADY: &str =
    r#"METHOD=SAMPLE-AES,URI="data:text/plain;base64,AAAA",KEYFORMAT="com.microsoft.playready""#;
const AES: &str = r#"METHOD=AES-128,URI="/key.bin""#;

const WIDEVINE_DASH: &str = r#"<ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc"/><ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;

fn cx() -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net"))
}

fn playlist(key: &str) -> String {
    format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-KEY:{key}\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n"
    )
}

fn master(session_key: &str) -> String {
    format!(
        "#EXTM3U\n{session_key}#EXT-X-STREAM-INF:BANDWIDTH=1\nlow/index.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2\nhigh/index.m3u8\n"
    )
}

fn mpd(protection: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><MPD><Period><AdaptationSet mimeType=\"video/mp4\">{protection}\
         <Representation id=\"1\"><BaseURL>1.mp4</BaseURL></Representation>\
         </AdaptationSet></Period></MPD>"
    )
}

/// `/watch` holding `markup`, and the other pages.
async fn site(markup: &str, others: Vec<Page>) -> PageServer {
    let mut pages = vec![Page::new("/watch", "text/html", markup)];
    pages.extend(others);
    serve_pages_logged(pages).await
}

async fn extract(
    cx: &ExtractCx,
    server: &PageServer,
    path: &str,
) -> Result<MediaInfo, ExtractError> {
    let url = Url::parse(&format!("{}{path}", server.base)).expect("url");
    match Generic.extract(cx, &url).await? {
        Extraction::Media(info) => Ok(*info),
        other => panic!("expected media, got {other:?}"),
    }
}

fn paths(server: &PageServer) -> Vec<String> {
    let log = server.request_log.lock().expect("log");
    log.iter().map(|r| r.path.clone()).collect()
}

#[tokio::test]
async fn playlists_on_a_page() {
    for key in [FAIRPLAY, WIDEVINE, PLAYREADY] {
        let list = Page::new("/v/index.m3u8", HLS, playlist(key));
        let server = site(r#"<video src="/v/index.m3u8">"#, vec![list]).await;
        let got = extract(&cx(), &server, "/watch").await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{key}: {got:?}");
        assert_eq!(paths(&server), ["/watch", "/v/index.m3u8"]);
        // Asked for as the stream itself would be.
        let asked = &server.requests_to("/v/index.m3u8")[0];
        let page = format!("{}/watch", server.base);
        assert_eq!(asked.header("referer"), Some(page.as_str()));
    }

    let list = Page::new("/v/index.m3u8", HLS, playlist(AES));
    let server = site(r#"<video src="/v/index.m3u8">"#, vec![list]).await;
    let info = extract(&cx(), &server, "/watch").await.expect("clear");
    assert_eq!(info.formats.len(), 1);
    assert_eq!(info.formats[0].protocol, Protocol::Hls);
    assert_eq!(info.formats[0].id, "html-0");
    // The key is the player's business, not ours.
    assert_eq!(paths(&server), ["/watch", "/v/index.m3u8"]);
}

#[tokio::test]
async fn master_playlists() {
    let page = r#"<video src="/master.m3u8">"#;
    let session = format!("#EXT-X-SESSION-KEY:{WIDEVINE}\n");
    for (session, variant, protected, requests) in [
        ("", FAIRPLAY, true, 2),
        (session.as_str(), FAIRPLAY, true, 1),
        ("", AES, false, 2),
    ] {
        let server = site(
            page,
            vec![
                Page::new("/master.m3u8", HLS, master(session)),
                Page::new("/low/index.m3u8", HLS, playlist(variant)),
                Page::new("/high/index.m3u8", HLS, playlist(variant)),
            ],
        )
        .await;
        let got = extract(&cx(), &server, "/watch").await;
        let is_drm = matches!(got, Err(ExtractError::Drm));
        assert_eq!(is_drm, protected, "{got:?}");
        assert_eq!(is_drm, got.is_err(), "{got:?}");
        let want = ["/watch", "/master.m3u8", "/low/index.m3u8"];
        assert_eq!(paths(&server), want[..=requests]);
    }
}

#[tokio::test]
async fn dash_manifests_on_a_page() {
    let page = r#"<source src="/v.mpd" type="application/dash+xml">"#;
    let server = site(page, vec![Page::new("/v.mpd", DASH, mpd(WIDEVINE_DASH))]).await;
    let got = extract(&cx(), &server, "/watch").await;
    assert!(matches!(got, Err(ExtractError::Drm)), "{got:?}");

    let server = site(page, vec![Page::new("/v.mpd", DASH, mpd(""))]).await;
    let info = extract(&cx(), &server, "/watch").await.expect("clear");
    assert_eq!(info.formats.len(), 1);
    assert_eq!(info.formats[0].protocol, Protocol::Dash);

    // Clear media beside a protected stream.
    let both = format!(r#"{page}<video src="/clip.mp4">"#);
    let server = site(&both, vec![Page::new("/v.mpd", DASH, mpd(WIDEVINE_DASH))]).await;
    let info = extract(&cx(), &server, "/watch").await.expect("mp4");
    let urls: Vec<_> = info.formats.iter().map(|f| f.url.path()).collect();
    assert_eq!(urls, ["/clip.mp4"]);
}

#[tokio::test]
async fn a_protected_picture_with_clear_sound() {
    let set = |mime: &str, id: &str, protection: &str| {
        format!(
            "<AdaptationSet mimeType=\"{mime}\">{protection}<Representation id=\"{id}\" \
             bandwidth=\"1000\"><BaseURL>{id}</BaseURL></Representation></AdaptationSet>"
        )
    };
    let mpd = |sets: &[String]| format!("<MPD><Period>{}</Period></MPD>", sets.concat());
    let hd = set("video/mp4", "hd", WIDEVINE_DASH);
    let (sd, sound) = (set("video/mp4", "sd", ""), set("audio/mp4", "a", ""));
    let server = site(
        r#"<title>Film</title><video src="/dark.mpd"></video>"#,
        vec![
            Page::new("/dark.mpd", DASH, mpd(&[hd.clone(), sound.clone()])),
            Page::new("/partly.mpd", DASH, mpd(&[hd, sd, sound])),
        ],
    )
    .await;
    for path in ["/watch", "/dark.mpd"] {
        let got = extract(&cx(), &server, path).await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{path}: {got:?}");
    }
    let info = extract(&cx(), &server, "/partly.mpd").await.expect("sd");
    let ids: Vec<_> = info.formats.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["dash-sd", "dash-a"]);
}

#[tokio::test]
async fn links_straight_to_a_manifest() {
    for (mime, body, protected) in [
        (HLS, playlist(FAIRPLAY), true),
        (HLS, playlist(AES), false),
        // Types a careless server gives.
        ("text/html", playlist(FAIRPLAY), true),
        ("text/html", playlist(AES), false),
        ("application/octet-stream", playlist(FAIRPLAY), true),
    ] {
        let server = site("", vec![Page::new("/v.m3u8", mime, body)]).await;
        let got = extract(&cx(), &server, "/v.m3u8").await;
        match got {
            Err(ExtractError::Drm) => assert!(protected, "{mime}"),
            Ok(info) => {
                assert!(!protected, "{mime}");
                assert_eq!(info.formats[0].protocol, Protocol::Hls);
            }
            other => panic!("{mime}: {other:?}"),
        }
        assert_eq!(paths(&server), ["/v.m3u8"], "read from the one reply");
    }

    let server = site(
        "",
        vec![
            Page::new("/master", HLS, master("")),
            Page::new("/low/index.m3u8", HLS, playlist(PLAYREADY)),
            Page::new("/v.mpd", "application/xml", mpd(WIDEVINE_DASH)),
            Page::new("/clear.mpd", DASH, mpd("")),
        ],
    )
    .await;
    for path in ["/master", "/v.mpd"] {
        let got = extract(&cx(), &server, path).await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{path}: {got:?}");
    }
    let info = extract(&cx(), &server, "/clear.mpd").await.expect("clear");
    assert_eq!(info.formats[0].protocol, Protocol::Dash);
}

#[tokio::test]
async fn only_a_network_fault_leaves_a_stream_as_it_was_found() {
    let page = r#"<video src="/down.m3u8"><source src="/junk.m3u8"><source src="/junk.mpd">
                  <source src="/broken.mpd"><source src="/master.m3u8"></video>"#;
    let junk = || {
        vec![
            Page::new("/junk.m3u8", HLS, "sorry"),
            Page::new("/junk.mpd", DASH, vec![0xff, 0xfe, b'<', b'M']),
            Page::new("/broken.mpd", DASH, "<MPD/>"),
        ]
    };
    let mut pages = junk();
    pages.push(Page::new("/down.m3u8", HLS, "").with_status(503));
    pages.push(Page::new("/master.m3u8", HLS, master(""))); // its variants are gone
    let server = site(page, pages).await;
    let info = extract(&cx(), &server, "/watch").await.expect("offered");
    let paths: Vec<_> = info.formats.iter().map(|f| f.url.path()).collect();
    assert_eq!(paths, ["/high/index.m3u8", "/low/index.m3u8", "/down.m3u8"]);
    assert_eq!(info.formats[2].id, "html-0", "the one the page names first");

    // Links straight to what only claims to be a manifest.
    let server = site(
        r#"<video src="/junk.m3u8"></video><video src="/junk.mpd"></video>"#,
        junk(),
    )
    .await;
    for path in ["/watch", "/junk.m3u8", "/junk.mpd"] {
        let got = extract(&cx(), &server, path).await;
        let Err(ExtractError::NoMedia(url)) = &got else {
            panic!("{path}: {got:?}");
        };
        assert_eq!(url.path(), path);
    }
    let got = extract(&cx(), &server, "/broken.mpd").await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
}

#[tokio::test]
async fn reading_stops_at_the_page_limit() {
    const LIMIT: usize = 4096;
    let padded = |padding: usize| mpd(&format!("<!--{}-->{WIDEVINE_DASH}", "x".repeat(padding)));
    let page = r#"<video src="/v.mpd">"#;
    for (padding, protected) in [(LIMIT / 2, true), (LIMIT, false)] {
        let server = site(page, vec![Page::new("/v.mpd", DASH, padded(padding))]).await;
        let got = extract(&cx().with_page_limit(LIMIT), &server, "/watch").await;
        assert_eq!(matches!(got, Err(ExtractError::Drm)), protected, "{got:?}");
    }
}

#[tokio::test]
async fn a_page_cannot_ask_for_endless_requests() {
    let sources: String = (0..100)
        .map(|n| format!(r#"<source src="/{n}.m3u8">"#))
        .collect();
    let server = site(&format!("<video>{sources}</video>"), vec![]).await;
    let info = extract(&cx(), &server, "/watch").await.expect("offered");
    assert_eq!(
        info.formats.len(),
        16,
        "what was not checked is not offered"
    );
    assert_eq!(paths(&server).len(), 17);

    // The limit is for the page, not for each of its videos.
    let players = sources.replace("source", "video");
    let server = site(&players, vec![]).await;
    let list = videos(whole(&server).await);
    assert_eq!(list.len(), 16);
    assert_eq!(paths(&server).len(), 17);
}

/// What is on `/watch`, which has more than one video.
async fn whole(server: &PageServer) -> Playlist {
    let url = Url::parse(&format!("{}/watch", server.base)).expect("url");
    match Generic.extract(&cx(), &url).await {
        Ok(Extraction::Playlist(list)) => list,
        other => panic!("expected a playlist, got {other:?}"),
    }
}

/// The videos of `/watch`.
fn videos(list: Playlist) -> Vec<MediaInfo> {
    let media = |entry| match entry {
        PlaylistEntry::Media(info) => *info,
        PlaylistEntry::Url { url, .. } => panic!("expected media, got {url}"),
    };
    list.entries.into_iter().map(media).collect()
}

#[tokio::test]
async fn protected_videos_among_others() {
    let pages = || {
        vec![
            Page::new("/film.m3u8", HLS, playlist(FAIRPLAY)),
            Page::new("/film.mpd", DASH, mpd(WIDEVINE_DASH)),
            Page::new("/trailer.m3u8", HLS, playlist(AES)),
            Page::new("/junk.m3u8", HLS, "sorry"),
        ]
    };
    let film = r#"<title>Film</title>
        <video title="The film"><source src="/film.m3u8"><source src="/film.mpd"></video>"#;

    // One protected, one free: the free one, under its own name, and not a
    // list of one. It says what is missing.
    let trailer = r#"<video title="Trailer" src="/trailer.m3u8"></video>"#;
    let server = site(&format!("{film}{trailer}"), pages()).await;
    let info = extract(&cx(), &server, "/watch").await.expect("free");
    assert_eq!(info.title, "Trailer");
    let urls: Vec<_> = info.formats.iter().map(|f| f.url.path()).collect();
    assert_eq!(urls, ["/trailer.m3u8"]);
    let referer = info.http_headers.get("Referer").map(String::as_str);
    assert_eq!(referer, Some(format!("{}/watch", server.base).as_str()));
    let words = ExtractError::Drm.to_string();
    let film_is_gone = LeftOut::new("/film.m3u8", 0, LeftOutReason::Protected, words);
    assert_eq!(info.left_out, [film_is_gone]);
    // What is no video isn't missing.
    let junk = "<video src=/junk.m3u8></video>";
    let server = site(&format!("{junk}{trailer}"), pages()).await;
    let info = extract(&cx(), &server, "/watch").await.expect("free");
    assert_eq!((&*info.title, &*info.left_out), ("Trailer", &[][..]));

    // Those that stay keep their numbers.
    let server = site(
        &format!("<video src=/junk.m3u8></video>{trailer}{film}<video src=/a.mp4></video>"),
        pages(),
    )
    .await;
    let list = whole(&server).await;
    // The film is said to be missing, and what is no video isn't.
    let [film] = list.left_out.as_slice() else {
        panic!("{:?}", list.left_out);
    };
    assert_eq!((film.id.as_str(), film.index), ("/film.m3u8", 1));
    assert_eq!(film.reason, LeftOutReason::Protected);
    assert_eq!(film.message, ExtractError::Drm.to_string());
    let list = videos(list);
    let names: Vec<_> = list
        .iter()
        .map(|m| (m.id.as_str(), m.title.as_str()))
        .collect();
    assert_eq!(
        names,
        [("/trailer.m3u8", "Trailer"), ("/a.mp4", "Film (4)")]
    );

    // Nothing but protected ones, and one that is no video at all.
    let dash = r#"<video src="/film.mpd"></video><video src="/film.m3u8"></video>"#;
    for markup in [
        dash.to_owned(),
        format!(r#"<video src="/junk.m3u8"></video>{dash}"#),
        format!(r#"{dash}<video src="/junk.m3u8"></video>"#),
    ] {
        let server = site(&markup, pages()).await;
        let got = extract(&cx(), &server, "/watch").await;
        assert!(matches!(got, Err(ExtractError::Drm)), "{markup}: {got:?}");
    }
}
