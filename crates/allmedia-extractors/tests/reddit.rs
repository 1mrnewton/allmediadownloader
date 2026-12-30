//! The Reddit extractor through the registry, over local HTTP.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{Format, FormatKind, MediaInfo, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, PageServer, serve_pages, serve_pages_logged};

mod common;
use common::{UNREADABLE, default_choice, ids, no_retries};

const EMBED: &str = include_str!("fixtures/reddit-embed-video.html");
const CROSSPOST: &str = include_str!("fixtures/reddit-embed-crosspost.html");
const GONE: &str = include_str!("fixtures/reddit-embed-gone.html");
const JSON: &str = include_str!("fixtures/reddit-video.json");
const GIF: &str = include_str!("fixtures/reddit-gif.json");
const GALLERY: &str = include_str!("fixtures/reddit-gallery.json");

const LINK: &str = "https://www.reddit.com/r/aww/comments/1abc23/a_slug/";
const EMBED_PATH: &str = "/embed/r/aww/comments/1abc23/";
const JSON_PATH: &str = "/web/comments/1abc23/.json?raw_json=1";

/// The manifests of the video in the fixtures: the player's own link, those
/// the JSON form gives, and those without a signature.
const PLAYER_HLS: &str = "http://v.redd.it/vid0example1/HLSPlaylist.m3u8?f=sd&v=1&a=1";
const JSON_HLS: &str = "http://v.redd.it/vid0example1/HLSPlaylist.m3u8?a=1&v=1";
const HLS: &str = "http://v.redd.it/vid0example1/HLSPlaylist.m3u8";
const DASH: &str = "http://v.redd.it/vid0example1/DASHPlaylist.mpd";

const SHARE: &str = "http://www.reddit.com/r/aww/s/AbCdEf1234";
/// Where a share link leads: the post's own page.
const SHARED: &str = "http://www.reddit.com/r/aww/comments/1abc23/a_slug/?share_id=x";

fn config() -> NetConfig {
    NetConfig {
        // Hangs an extractor that asks again while it holds on to a reply.
        max_connections_per_host: 1,
        ..no_retries()
    }
}

/// Extracts `link` from these pages. The server is the client's proxy, so
/// that it also stands in for the videos' host, whose name matters: no request
/// leaves this machine. A path without a host is one on `site.test`.
async fn from_pages_logged(
    link: &str,
    pages: Vec<Page>,
) -> (Result<Extraction, ExtractError>, PageServer) {
    from_pages_as(None, link, pages).await
}

/// [`from_pages_logged`] with this `user_agent` in the patch set.
async fn from_pages_as(
    agent: Option<&str>,
    link: &str,
    pages: Vec<Page>,
) -> (Result<Extraction, ExtractError>, PageServer) {
    let pages = pages.into_iter().map(|mut page| {
        if page.path.starts_with('/') {
            page.path.insert_str(0, "http://site.test");
        }
        if let Ok(body) = std::str::from_utf8(&page.body) {
            page.body = body
                .replace("https://v.redd.it", "http://v.redd.it")
                .into_bytes();
        }
        page
    });
    let server = serve_pages_logged(pages.collect()).await;
    let mut patches = PatchSet::new();
    patches.set("reddit", "embed_base", "http://site.test/embed".into());
    patches.set("reddit", "web_base", "http://site.test/web".into());
    patches.set("reddit", "video_base", "http://v.redd.it".into());
    if let Some(agent) = agent {
        patches.set("reddit", "user_agent", agent.into());
    }
    let config = NetConfig {
        proxy: Some(Url::parse(&server.base).expect("url")),
        ..config()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    let found = allmedia_extractors::registry()
        .extract(&cx, &Url::parse(link).expect("url"))
        .await;
    (found, server)
}

async fn from_pages(link: &str, pages: Vec<Page>) -> Result<Extraction, ExtractError> {
    from_pages_logged(link, pages).await.0
}

/// Extracts [`SHARE`]. A share link is asked at its own address, so here the
/// server is the client's proxy and the paths of its pages are full links.
async fn extract_share(pages: Vec<Page>) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("reddit", "embed_base", "http://embed.reddit.com".into());
    patches.set("reddit", "web_base", "http://www.reddit.com".into());
    let config = NetConfig {
        proxy: Some(Url::parse(&serve_pages(pages).await).expect("url")),
        ..config()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(SHARE).expect("url"))
        .await
}

