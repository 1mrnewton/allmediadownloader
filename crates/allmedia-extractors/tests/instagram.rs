//! The Instagram extractor end to end, against a local server: the link is
//! routed by the registry, and both requests go to the address in the patch set.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

const PAGE: &str = include_str!("fixtures/instagram-post.html");
const VIDEO_PAGE: &str = include_str!("fixtures/instagram-video.html");
const GATED_PAGE: &str = include_str!("fixtures/instagram-gated.html");
const MISSING_PAGE: &str = include_str!("fixtures/instagram-missing.html");
const VIDEO: &str = include_str!("fixtures/instagram-video.json");
const PICTURE: &str = include_str!("fixtures/instagram-picture.json");
const CAROUSEL: &str = include_str!("fixtures/instagram-carousel.json");
const HIDDEN: &str = include_str!("fixtures/instagram-hidden.json");
const MISSING: &str = include_str!("fixtures/instagram-missing.json");

/// A context whose Instagram requests go to `base`.
fn cx(base: &str) -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let mut patches = PatchSet::new();
    patches.set("instagram", "api_base", base.into());
    ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches))
}

/// A local site with the page of the post `code` and one answer of the post query.
async fn site(code: &str, reply: &str) -> ExtractCx {
    let base = serve_pages(vec![
        Page::new(&format!("/p/{code}/"), "text/html; charset=utf-8", PAGE),
        Page::new("/graphql/query", "application/json; charset=utf-8", reply),
    ])
    .await;
    cx(&base)
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let registry = allmedia_extractors::registry();
    let url = Url::parse(link).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("instagram"));
    registry.extract(cx, &url).await
}

#[tokio::test]
async fn a_reel_link_gives_the_video() {
    let cx = site("CxAmPlE0001", VIDEO).await;
    // Any of the link forms leads to the same two requests.
    for link in [
        "https://www.instagram.com/reel/CxAmPlE0001/?igsh=example",
        "https://instagram.com/p/CxAmPlE0001",
        "https://www.instagram.com/sample.studio/reel/CxAmPlE0001/",
        "https://instagr.am/p/CxAmPlE0001/",
    ] {
        let Extraction::Media(info) = extract(&cx, link).await.expect(link) else {
            panic!("expected media for {link}");
        };
        assert_eq!(info.id, "CxAmPlE0001");
        assert_eq!(info.title, "First light over the harbour ⛵");
        // The result names the real site, not the address that was asked.
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0001/"
        );
        assert_eq!(info.duration_ms, Some(12_345));
        let video = &info.formats[0];
        assert_eq!(video.id, "video");
        assert_eq!((video.width, video.height), (Some(1080), Some(1350)));
        assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");
    }
}

#[tokio::test]
async fn a_page_that_carries_the_post_is_all_it_takes() {
    // One request: the script has no second answer to give.
    let (base, requests) = serve_script(vec![Answer {
        status: "200 OK",
        headers: "",
        content_type: HTML,
        body: VIDEO_PAGE,
    }]);
    let link = "https://www.instagram.com/reel/CxAmPlE0001/?igsh=example";
    let Extraction::Media(info) = extract(&cx(&base), link).await.expect("video") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "CxAmPlE0001");
    assert_eq!(info.title, "First light over the harbour ⛵");
    assert!(info.formats[0].url.path().ends_with("/clip-0001.mp4"));
    assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");

    let page = requests.recv().expect("page request");
    assert!(page.starts_with("GET /p/CxAmPlE0001/ "), "{page}");
    assert_eq!(requests.iter().count(), 0);
}

#[tokio::test]
async fn what_the_page_says_is_final() {
    // Each of these is settled by the page: one request, and no query
    // after it (the script has no second answer to give).
    for (body, want_login) in [(GATED_PAGE, true), (MISSING_PAGE, false)] {
        let (base, requests) = serve_script(vec![Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body,
        }]);
        let link = "https://www.instagram.com/p/CxAmPlE0005/";
        let err = extract(&cx(&base), link).await.expect_err("no post");
        if want_login {
            assert!(matches!(err, ExtractError::LoginRequired), "{err}");
        } else {
            assert!(matches!(err, ExtractError::NotFound), "{err}");
            assert_eq!(
                err.to_string(),
                "this media is private, deleted or doesn't exist"
            );
        }
        assert_eq!(requests.iter().count(), 1);
    }
}

