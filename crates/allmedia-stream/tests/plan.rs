//! `plan` against a local server: what is behind a playlist link.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_stream::{Limits, PackedAudio, Plan, Resolution, StreamError, StreamRequest, plan};
use support::{Reply, Server, playlist};

const MASTER: &str = r#"#EXTM3U
#EXT-X-VERSION:4
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="English",LANGUAGE="en",DEFAULT=YES,CHANNELS="2",URI="audio/en/index.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",LANGUAGE="en",URI="subs/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=2800000,AVERAGE-BANDWIDTH=2400000,RESOLUTION=1280x720,FRAME-RATE=50,CODECS="avc1.64001f,mp4a.40.2",AUDIO="aac"
720p/index.m3u8?sig=a%2Fb
#EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aac"
/abs/360p/index.m3u8
"#;

const MEDIA: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg-0.ts\n#EXT-X-ENDLIST\n";

#[tokio::test]
async fn a_master_playlist_is_planned_into_variants_and_audio_with_absolute_links() {
    let server = Server::start(|request| match request.path() {
        "/show/master.m3u8" => playlist(MASTER),
        _ => Reply::status(404),
    })
    .await;
    let request = StreamRequest::new(server.url("/show/master.m3u8"));

    let planned = plan(&support::net(), &request, &Limits::default())
        .await
        .unwrap();
    let Plan::Master(master) = planned else {
        panic!("expected a master playlist, got {planned:?}");
    };

    assert_eq!(master.url, server.url("/show/master.m3u8"));
    assert_eq!(master.variants.len(), 2);

    let high = &master.variants[0];
    assert_eq!(high.url, server.url("/show/720p/index.m3u8?sig=a%2Fb"));
    assert_eq!(high.bandwidth, Some(2_800_000));
    assert_eq!(high.average_bandwidth, Some(2_400_000));
    assert_eq!(
        high.resolution,
        Some(Resolution {
            width: 1280,
            height: 720
        })
    );
    assert_eq!(high.frame_rate, Some(50.0));
    assert_eq!(high.codecs, ["avc1.64001f", "mp4a.40.2"]);
    assert_eq!(high.audio_group.as_deref(), Some("aac"));

    let low = &master.variants[1];
    assert_eq!(low.url, server.url("/abs/360p/index.m3u8"));
    assert_eq!(low.bandwidth, Some(900_000));
    assert_eq!(low.average_bandwidth, None);
    assert_eq!(
        low.resolution,
        Some(Resolution {
            width: 640,
            height: 360
        })
    );
    assert_eq!(low.codecs, ["avc1.4d401e", "mp4a.40.2"]);

    // The subtitle track is not an audio track.
    assert_eq!(master.audio.len(), 1);
    let audio = &master.audio[0];
    assert_eq!(audio.group, "aac");
    assert_eq!(
        audio.url.as_ref(),
        Some(&server.url("/show/audio/en/index.m3u8"))
    );
    assert_eq!(audio.language.as_deref(), Some("en"));
    assert_eq!(audio.name.as_deref(), Some("English"));
    assert!(audio.default);
    assert_eq!(audio.channels, Some(2));

    // One request: a plan reads the playlist it is given and nothing else.
    assert_eq!(server.targets(), ["/show/master.m3u8"]);
}

#[tokio::test]
async fn links_are_resolved_against_the_address_after_redirects() {
    let server = Server::start(|request| match request.path() {
        "/old/master.m3u8" => Reply::redirect("/new/place/master.m3u8"),
        "/new/place/master.m3u8" => playlist(MASTER),
        _ => Reply::status(404),
    })
    .await;
    let request = StreamRequest::new(server.url("/old/master.m3u8"));

    let planned = plan(&support::net(), &request, &Limits::default())
        .await
        .unwrap();
    let Plan::Master(master) = planned else {
        panic!("expected a master playlist, got {planned:?}");
    };
    assert_eq!(master.url, server.url("/new/place/master.m3u8"));
    assert_eq!(
        master.variants[0].url,
        server.url("/new/place/720p/index.m3u8?sig=a%2Fb")
    );
    assert_eq!(
        master.audio[0].url.as_ref(),
        Some(&server.url("/new/place/audio/en/index.m3u8"))
    );
}