fn shared_embed() -> Page {
    let link = "http://embed.reddit.com/r/aww/comments/1abc23/";
    Page::new(link, "text/html", EMBED)
}

/// The same page, broken off: its body is a chunk that is announced longer
/// than what comes of it.
fn cut(mut page: Page) -> Page {
    page.body.splice(..0, *b"ffff\r\n");
    page.with_header("Transfer-Encoding", "chunked")
}

fn media(result: Result<Extraction, ExtractError>) -> MediaInfo {
    match result {
        Ok(Extraction::Media(info)) => *info,
        other => panic!("expected media: {other:?}"),
    }
}

/// An HLS playlist as Reddit writes them: every quality once with each of the
/// two sound tracks. Its links carry `token`.
fn master(token: &str) -> String {
    let sound = |group: u32, kbps: u32| {
        format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"{group}\",NAME=\"audio 0\",DEFAULT=YES,\
             AUTOSELECT=YES,URI=\"HLS_AUDIO_{kbps}.m3u8?a={token}\"\n"
        )
    };
    let quality = |average: u32, codec: &str, width: u32, height: u32, group: u32| {
        format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={},AVERAGE-BANDWIDTH={average},\
             CODECS=\"{codec},mp4a.40.2\",RESOLUTION={width}x{height},FRAME-RATE=30.000,\
             AUDIO=\"{group}\",SUBTITLES=\"subs\",CLOSED-CAPTIONS=NONE,PROGRAM-ID=0\n\
             HLS_{width}.m3u8?a={token}\n",
            average * 2
        )
    };
    [
        "#EXTM3U\n#EXT-X-VERSION:4\n".to_owned(),
        sound(5, 64),
        sound(6, 128),
        "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",LANGUAGE=\"en\",\
         DEFAULT=NO,URI=\"wh_ben_en/index.m3u8\"\n"
            .to_owned(),
        quality(1_199_720, "avc1.4D401F", 480, 854, 6),
        quality(344_041, "avc1.4D401E", 220, 392, 5),
        quality(1_157_179, "avc1.4D401F", 480, 854, 5),
        quality(3_056_609, "avc1.4D401F", 1080, 1920, 5),
        quality(386_582, "avc1.4D401E", 220, 392, 6),
        quality(3_099_150, "avc1.4D401F", 1080, 1920, 6),
    ]
    .concat()
}

/// The DASH manifest of the same video.
const MPD: &str = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"
    mediaPresentationDuration="PT21S" minBufferTime="PT1.500S"
    profiles="urn:mpeg:dash:profile:isoff-on-demand:2011" type="static">
  <Period duration="PT21S">
    <AdaptationSet segmentAlignment="true">
      <Representation mimeType="video/mp4" bandwidth="1117688" codecs="avc1.4d401f"
          frameRate="15360/512" height="854" id="4" width="480">
        <BaseURL>DASH_480.mp4</BaseURL>
        <SegmentBase indexRange="903-1006"><Initialization range="0-902"/></SegmentBase>
      </Representation>
      <Representation mimeType="video/mp4" bandwidth="3055972" codecs="avc1.4d401f"
          frameRate="15360/512" height="1920" id="5" width="1080">
        <BaseURL>DASH_1080.mp4</BaseURL>
        <SegmentBase indexRange="903-1006"><Initialization range="0-902"/></SegmentBase>
      </Representation>
    </AdaptationSet>
    <AdaptationSet>
      <Representation mimeType="audio/mp4" audioSamplingRate="48000" bandwidth="133855"
          codecs="mp4a.40.2" id="7">
        <BaseURL>DASH_AUDIO_128.mp4</BaseURL>
        <SegmentBase indexRange="832-935"><Initialization range="0-831"/></SegmentBase>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

fn manifest(link: &str, body: impl Into<Vec<u8>>) -> Page {
    Page::new(link, "application/x-mpegurl", body)
}

/// The notes of the videos and those of the sound tracks, each once, and the
/// bitrates of the sound tracks.
type Notes = (Vec<String>, Vec<String>, Vec<Option<u32>>);

