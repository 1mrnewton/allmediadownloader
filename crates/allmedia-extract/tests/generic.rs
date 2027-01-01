//! The generic extractor over real HTTP, against a local server.

use std::sync::{Arc, Mutex};

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic, Registry, Selection,
    Selector, Url,
    types::{FileInfo, FormatKind, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages, serve_pages_logged};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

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

fn registry() -> Registry {
    let mut r = Registry::new();
    r.set_fallback(Generic);
    r
}

#[tokio::test]
async fn pages_files_and_failures() {
    let base = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html; charset=utf-8",
            r#"<html><head><title>Watch</title>
               <meta property="og:title" content="Local clip">
               <meta property="og:video" content="/media/clip.mp4">
               </head></html>"#,
        ),
        Page::new("/media/clip.mp4", "video/mp4", vec![0u8; 4096]),
        Page::new("/blog", "text/html", "<p>no media here</p>"),
        Page::new("/data.json", "application/json", "{}"),
        Page::new(
            "/embed-only",
            "text/html",
            r#"<meta property="og:video" content="/watch"><meta property="og:video:type" content="text/html">"#,
        ),
        Page::new(
            "/embed-blog",
            "text/html",
            r#"<meta property="twitter:player" content="/blog">"#,
        ),
    ])
    .await;
    let url = |p: &str| Url::parse(&format!("{base}{p}")).expect("url");
    let (cx, registry) = (cx(), registry());

    // A page with Open Graph markup.
    let Extraction::Media(info) = registry.extract(&cx, &url("/watch")).await.expect("page") else {
        panic!("expected media");
    };
    assert_eq!(info.title, "Local clip");
    assert_eq!(info.formats[0].url, url("/media/clip.mp4"));
    let selector = Selector::parse("b").expect("selector");
    assert!(matches!(
        selector.select(&info.formats, info.duration_ms),
        Some(Selection::Single(f)) if f.id == "og-0"
    ));

    // A direct link: content type and size come from the response.
    let Extraction::Media(info) = registry
        .extract(&cx, &url("/media/clip.mp4"))
        .await
        .expect("file")
    else {
        panic!("expected media");
    };
    assert_eq!(info.formats[0].filesize, Some(4096));
    assert_eq!(info.title, "clip");

    // Only an embedded player that points at another page: followed.
    let Extraction::Media(info) = registry
        .extract(&cx, &url("/embed-only"))
        .await
        .expect("embed")
    else {
        panic!("expected media");
    };
    assert_eq!(info.title, "Local clip");

    // A player that has nothing: the page that was asked for is named, not the
    // address of the player.
    let got = registry.extract(&cx, &url("/embed-blog")).await;
    let error = got.expect_err("no media");
    assert!(
        matches!(error.reason(), ExtractError::NoMedia(_)),
        "{error:?}"
    );
    let words = format!("no video or audio found on {}", url("/embed-blog"));
    assert_eq!(error.to_string(), words);
    // On another host, that is named as well.
    let elsewhere = serve_redirect(url("/blog").to_string()).await;
    let error = registry.extract(&cx, &elsewhere).await.expect_err("blog");
    let words = format!("no video or audio found on {elsewhere}, which leads to 127.0.0.1");
    assert_eq!(error.to_string(), words);

    for (path, want) in [
        ("/blog", "no video or audio"),
        ("/data.json", "is a file"),
        ("/gone", "404"),
    ] {
        let err = registry.extract(&cx, &url(path)).await.expect_err(path);
        assert!(err.to_string().contains(want), "{path}: {err}");
    }
    assert!(matches!(
        registry
            .extract(&cx, &Url::parse("ftp://example.com/x").expect("url"))
            .await,
        Err(ExtractError::Unsupported(_))
    ));
}

/// Answers every request with a 302 to `to`. Returns its base URL on the host
/// name `localhost`, so it counts as another host than `127.0.0.1`.
async fn serve_redirect(to: String) -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut chunk).await {
                    Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    Url::parse(&format!("http://localhost:{port}/abc")).expect("url")
}

/// Stands in for a site extractor: owns every link on `127.0.0.1`.
struct Site;

impl Extractor for Site {
    fn id(&self) -> &'static str {
        "site"
    }
    fn matches(&self, url: &Url) -> bool {
        url.host_str() == Some("127.0.0.1")
    }
    fn extract<'a>(
        &'a self,
        _: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        let file = FileInfo::new("site", "x", url.clone(), url.clone());
        Box::pin(async move { Ok(Extraction::File(Box::new(file))) })
    }
}