#[tokio::test]
async fn pictures_and_carousels() {
    let cx = site("CxAmPlE0003", PICTURE).await;
    let link = "https://www.instagram.com/p/CxAmPlE0003/";
    let Extraction::File(file) = extract(&cx, link).await.expect("picture") else {
        panic!("expected a file");
    };
    assert_eq!(file.name, "Blue door, yellow wall.jpg");
    assert!(file.url.path().ends_with("/picture-0003.jpg"));

    let cx = site("CxAmPlE0004", CAROUSEL).await;
    let link = "https://www.instagram.com/p/CxAmPlE0004/?img_index=2";
    let Extraction::Playlist(list) = extract(&cx, link).await.expect("carousel") else {
        panic!("expected a playlist");
    };
    assert_eq!(list.id, "CxAmPlE0004");
    assert_eq!(list.entries.len(), 4);
    assert!(matches!(
        &list.entries[1],
        PlaylistEntry::Media(info) if info.id == "CxAmPlE0004-2"
    ));
    assert!(matches!(&list.entries[2], PlaylistEntry::Url { .. }));
}

#[tokio::test]
async fn failures_by_kind() {
    let link = "https://www.instagram.com/p/CxAmPlE0005/";

    // The post exists, and the site does not show it without signing in.
    let cx = site("CxAmPlE0005", HIDDEN).await;
    let err = extract(&cx, link).await.expect_err("hidden");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");

    let cx = site("CxAmPlE0005", MISSING).await;
    let err = extract(&cx, link).await.expect_err("missing");
    assert!(matches!(err, ExtractError::NotFound), "{err}");

    // No such page on the site at all: the first request answers 404.
    let cx = site("CxAmPlE0001", VIDEO).await;
    let err = extract(&cx, link).await.expect_err("404");
    assert!(matches!(err, ExtractError::NotFound), "{err}");

    // The query answers with a web page: the site changed.
    let cx = site("CxAmPlE0005", PAGE).await;
    let err = extract(&cx, link).await.expect_err("page");
    assert!(err.to_string().contains("may need an update"), "{err}");

    // Stories never reach the network: nothing listens at this address.
    let cx = self::cx("http://127.0.0.1:9");
    for story in [
        "https://www.instagram.com/stories/sample.studio/3000000000000000001/",
        "https://www.instagram.com/stories/highlights/18000000000000001/",
    ] {
        let err = extract(&cx, story).await.expect_err(story);
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    }
}

#[tokio::test]
async fn profiles_and_tags_are_left_to_others() {
    let registry = allmedia_extractors::registry();
    for link in [
        "https://www.instagram.com/sample.studio/",
        "https://www.instagram.com/explore/tags/harbour/",
        "https://www.instagram.com/reels/audio/123456789/",
    ] {
        let url = Url::parse(link).expect("url");
        assert_ne!(
            registry.find(&url).map(|e| e.id()),
            Some("instagram"),
            "{link}"
        );
    }
}

/// One scripted answer: status line, extra header lines, content type, body.
struct Answer {
    status: &'static str,
    headers: &'static str,
    content_type: &'static str,
    body: &'static str,
}

/// Answers one connection per entry of `script`, in order, and hands back
/// each request as it arrived (head and body). Runs on its own thread, so
/// it needs nothing of the async runtime.
fn serve_script(script: Vec<Answer>) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let (seen, requests) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for answer in script {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let request = loop {
                let text = String::from_utf8_lossy(&buf).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break text;
                    }
                }
                match socket.read(&mut chunk) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            };
            let _ = seen.send(request);
            let response = format!(
                "HTTP/1.1 {}\r\n{}Content-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                answer.status,
                answer.headers,
                answer.content_type,
                answer.body.len(),
                answer.body
            );
            let _ = socket.write_all(response.as_bytes());
        }
    });
    (base, requests)
}

const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json; charset=utf-8";

/// The value of a request header, whatever the case of its name.
fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    let (head, _) = request.split_once("\r\n\r\n")?;
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

#[tokio::test]
async fn the_query_carries_what_the_page_handed_out() {
    let (base, requests) = serve_script(vec![
        Answer {
            status: "200 OK",
            headers: "Set-Cookie: sample_a=one; Path=/; Secure\r\nSet-Cookie: sample_b=two; Path=/\r\n",
            content_type: HTML,
            body: PAGE,
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: JSON,
            body: VIDEO,
        },
    ]);
    let link = "https://www.instagram.com/reel/CxAmPlE0001/";
    let Extraction::Media(info) = extract(&cx(&base), link).await.expect("video") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "CxAmPlE0001");

    let page = requests.recv().expect("page request");
    assert!(page.starts_with("GET /p/CxAmPlE0001/ "), "{page}");
    assert!(header(&page, "user-agent").is_some_and(|ua| ua.starts_with("Mozilla/5.0")));
    // Without this header the site serves a page with no post in it.
    assert_eq!(header(&page, "sec-fetch-mode"), Some("navigate"));

    let query = requests.recv().expect("query request");
    assert!(query.starts_with("POST /graphql/query "), "{query}");
    assert_eq!(
        header(&query, "content-type"),
        Some("application/x-www-form-urlencoded")
    );
    // The app id stated by the page, not the built-in one.
    assert_eq!(header(&query, "x-ig-app-id"), Some("100000000000001"));
    assert_eq!(
        header(&query, "x-fb-lsd"),
        Some("AdExampleTokenExample00001")
    );
    assert_eq!(
        header(&query, "x-csrftoken"),
        Some("ExampleCsrfValue000001")
    );
    assert_eq!(header(&query, "cookie"), Some("sample_a=one; sample_b=two"));
    assert_eq!(header(&query, "origin"), Some("https://www.instagram.com"));
    assert_eq!(
        header(&query, "referer"),
        Some("https://www.instagram.com/p/CxAmPlE0001/")
    );
    let (_, form) = query.split_once("\r\n\r\n").expect("body");
    assert!(
        form.starts_with("lsd=AdExampleTokenExample00001&"),
        "{form}"
    );
    assert!(
        form.contains("%22shortcode%22%3A%22CxAmPlE0001%22"),
        "{form}"
    );
    assert!(form.contains("doc_id="), "{form}");
}