fn notes(info: &MediaInfo) -> Notes {
    let (videos, sounds): (Vec<_>, Vec<_>) = info.formats.iter().partition(|f| f.kind.has_video());
    let once = |formats: &[&Format]| {
        let notes = formats.iter().map(|f| f.note.as_deref().unwrap_or(""));
        let mut notes: Vec<_> = notes.map(str::to_owned).collect();
        notes.dedup();
        notes
    };
    (
        once(&videos),
        once(&sounds),
        sounds.iter().map(|f| f.tbr_kbps).collect(),
    )
}

/// The [`notes`] of a video of which there is nothing but the streams.
fn streams_alone() -> Notes {
    (
        vec!["no sound".into()],
        vec!["audio 0".into()],
        vec![Some(64), Some(128)],
    )
}

#[tokio::test]
async fn embed_page_is_asked_first() {
    let pages = vec![
        Page::new(EMBED_PATH, "text/html", EMBED),
        Page::new(JSON_PATH, "application/json", JSON),
    ];
    let info = media(from_pages(LINK, pages).await);
    assert_eq!(info.id, "1abc23");
    assert_eq!(ids(&info), ["mp4-480", "mp4-854", "mp4-1280"]);
}

#[tokio::test]
async fn the_qualities_inside_the_stream() {
    let read = async |token: &str| {
        let pages = vec![
            Page::new(EMBED_PATH, "text/html", EMBED),
            manifest(PLAYER_HLS, master(token)),
            manifest(DASH, MPD),
        ];
        let (found, server) = from_pages_logged(LINK, pages).await;
        (media(found), server)
    };
    let (info, server) = read("one").await;
    assert_eq!(
        ids(&info),
        [
            "hls-220p-344",
            "hls-1080p-3057",
            "hls-audio-audio-0",
            "hls-audio-audio-0-2",
            // The files, one of them in a size the stream has too.
            "mp4-480",
            "mp4-854",
            "mp4-1280"
        ]
    );
    let best = &info.formats[1];
    assert_eq!(
        (best.kind, best.protocol),
        (FormatKind::VideoOnly, Protocol::Hls)
    );
    assert_eq!((best.width, best.height), (Some(1080), Some(1920)));
    // The picture alone: the stream states 3057 with the 64 of its sound.
    assert_eq!((best.fps, best.tbr_kbps), (Some(30.0), Some(2993)));
    assert_eq!(best.vcodec.as_deref(), Some("avc1.4D401F"));
    assert_eq!(best.url.query(), Some("a=one"));
    // Bigger than the best file, so the stream is the choice, with its better
    // sound.
    assert_eq!(default_choice(&info), "hls-1080p-3057+hls-audio-audio-0-2");
    // The DASH manifest holds the same and is not asked for.
    assert_eq!(server.requests_to(PLAYER_HLS).len(), 1);
    assert_eq!(server.requests_to(DASH).len(), 0);

    let (again, _) = read("two").await;
    assert_eq!(ids(&again), ids(&info));
    assert_ne!(again.formats[0].url.query(), info.formats[0].url.query());
}

/// The JSON form names a file without sound. It doesn't stand in for a stream
/// that has some, but takes the stream's.
#[tokio::test]
async fn a_silent_file_beside_the_stream() {
    let pages = vec![
        Page::new(JSON_PATH, "application/json", JSON),
        manifest(JSON_HLS, master("one")),
    ];
    let info = media(from_pages(LINK, pages).await);
    assert_eq!(
        ids(&info),
        [
            "hls-220p-344",
            "hls-480p-1200",
            "hls-1080p-3057",
            "hls-audio-audio-0",
            "hls-audio-audio-0-2",
            "fallback-1920"
        ]
    );
    assert_eq!(default_choice(&info), "hls-1080p-3057+hls-audio-audio-0-2");
}

