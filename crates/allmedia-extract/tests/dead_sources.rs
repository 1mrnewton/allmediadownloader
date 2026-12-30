//! Pages whose first link leads nowhere, and how often their files are asked
//! for. Against a local server.

use allmedia_extract::{
    ExtractCx, Extraction, Extractor, Generic, Preset, Selection, Selector, Url,
    types::{MediaInfo, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};

const HLS: &str = "application/vnd.apple.mpegurl";

fn cx() -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net"))
}

fn video(sources: &[&str]) -> String {
    let source = |link: &&str| format!("<source src=\"{link}\" type=\"video/mp4\">");
    let sources: String = sources.iter().map(source).collect();
    format!("<video controls>{sources}</video>")
}

/// A server with this text at `/watch`, and with files that answer in the ways
/// their names say.
async fn serve(page: &str) -> PageServer {
    let file = |path: &str, status: u16| {
        let body = if status == 200 { "film" } else { "" };
        Page::new(path, "video/mp4", body).with_status(status)
    };
    let stream = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n";
    serve_pages_logged(vec![
        Page::new("/watch", "text/html", page),
        file("/good.mp4", 200),
        file("/good-2.mp4", 200),
        file("/good-3.mp4", 200),
        file("/gone.mp4", 410),
        file("/refused.mp4", 403),
        file("/broken.mp4", 503),
        Page::new("/good.m3u8", HLS, stream),
    ])
    .await
}

async fn read(server: &PageServer) -> Extraction {
    let url = Url::parse(&format!("{}/watch", server.base)).expect("url");
    Generic.extract(&cx(), &url).await.expect("a page")
}

/// The path of what a download would take.
fn picked(info: &MediaInfo) -> &str {
    let best = Selector::parse(&Preset::Best.selector()).expect("selector");
    match best.select(&info.formats, info.duration_ms) {
        Some(Selection::Single(one)) => one.url.path(),
        other => panic!("expected one format, got {other:?}"),
    }
}

/// The paths of the requests after the one for the page.
fn looks(server: &PageServer) -> Vec<String> {
    let log = server.request_log.lock().expect("log");
    log.iter().skip(1).map(|asked| asked.path.clone()).collect()
}

#[tokio::test]
async fn the_next_source_stands_in_for_a_dead_one() {
    // What the page lists, what is taken, and the files that were asked for.
    for (sources, want, asked) in [
        // The last one is not asked for: nothing is left to take instead.
        (
            &["nothere.mp4", "gone.mp4", "good.mp4"][..],
            "/good.mp4",
            &["/nothere.mp4", "/gone.mp4"][..],
        ),
        // The others are not asked for once one is there.
        (
            &["nothere.mp4", "good.mp4", "good-2.mp4", "gone.mp4"],
            "/good.mp4",
            &["/nothere.mp4", "/good.mp4"],
        ),
        (&["good.mp4", "nothere.mp4"], "/good.mp4", &["/good.mp4"]),
        // With one source there is nothing to choose.
        (&["nothere.mp4"], "/nothere.mp4", &[]),
        (&["nothere.mp4", "gone.mp4"], "/gone.mp4", &["/nothere.mp4"]),
        // A refusal can be about the look, and a failure be over in a moment.
        (
            &["refused.mp4", "good.mp4"],
            "/refused.mp4",
            &["/refused.mp4"],
        ),
        (&["broken.mp4", "good.mp4"], "/broken.mp4", &["/broken.mp4"]),
    ] {
        let server = serve(&video(sources)).await;
        let Extraction::Media(info) = read(&server).await else {
            panic!("expected one video of {sources:?}");
        };
        assert_eq!(picked(&info), want, "{sources:?}");
        assert_eq!(looks(&server), asked, "{sources:?}");
        let log = server.request_log.lock().expect("log");
        for look in log.iter().skip(1) {
            // Of the file, one byte is asked for, as from the page.
            assert_eq!(look.method, "GET");
            assert_eq!(look.header("range"), Some("bytes=0-0"));
            let page = format!("{}/watch", server.base);
            assert_eq!(look.header("referer"), Some(page.as_str()));
        }
    }
}

#[tokio::test]
async fn a_server_that_is_not_there_is_asked_for_once() {
    // The first name leads to nobody, and at the other address nobody answers.
    for dead in ["http://no-such-host.invalid", "http://127.0.0.1:1"] {
        let links = [format!("{dead}/a.mp4"), format!("{dead}/b.mp4")];
        let page = video(&[&links[0], &links[1], "good.mp4", "good-2.mp4"]);
        let server = serve(&page).await;
        let Extraction::Media(info) = read(&server).await else {
            panic!("expected one video");
        };
        assert_eq!(picked(&info), "/good.mp4", "{dead}");
        assert_eq!(info.formats.len(), 2, "{dead}");
        assert_eq!(looks(&server), ["/good.mp4"], "{dead}");
    }
}

#[tokio::test]
async fn a_stream_that_is_not_there_makes_room_for_a_file() {
    let stream = |link: &str| format!("<source src=\"{link}\" type=\"{HLS}\">");
    let file = "<source src=\"good.mp4\" type=\"video/mp4\">";
    for (sources, want, asked) in [
        (stream("no.m3u8") + file, "/good.mp4", vec!["/no.m3u8"]),
        // Alone it is offered as found, as before.
        (stream("no.m3u8"), "/no.m3u8", vec!["/no.m3u8"]),
        // A file is taken before a stream of the same quality. The stream was
        // read, and is what is left when the file is not there.
        (
            stream("good.m3u8") + file,
            "/good.mp4",
            vec!["/good.m3u8", "/good.mp4"],
        ),
        (
            stream("good.m3u8") + &file.replace("good", "gone"),
            "/good.m3u8",
            vec!["/good.m3u8", "/gone.mp4"],
        ),
    ] {
        let server = serve(&format!("<video>{sources}</video>")).await;
        let Extraction::Media(info) = read(&server).await else {
            panic!("expected one video of {sources}");
        };
        assert_eq!(picked(&info), want, "{sources}");
        assert_eq!(looks(&server), asked, "{sources}");
    }
}

/// A page with many videos has an end to the looks at them.
#[tokio::test]
async fn a_page_with_many_videos_is_not_looked_at_forever() {
    let page: String = (0..40)
        .map(|n| video(&[&format!("no-{n}.mp4"), &format!("other-{n}.mp4")]))
        .collect();
    let server = serve(&page).await;
    let Extraction::Playlist(list) = read(&server).await else {
        panic!("expected a list");
    };
    assert_eq!(list.entries.len(), 40);
    assert_eq!(looks(&server).len(), 16);
    let paths = list.entries.iter().map(|entry| match entry {
        PlaylistEntry::Media(info) => picked(info),
        other => panic!("expected media, got {other:?}"),
    });
    let paths: Vec<_> = paths.collect();
    assert_eq!(paths[0], "/other-0.mp4");
    assert_eq!(paths[39], "/no-39.mp4");
}