#[tokio::test]
async fn a_share_link_is_followed_to_its_post() {
    let (base, requests) = serve_script(vec![
        Answer {
            status: "302 Found",
            headers: "Location: /reel/CxAmPlE0001/?igsh=example\r\n",
            content_type: HTML,
            body: "",
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body: PAGE,
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: JSON,
            body: VIDEO,
        },
    ]);
    let link = "https://www.instagram.com/share/reel/BAexampleToken/?igsh=example";
    let Extraction::Media(info) = extract(&cx(&base), link).await.expect("video") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "CxAmPlE0001");

    let share = requests.recv().expect("share request");
    assert!(
        share.starts_with("GET /share/reel/BAexampleToken/ "),
        "{share}"
    );
    let page = requests.recv().expect("page request");
    assert!(page.starts_with("GET /reel/CxAmPlE0001/"), "{page}");
    let query = requests.recv().expect("query request");
    assert!(
        query.contains("%22shortcode%22%3A%22CxAmPlE0001%22"),
        "{query}"
    );
}

#[tokio::test]
async fn a_share_link_that_ends_elsewhere() {
    // On the sign-in page: the site wants a signed-in visitor.
    let (base, _requests) = serve_script(vec![
        Answer {
            status: "302 Found",
            headers: "Location: /accounts/login/?next=%2Fshare%2Freel%2FBAexampleToken%2F\r\n",
            content_type: HTML,
            body: "",
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body: PAGE,
        },
    ]);
    let link = "https://www.instagram.com/share/reel/BAexampleToken/";
    let err = extract(&cx(&base), link).await.expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");

    // On a profile: not something this extractor fetches.
    let (base, _requests) = serve_script(vec![
        Answer {
            status: "302 Found",
            headers: "Location: /sample.studio/\r\n",
            content_type: HTML,
            body: "",
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body: PAGE,
        },
    ]);
    let err = extract(&cx(&base), link).await.expect_err("profile");
    assert!(matches!(err, ExtractError::Unsupported(_)), "{err}");
}

#[tokio::test]
async fn a_post_link_sent_to_the_sign_in_page() {
    let (base, requests) = serve_script(vec![
        Answer {
            status: "302 Found",
            headers: "Location: /accounts/login/?next=%2Fp%2FCxAmPlE0001%2F\r\n",
            content_type: HTML,
            body: "",
        },
        Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body: PAGE,
        },
    ]);
    let link = "https://www.instagram.com/p/CxAmPlE0001/";
    let err = extract(&cx(&base), link).await.expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    // The post page and the page it was sent on to, and nothing after them.
    assert_eq!(requests.iter().count(), 2);
}

#[tokio::test]
async fn a_refused_query_is_final() {
    // The answer seen on 2026-12-25: 401 with "Please wait a few minutes".
    // Its body cannot be read, so the status alone decides.
    let (base, requests) = serve_script(vec![
        Answer {
            status: "200 OK",
            headers: "",
            content_type: HTML,
            body: PAGE,
        },
        Answer {
            status: "401 Unauthorized",
            headers: "",
            content_type: JSON,
            body: r#"{"message":"Please wait a few minutes before you try again.","require_login":true,"status":"fail"}"#,
        },
    ]);
    let link = "https://www.instagram.com/reel/CxAmPlE0001/";
    let err = extract(&cx(&base), link).await.expect_err("refused");
    assert!(matches!(err, ExtractError::RateLimited), "{err}");
    assert_eq!(
        err.to_string(),
        "the site is limiting requests right now; try again later"
    );
    // Two requests were made and no third: the script has no more answers
    // and the channel holds exactly the two.
    assert_eq!(requests.iter().count(), 2);
}