/// A GIF has no sound to lose: there the file is the choice.
#[tokio::test]
async fn a_gif_is_its_file() {
    let silent = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=600x480\nv.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=300x240\nw.m3u8\n";
    let hls = "http://v.redd.it/gif0example1/HLSPlaylist.m3u8?a=1&v=1";
    let pages = vec![
        Page::new(JSON_PATH, "application/json", GIF),
        manifest(hls, silent),
    ];
    let info = media(from_pages(LINK, pages).await);
    assert_eq!(ids(&info), ["hls-240p-500", "fallback-480"]);
    assert_eq!(default_choice(&info), "fallback-480");
    let silent = |f: &Format| f.kind == FormatKind::VideoOnly;
    assert!(info.formats.iter().all(silent), "{:?}", info.formats);
}

#[tokio::test]
async fn dash_answers_where_hls_does_not() {
    let pages = vec![
        Page::new("/embed/r/otters/comments/1cross1/", "text/html", CROSSPOST),
        manifest(HLS, "").with_status(403),
        manifest(DASH, MPD),
    ];
    let link = "https://www.reddit.com/r/otters/comments/1cross1/look_at_this/";
    let info = media(from_pages(link, pages).await);
    assert_eq!(ids(&info), ["dash-4", "dash-5", "dash-7"]);
    let best = &info.formats[1];
    assert_eq!(best.protocol, Protocol::Dash);
    assert_eq!((best.width, best.height), (Some(1080), Some(1920)));
    assert_eq!(best.track.as_deref(), Some("5"));
    assert_eq!(info.duration_ms, Some(21_000));
}

/// The manifest may have a name for the pictures, and says itself that they
/// have no sound. Once is enough.
#[tokio::test]
async fn a_named_picture_says_once_that_it_has_no_sound() {
    let set = "<AdaptationSet segmentAlignment=\"true\">";
    let label = format!("{set}<Label>Main</Label>");
    let role = format!("{set}<Role schemeIdUri=\"urn:mpeg:dash:role:2011\" value=\"alternate\"/>");
    for (named, note) in [(label, "Main, no sound"), (role, "alternate, no sound")] {
        let pages = vec![
            manifest(HLS, "").with_status(404),
            manifest(DASH, MPD.replace(set, &named)),
        ];
        let info = media(from_pages("https://v.redd.it/vid0example1", pages).await);
        assert_eq!(ids(&info), ["dash-4", "dash-5", "dash-7"]);
        assert_eq!(notes(&info).0, [note]);
    }
}

#[tokio::test]
async fn a_stream_that_cannot_be_read() {
    let crosspost = "https://www.reddit.com/r/otters/comments/1cross1/look_at_this/";
    for case in &UNREADABLE {
        let name = case.name;
        let answer = |link| manifest(link, case.body).with_status(case.status);
        // Beside files.
        let pages = vec![
            Page::new(EMBED_PATH, "text/html", EMBED),
            answer(PLAYER_HLS),
            answer(DASH),
        ];
        let info = media(from_pages(LINK, pages).await);
        assert_eq!(ids(&info), ["mp4-480", "mp4-854", "mp4-1280"], "{name}");
        assert_eq!(default_choice(&info), "mp4-1280", "{name}");

        // All there is.
        let pages = vec![
            Page::new("/embed/r/otters/comments/1cross1/", "text/html", CROSSPOST),
            answer(HLS),
            answer(DASH),
        ];
        let (found, server) = from_pages_logged(crosspost, pages).await;
        let error = found.expect_err(name);
        assert!((case.is_reported)(&error), "{name}: {error:?}");
        // Asked to wait, or told it is protected, we leave the other one be.
        let is_enough = matches!(error, ExtractError::RateLimited | ExtractError::Drm);
        let asked = server.requests_to(DASH).len();
        assert_eq!(asked, usize::from(!is_enough), "{name}");
    }
}

/// The embed page of a crosspost only names the video. Its streams have all
/// the qualities, and sound: nothing sends anybody to the original post.
#[tokio::test]
async fn a_crosspost_that_only_names_the_video() {
    let pages = vec![
        Page::new("/embed/r/otters/comments/1cross1/", "text/html", CROSSPOST),
        manifest(HLS, master("one")),
    ];
    let link = "https://www.reddit.com/r/otters/comments/1cross1/look_at_this/";
    let info = media(from_pages(link, pages).await);
    assert_eq!(info.id, "1cross1");
    assert_eq!(notes(&info), streams_alone());
    assert_eq!(default_choice(&info), "hls-1080p-3057+hls-audio-audio-0-2");
}

