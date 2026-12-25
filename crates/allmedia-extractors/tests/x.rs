//! The X extractor end to end through the registry, against a local server
//! standing in for the site's API. Nothing here leaves this machine.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    thread,
};

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

const CARD_PLAYER: &str = include_str!("fixtures/x-card-player.json");
const GONE: &str = include_str!("fixtures/x-gone.json");
const MIXED: &str = include_str!("fixtures/x-mixed.json");
const PICTURE: &str = include_str!("fixtures/x-picture.json");
const SIGN_IN: &str = include_str!("fixtures/x-sign-in.json");
const VIDEO: &str = include_str!("fixtures/x-video.json");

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
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches))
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
/// each `(post id, reply)`. Returns its base address.
async fn api(replies: &[(&str, &str)]) -> String {
    let mut pages = vec![Page::new(
        "/1.1/guest/activate.json",
        "application/json",
        r#"{"guest_token":"1700000000000000999"}"#,
    )];
    for (id, reply) in replies {
        pages.push(Page::new(&query_path(id), "application/json", *reply));
    }
    serve_pages(pages).await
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
    assert_eq!(info.id, "1700000000000000001");
    assert_eq!(info.title, "Morning walk by the lagoon & back 🌅🌅");
    assert_eq!(info.duration_ms, Some(15_488));
    let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["hls", "http-288", "http-832", "http-2176"]);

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
        PlaylistEntry::Url { url: picture },
        PlaylistEntry::Media(video),
    ] = list.entries.as_slice()
    else {
        panic!("expected a picture and a video, got {:?}", list.entries);
    };
    assert_eq!(picture.host_str(), Some("pbs.twimg.com"));
    assert_eq!(video.id, "1700000000000000006-2");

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