#[tokio::test]
async fn a_media_playlist_is_planned_as_one() {
    let server = Server::start(|request| match request.path() {
        "/old.m3u8" => Reply::redirect("/v/index.m3u8"),
        "/v/index.m3u8" => playlist(MEDIA),
        "/v/mp4.m3u8" => {
            playlist(&MEDIA.replacen("#EXTINF", "#EXT-X-MAP:URI=\"i.mp4\"\n#EXTINF", 1))
        }
        "/v/live.m3u8" => playlist(&MEDIA.replace("#EXT-X-ENDLIST", "")),
        "/v/aac.m3u8" => playlist(&MEDIA.replace("seg-0.ts", "a.b/seg-0.AAC?of=x.ts")),
        "/v/mp3.m3u8" => playlist(&MEDIA.replace("seg-0.ts", "0.mp3")),
        "/v/bare.m3u8" => playlist(&MEDIA.replace("seg-0.ts", "a.mp3/0?of=x.aac")),
        _ => Reply::status(404),
    })
    .await;

    for (asked, found, has_init) in [
        ("/v/index.m3u8", "/v/index.m3u8", false),
        ("/old.m3u8", "/v/index.m3u8", false),
        ("/v/mp4.m3u8", "/v/mp4.m3u8", true),
        ("/v/live.m3u8", "/v/live.m3u8", false),
        ("/v/aac.m3u8", "/v/aac.m3u8", false),
        ("/v/mp3.m3u8", "/v/mp3.m3u8", false),
        ("/v/bare.m3u8", "/v/bare.m3u8", false),
    ] {
        let request = StreamRequest::new(server.url(asked));
        let planned = plan(&support::net(), &request, &Limits::default())
            .await
            .unwrap();
        let Plan::Media(media) = planned else {
            panic!("expected a media playlist, got {planned:?}");
        };
        assert_eq!(media.url, server.url(found));
        assert_eq!(media.has_init, has_init, "{asked}");
        assert_eq!(media.is_live, asked == "/v/live.m3u8", "{asked}");
        let sound = match asked {
            "/v/aac.m3u8" => Some(PackedAudio::Aac),
            "/v/mp3.m3u8" => Some(PackedAudio::Mp3),
            _ => None,
        };
        assert_eq!(media.packed_audio, sound, "{asked}");
    }
    // No segment was asked for.
    assert!(
        server
            .targets()
            .iter()
            .all(|target| target.ends_with(".m3u8"))
    );
}

#[tokio::test]
async fn the_request_headers_go_with_the_playlist() {
    let server = Server::start(|_| playlist(MEDIA)).await;
    let request = StreamRequest::new(server.url("/v/index.m3u8"))
        .header("Referer", "https://site.example/watch")
        .header("Cookie", "session=1");
    plan(&support::net(), &request, &Limits::default())
        .await
        .unwrap();
    let seen = &server.requests()[0];
    assert_eq!(seen.header("referer"), Some("https://site.example/watch"));
    assert_eq!(seen.header("cookie"), Some("session=1"));
}

#[tokio::test]
async fn a_master_playlist_under_drm_is_not_planned() {
    let master = "#EXTM3U\n\
        #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://key-1\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000\n\
        360p/index.m3u8\n";
    let server = Server::start(move |_| playlist(master)).await;
    let request = StreamRequest::new(server.url("/master.m3u8"));
    match plan(&support::net(), &request, &Limits::default()).await {
        Err(StreamError::Drm { system }) => assert_eq!(system, "FairPlay"),
        other => panic!("expected a DRM error, got {other:?}"),
    }
}

#[tokio::test]
async fn what_is_not_a_playlist_and_what_is_refused_end_in_their_own_errors() {
    let server = Server::start(|request| match request.path() {
        "/page.m3u8" => Reply::ok("<html>not found</html>"),
        "/gone.m3u8" => Reply::status(410),
        "/forbidden.m3u8" => Reply::status(403),
        "/huge.m3u8" => playlist(&format!("#EXTM3U\n{}", "# padding\n".repeat(2000))),
        _ => Reply::status(404),
    })
    .await;
    let net = support::net();
    let limits = Limits {
        max_playlist_bytes: 4096,
        ..Limits::default()
    };
    let ask = |path: &str| {
        let request = StreamRequest::new(server.url(path));
        let net = net.clone();
        let limits = limits.clone();
        async move { plan(&net, &request, &limits).await }
    };

    assert!(matches!(
        ask("/page.m3u8").await,
        Err(StreamError::Playlist(_))
    ));
    for (path, status) in [("/gone.m3u8", 410), ("/forbidden.m3u8", 403)] {
        match ask(path).await {
            Err(StreamError::Expired {
                piece: None,
                status: seen,
                ..
            }) => assert_eq!(seen, status),
            other => panic!("expected an expired link, got {other:?}"),
        }
    }
    match ask("/missing.m3u8").await {
        Err(StreamError::Net(error)) => {
            assert_eq!(error.status().map(|status| status.as_u16()), Some(404));
        }
        other => panic!("expected a network error, got {other:?}"),
    }
    assert!(matches!(
        ask("/huge.m3u8").await,
        Err(StreamError::PlaylistTooLarge { limit: 4096 })
    ));
}