#[tokio::test]
async fn links_without_a_community() {
    let page = Page::new("/embed/r/reddit/comments/1abc23/", "text/html", EMBED);
    let info = media(from_pages("https://redd.it/1abc23", vec![page]).await);
    assert_eq!(info.id, "1abc23");
}

#[tokio::test]
async fn json_answers_where_the_embed_page_does_not() {
    let json = || Page::new(JSON_PATH, "application/json", JSON);
    let info = media(from_pages(LINK, vec![json()]).await);
    assert_eq!(ids(&info), ["fallback-1920"]);

    let pages = vec![Page::new(EMBED_PATH, "text/html", GONE), json()];
    assert_eq!(media(from_pages(LINK, pages).await).id, "1abc23");
}

#[tokio::test]
async fn missing_and_refused_posts() {
    assert!(matches!(
        from_pages(LINK, Vec::new()).await,
        Err(ExtractError::NotFound)
    ));

    let refused = |path| Page::new(path, "text/html", "").with_status(403);
    let pages = vec![refused(EMBED_PATH), refused(JSON_PATH)];
    assert!(matches!(
        from_pages(LINK, pages).await,
        Err(ExtractError::LoginRequired)
    ));
    // With the JSON form refused, the embed page's word counts.
    let embed = Page::new(EMBED_PATH, "text/html", GONE);
    assert!(matches!(
        from_pages(LINK, vec![embed, refused(JSON_PATH)]).await,
        Err(ExtractError::NotFound)
    ));
}

/// Reddit doesn't tell every network which post a video belongs to. The
/// streams are there without it, with their sound.
#[tokio::test]
async fn video_link_without_its_post() {
    let link = "https://v.redd.it/vid0example1";
    let blocked = "<p>You've been blocked by network security.</p>";
    let pages = vec![
        Page::new("/web/video/vid0example1", "text/html", blocked).with_status(403),
        manifest(HLS, master("one")),
    ];
    let info = media(from_pages(link, pages).await);
    assert_eq!(info.id, "vid0example1");
    assert_eq!(info.title, "Reddit video vid0example1");
    assert_eq!(info.webpage_url.as_str(), link);
    assert_eq!(default_choice(&info), "hls-1080p-3057+hls-audio-audio-0-2");
    assert_eq!(notes(&info), streams_alone());

    assert!(matches!(
        from_pages(link, Vec::new()).await,
        Err(ExtractError::NotFound)
    ));

    // A plain 403 is the answer for a video that doesn't exist; the block page
    // says nothing about the video.
    let answer = async |body: &str| {
        let refused = [HLS, DASH].map(|link| manifest(link, body).with_status(403));
        let (found, server) = from_pages_logged(link, refused.into()).await;
        // Once, and once more for the reason. The other manifest is left be.
        assert_eq!(server.requests_to(HLS).len(), 2);
        assert_eq!(server.requests_to(DASH).len(), 0);
        found
    };
    let got = answer("<Error><Code>AccessDenied</Code></Error>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = answer(blocked).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("this network")),
        "{got:?}"
    );
    let protected = UNREADABLE.iter().find(|case| case.name == "protected");
    let page = manifest(HLS, protected.expect("case").body);
    let got = from_pages(link, vec![page]).await;
    assert!(matches!(got, Err(ExtractError::Drm)), "{got:?}");

    // Without being turned away, the other one is worth a try.
    for status in [200, 404, 503] {
        let pages = vec![manifest(HLS, "").with_status(status), manifest(DASH, MPD)];
        let (found, server) = from_pages_logged(link, pages).await;
        assert_eq!(ids(&media(found)), ["dash-4", "dash-5", "dash-7"]);
        assert_eq!(server.requests_to(HLS).len(), 1, "{status}");
        assert_eq!(server.requests_to(DASH).len(), 1, "{status}");
    }
}