#[tokio::test]
async fn short_links_go_back_to_the_registry() {
    let base = serve_pages(vec![
        Page::new(
            "/watch",
            "text/html",
            r#"<title>Watch</title><video src="/clip.mp4"></video>"#,
        ),
        Page::new("/clip.mp4", "video/mp4", vec![0u8; 16]),
        Page::new("/", "video/mp4", vec![0u8; 16]),
    ])
    .await;
    let page = Url::parse(&format!("{base}/watch")).expect("url");
    let short = serve_redirect(page.to_string()).await;
    let cx = cx();

    // Generic itself hands over the link it landed on.
    assert_eq!(
        Generic.extract(&cx, &short).await.expect("redirect"),
        Extraction::Redirect(page.clone())
    );

    // With no site extractor, Generic gets the final link and reads the page.
    let Extraction::Media(info) = registry().extract(&cx, &short).await.expect("page") else {
        panic!("expected media");
    };
    assert_eq!(info.title, "Watch");
    assert_eq!(info.webpage_url, page);
    assert_eq!(
        info.http_headers.get("Referer").map(String::as_str),
        Some(page.as_str())
    );

    // With one, the site gets the final link.
    let mut with_site = registry();
    with_site.add(Site);
    match with_site.extract(&cx, &short).await.expect("site") {
        Extraction::File(file) => assert_eq!(file.url, page),
        other => panic!("expected the site's answer, got {other:?}"),
    }

    // A short link to a file is the file: nothing to hand over. It is named
    // like what it leads to, and downloaded from where it was asked for.
    let to_file = serve_redirect(format!("{base}/clip.mp4")).await;
    match Generic.extract(&cx, &to_file).await.expect("file") {
        Extraction::Media(info) => {
            assert_eq!((&*info.title, &*info.formats[0].id), ("clip", "direct"));
            assert_eq!(
                (&info.formats[0].url, &info.webpage_url),
                (&to_file, &to_file)
            );
        }
        other => panic!("expected media, got {other:?}"),
    }
    // One without a name is called by the host of the link that was asked for.
    let to_file = serve_redirect(format!("{base}/")).await;
    match Generic.extract(&cx, &to_file).await.expect("file") {
        Extraction::Media(info) => assert_eq!(info.title, "localhost"),
        other => panic!("expected media, got {other:?}"),
    }
}

#[tokio::test]
async fn audio_webm_is_audio_only() {
    let base = serve_pages(vec![Page::new("/a.webm", "audio/webm", vec![0u8; 16])]).await;
    let url = Url::parse(&format!("{base}/a.webm")).expect("url");
    let Extraction::Media(info) = registry().extract(&cx(), &url).await.expect("file") else {
        panic!("expected media");
    };
    assert_eq!(info.formats[0].kind, FormatKind::AudioOnly);
}

#[tokio::test]
async fn files_served_as_web_pages() {
    let paths = [
        ("/disk.iso", true),
        ("/files/setup.EXE?mirror=2", true),
        ("/saved-page.html", false),
        ("/index.php", false),
        ("/watch", false),
        ("/release-1.2", false),
        ("/v1.2/", false),
    ];
    let pages = paths.map(|(path, _)| Page::new(path, "text/html", "<p>nothing to play</p>"));
    let mut pages = Vec::from(pages);
    // A page that has media is a page, whatever its name.
    let player = r#"<video src="/clip.mp4"></video>"#;
    pages.push(Page::new("/talk.v2", "text/html", player));
    let base = serve_pages(pages).await;
    let url = |path: &str| Url::parse(&format!("{base}{path}")).expect("url");

    for (path, is_file) in paths {
        match registry().extract(&cx(), &url(path)).await {
            Err(ExtractError::PlainFile(link)) => {
                assert!(is_file, "{path}");
                assert_eq!(link, url(path));
            }
            Err(ExtractError::NoMedia(_)) => assert!(!is_file, "{path}"),
            other => panic!("{path}: {other:?}"),
        }
    }
    let page = registry().extract(&cx(), &url("/talk.v2")).await;
    assert!(matches!(page, Ok(Extraction::Media(_))), "{page:?}");
}