/// Reddit gets one answer to who asks: for the post, the manifests, and the
/// download, which goes by the headers of the media.
#[tokio::test]
async fn a_patched_user_agent_counts_for_every_request() {
    let agent = "patched-agent/9";
    let direct = "https://v.redd.it/vid0example1";
    let clip = "http://v.redd.it/link/1gall01/asset/bclip4/HLSPlaylist.m3u8";
    for (link, pages, is_refused) in [
        (direct, vec![manifest(HLS, master("one"))], false),
        (direct, vec![manifest(HLS, "").with_status(403)], true),
        (
            LINK,
            vec![
                Page::new(EMBED_PATH, "text/html", EMBED),
                manifest(PLAYER_HLS, master("one")),
            ],
            false,
        ),
        (
            LINK,
            vec![
                Page::new(JSON_PATH, "application/json", GALLERY),
                manifest(clip, master("one")),
            ],
            false,
        ),
    ] {
        let (found, server) = from_pages_as(Some(agent), link, pages).await;
        let info = match found {
            Ok(Extraction::Media(info)) => Some(info),
            Ok(Extraction::Playlist(list)) => list.entries.into_iter().find_map(|e| match e {
                PlaylistEntry::Media(info) => Some(info),
                PlaylistEntry::Url { .. } => None,
            }),
            _ => None,
        };
        assert_eq!(info.is_none(), is_refused);
        if let Some(info) = info {
            assert_eq!(info.http_headers["User-Agent"], agent);
        }
        // The post or the lookup of it, the playlist, and once more: its first
        // quality, or the reason of the refusal.
        let log = server.request_log.lock().expect("log");
        assert!(log.len() >= 3, "{log:?}");
        for request in log.iter() {
            let sent = request.header("user-agent");
            assert_eq!(sent, Some(agent), "{}", request.path);
        }
    }
    // The app's own needs no header.
    let pages = vec![manifest(HLS, master("one"))];
    let info = media(from_pages(direct, pages).await);
    assert!(info.http_headers.is_empty());
}

/// Where Reddit says which post a video belongs to, both links to the video
/// offer the same files, also if the post's page itself is refused.
#[tokio::test]
async fn video_link_offers_the_files_of_its_post() {
    let direct = media(from_pages(LINK, vec![Page::new(EMBED_PATH, "text/html", EMBED)]).await);
    for status in [200, 403] {
        let post = "/web/r/aww/comments/1abc23/a_slug/?share=x";
        let pages = vec![
            Page::redirect("/web/video/vid0example1", post),
            Page::new(post, "text/html", "").with_status(status),
            Page::new(EMBED_PATH, "text/html", EMBED),
        ];
        let info = media(from_pages("https://v.redd.it/vid0example1", pages).await);
        assert_eq!(info.id, "1abc23");
        assert_eq!(ids(&info), ids(&direct));
        assert!(ids(&info).contains(&"mp4-1280"));
        // Nothing is missing, so there is nothing to say.
        assert!(info.formats.iter().all(|f| f.note.is_none()));
        let files = |info: &MediaInfo| -> Vec<Url> {
            let files = info.formats.iter().filter(|f| f.id.starts_with("mp4-"));
            files.map(|f| f.url.clone()).collect()
        };
        assert_eq!(files(&info), files(&direct));
    }
}

/// Only the address of the post's page is needed, not the page.
#[tokio::test]
async fn links_to_a_post_whose_page_breaks_off() {
    for status in [200, 403] {
        let post = "/web/r/aww/comments/1abc23/a_slug/?share=x";
        let pages = vec![
            Page::redirect("/web/video/vid0example1", post),
            cut(Page::new(post, "text/html", "<html>").with_status(status)),
            Page::new(EMBED_PATH, "text/html", EMBED),
        ];
        let info = media(from_pages("https://v.redd.it/vid0example1", pages).await);
        assert_eq!(info.id, "1abc23");

        let pages = vec![
            Page::redirect(SHARE, SHARED),
            cut(Page::new(SHARED, "text/html", "<html>").with_status(status)),
            shared_embed(),
        ];
        let info = media(extract_share(pages).await);
        assert_eq!(info.id, "1abc23");
        assert!(ids(&info).contains(&"mp4-1280"));
    }
}

/// A share link that leads nowhere says what Reddit answered, not always that
/// it takes signing in.
#[tokio::test]
async fn share_links_that_lead_nowhere() {
    let answer = async |status, body: &str| {
        let page = Page::new(SHARE, "text/html", body).with_status(status);
        let Err(error) = extract_share(vec![page]).await else {
            panic!("{status}: expected an error");
        };
        error
    };
    let blocked = "<p>You've been blocked by network security.</p>";
    for (status, body, words) in [
        (401, "", "without signing in"),
        (403, "", "without signing in"),
        (403, blocked, "from this network"),
        (200, "<html>", "which post this share link leads to"),
    ] {
        let got = answer(status, body).await;
        assert!(
            matches!(&got, ExtractError::Refused(why) if why.contains(words)),
            "{status}: {got:?}"
        );
    }
    assert!(matches!(answer(404, "").await, ExtractError::NotFound));
    assert!(matches!(answer(429, "").await, ExtractError::RateLimited));
    let got = answer(500, "").await;
    assert_eq!(got.http_status(), Some(500), "{got:?}");

    // An unknown code leads to the community, whose page may be refused.
    for status in [200, 403] {
        let front = "http://www.reddit.com/r/aww/";
        let pages = vec![
            Page::redirect(SHARE, front),
            Page::new(front, "text/html", blocked).with_status(status),
        ];
        let got = extract_share(pages).await;
        assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    }
}

/// A refusal counts whatever becomes of its body.
#[tokio::test]
async fn refusals_with_a_body_that_breaks_off() {
    let embed = |status| cut(Page::new(EMBED_PATH, "text/html", "<html>").with_status(status));

    let private = r#"{"reason":"private","message":"Forbidden","error":403}"#;
    let json = Page::new(JSON_PATH, "application/json", private).with_status(403);
    let got = from_pages(LINK, vec![embed(403), json]).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("private")),
        "{got:?}"
    );

    let json = cut(Page::new(JSON_PATH, "application/json", "{").with_status(403));
    let got = from_pages(LINK, vec![embed(403), json]).await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");

    let got = from_pages(LINK, vec![embed(429)]).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");
}

#[tokio::test]
async fn rate_limit_on_a_video_link_is_reported() {
    let page = Page::new("/web/video/vid0example1", "text/html", "")
        .with_status(429)
        .with_header("Retry-After", "0");
    assert!(matches!(
        from_pages("https://v.redd.it/vid0example1", vec![page]).await,
        Err(ExtractError::RateLimited)
    ));
}

#[tokio::test]
async fn listings_are_recognised_without_a_request() {
    // Every request of this client would arrive here, whatever its host.
    let proxy = serve_pages_logged(Vec::new()).await;
    let config = NetConfig {
        proxy: Some(Url::parse(&proxy.base).expect("url")),
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    for link in [
        "https://www.reddit.com/",
        "https://www.reddit.com/r/aww/",
        "https://old.reddit.com/r/aww/top/?t=all",
        "https://www.reddit.com/user/sample_user/submitted/",
    ] {
        let url = Url::parse(link).expect("url");
        let got = allmedia_extractors::registry().extract(&cx, &url).await;
        let Err(error @ ExtractError::NotSupported(_)) = got else {
            panic!("{link}: {got:?}");
        };
        assert_eq!(error.to_string(), "Reddit listings aren't supported yet");
    }
    assert!(proxy.request_log.lock().expect("log").is_empty());
}

/// The JSON form says why it refuses; the embed page only that it does.
#[tokio::test]
async fn refusals_with_a_reason() {
    let mut seen = Vec::new();
    for (reason, status, words) in [
        ("private", 403, "this community is private"),
        ("quarantined", 403, "this community is quarantined"),
        ("banned", 404, "Reddit has banned this community"),
    ] {
        let body = format!(r#"{{"reason":"{reason}","message":"No","error":{status}}}"#);
        let pages = vec![
            Page::new(EMBED_PATH, "text/html", GONE),
            Page::new(JSON_PATH, "application/json", body).with_status(status),
        ];
        let got = from_pages(LINK, pages).await;
        let Err(ExtractError::Refused(why)) = got else {
            panic!("{reason}: {got:?}");
        };
        assert!(why.starts_with(words), "{reason}: {why}");
        assert!(!seen.contains(&why), "{reason} reads like another: {why}");
        seen.push(why);
    }
}