#[tokio::test]
async fn web_pages_sent_as_attachments_are_files() {
    // The same page each time: it has a video, so reading it would find one.
    let page = r#"<title>Report</title><video src="/clip.mp4"></video>"#;
    let sent = |path: &str, mime: &str, disposition: &str| {
        Page::new(path, mime, page).with_header("Content-Disposition", disposition)
    };
    let html = "text/html; charset=utf-8";
    let server = serve_pages_logged(vec![
        sent("/export", html, r#"attachment; filename="report.html""#),
        sent("/shouted", html, " ATTACHMENT ;filename=report.html"),
        sent("/bare", html, "attachment"),
        sent("/data", "application/json", "attachment"),
        sent("/shown", html, r#"inline; filename="attachment.html""#),
        Page::new("/watch", html, page),
        sent("/film", "video/mp4", r#"attachment; filename="film.mp4""#),
    ])
    .await;
    let url = |path: &str| Url::parse(&format!("{}{path}", server.base)).expect("url");

    for path in ["/export", "/shouted", "/bare", "/data"] {
        match registry().extract(&cx(), &url(path)).await {
            Err(ExtractError::PlainFile(link)) => assert_eq!(link, url(path)),
            other => panic!("{path}: {other:?}"),
        }
    }
    for (path, title) in [
        ("/shown", "Report"),
        ("/watch", "Report"),
        ("/film", "film"),
    ] {
        match registry().extract(&cx(), &url(path)).await {
            Ok(Extraction::Media(info)) => assert_eq!(info.title, title, "{path}"),
            other => panic!("{path}: {other:?}"),
        }
    }

    // The file behind a short link is the file, wherever it is.
    let short = serve_redirect(url("/export").to_string()).await;
    match Generic.extract(&cx(), &short).await {
        Err(ExtractError::PlainFile(link)) => assert_eq!(link, url("/export")),
        other => panic!("{other:?}"),
    }
}

/// A server that shows a file in a web page to whoever takes pages, and sends
/// the file itself to everyone else. `/elsewhere` leads browsers to the host
/// name `localhost`. Returns its base, and the paths asked for with their
/// `Accept`.
async fn serve_viewer() -> (Url, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut chunk).await {
                    Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let path = request.split(' ').nth(1).unwrap_or_default();
            let accept = request
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("accept"))
                })
                .map(|(_, value)| value.trim())
                .unwrap_or_default();
            let takes_pages = accept.contains("html");
            let line = format!("{path} {}", if takes_pages { "page" } else { accept });
            asked.lock().expect("log").push(line);
            let reply = |mime: &str, body: &str| {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let viewer = r#"<title>Viewer</title><video src="/shown.mp4"></video>"#;
            let hls = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n1.ts\n#EXT-X-ENDLIST\n";
            let dash = r#"<?xml version="1.0"?>
                <MPD xmlns="urn:mpeg:dash:schema:mpd:2011" mediaPresentationDuration="PT4S">
                <Period><AdaptationSet mimeType="video/mp4">
                <Representation id="v" bandwidth="1000" width="640" height="360">
                <BaseURL>v.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
            let reply = match path {
                "/elsewhere/a.png" if takes_pages => format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/media?a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                ),
                "/broken.png" if !takes_pages => {
                    "HTTP/1.1 500 Oh\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                }
                _ if takes_pages || path.starts_with("/wiki") => reply("text/html", viewer),
                "/api/clip.mp4" => reply("application/json", r#"{"e":1}"#),
                "/txt/clip.webm" => reply("text/plain", "not acceptable"),
                "/txt/live.m3u8" => reply("text/plain", hls),
                "/xml/show.mpd" => reply("text/xml", dash),
                "/save/show.mpd" => reply("application/x-download", dash),
                "/no/live.m3u8" => reply("text/plain", "not acceptable"),
                "/no/show.mpd" => reply("application/xml", "<error code='406'/>"),
                "/no/raw.m3u8" => reply("application/octet-stream", "not acceptable"),
                "/save/clip.mp4" => reply("application/force-download", "film"),
                "/save/a.png" => reply("application/x-download", "picture"),
                "/raw/clip.mp4" => reply("application/octet-stream", "film"),
                _ if path.ends_with(".mp4") => reply("video/mp4", "film"),
                _ => reply("image/png", "picture"),
            };
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let base = Url::parse(&format!("http://127.0.0.1:{port}/")).expect("url");
    (base, log)
}

#[tokio::test]
async fn files_that_a_server_shows_in_a_page() {
    let (base, log) = serve_viewer().await;
    let url = |path: &str| base.join(path).expect("url");
    for path in ["/a.png", "/b.JPG?w=1", "/elsewhere/a.png", "/save/a.png"] {
        log.lock().expect("log").clear();
        match registry().extract(&cx(), &url(path)).await {
            Err(ExtractError::PlainFile(link)) => assert_eq!(link, url(path)),
            other => panic!("{path}: {other:?}"),
        }
        let asked = log.lock().expect("log").clone();
        assert_eq!(asked.first(), Some(&format!("{path} page")));
        assert_eq!(asked.last(), Some(&format!("{path} */*")));
    }
    for path in ["/film.mp4", "/raw/clip.mp4", "/save/clip.mp4"] {
        match registry().extract(&cx(), &url(path)).await {
            Ok(Extraction::Media(info)) => {
                assert_eq!(info.formats[0].id, "direct");
                assert_eq!(info.formats[0].url, url(path));
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    // Manifests, whatever the server takes them for.
    for (path, protocol) in [
        ("/txt/live.m3u8", Protocol::Hls),
        ("/xml/show.mpd", Protocol::Dash),
        ("/save/show.mpd", Protocol::Dash),
    ] {
        match registry().extract(&cx(), &url(path)).await {
            Ok(Extraction::Media(info)) => {
                assert_eq!(info.webpage_url, url(path));
                assert_eq!(info.formats.len(), 1, "{path}");
                assert_eq!(info.formats[0].protocol, protocol, "{path}");
            }
            other => panic!("{path}: {other:?}"),
        }
    }
    // Where there is only a page, that is read, and asked for once more only
    // if the link ends like a file.
    for (path, requests) in [
        ("/wiki/File:Cat.webm", 2),
        ("/broken.png", 2),
        // Neither an error nor data is the file.
        ("/api/clip.mp4", 2),
        ("/txt/clip.webm", 2),
        ("/no/live.m3u8", 2),
        ("/no/show.mpd", 2),
        ("/no/raw.m3u8", 2),
        ("/watch", 1),
        ("/page.html", 1),
    ] {
        log.lock().expect("log").clear();
        match registry().extract(&cx(), &url(path)).await {
            Ok(Extraction::Media(info)) => {
                assert_eq!(info.title, "Viewer", "{path}");
                assert_eq!(info.formats[0].url, url("/shown.mp4"), "{path}");
            }
            other => panic!("{path}: {other:?}"),
        }
        assert_eq!(log.lock().expect("log").len(), requests, "{path}");
    }
}

#[tokio::test]
async fn several_videos_on_a_page() {
    let page = r#"<html><head><title>Three clips</title>
        <script type="application/ld+json">[
          {"@context":"https://schema.org","@type":"VideoObject","name":"First clip",
           "contentUrl":"/one.mp4","duration":"PT10S"},
          {"@context":"https://schema.org","@type":"VideoObject","name":"Second clip",
           "contentUrl":"/two.mp4","duration":"PT20S"},
          {"@context":"https://schema.org","@type":"VideoObject","name":"Third clip",
           "contentUrl":"/three.mp4","duration":"PT30S"}
        ]</script></head><body><h1>Three clips</h1></body></html>"#;
    let base = serve_pages(vec![Page::new("/clips", "text/html", page)]).await;
    let url = |path: &str| Url::parse(&format!("{base}{path}")).expect("url");

    let got = registry().extract(&cx(), &url("/clips")).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a playlist, got {got:?}");
    };
    assert_eq!(list.title.as_deref(), Some("Three clips"));
    assert_eq!(list.webpage_url, url("/clips"));
    assert_eq!(list.entries.len(), 3);
    for (entry, (title, path, seconds)) in list.entries.iter().zip([
        ("First clip", "/one.mp4", 10),
        ("Second clip", "/two.mp4", 20),
        ("Third clip", "/three.mp4", 30),
    ]) {
        let PlaylistEntry::Media(info) = entry else {
            panic!("expected media, got {entry:?}");
        };
        assert_eq!(info.title, title);
        assert_eq!(info.duration_ms, Some(seconds * 1000));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].url, url(path));
        let referer = info.http_headers.get("Referer").map(String::as_str);
        assert_eq!(referer, Some(url("/clips").as_str()));
    }
}
