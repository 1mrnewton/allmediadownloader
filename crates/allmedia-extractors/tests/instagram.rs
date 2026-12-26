//! The Instagram extractor end to end, against a local server: the link is
//! routed by the registry, and the request goes to the address in the patch
//! set.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

const VIDEO_PAGE: &str = include_str!("fixtures/instagram-video.html");
const PICTURE_PAGE: &str = include_str!("fixtures/instagram-picture.html");
const CAROUSEL_PAGE: &str = include_str!("fixtures/instagram-carousel.html");
const GATED_PAGE: &str = include_str!("fixtures/instagram-gated.html");
const MISSING_PAGE: &str = include_str!("fixtures/instagram-missing.html");

/// A context whose Instagram requests go to `base`.
fn cx(base: &str) -> ExtractCx {
    cx_with(base, &[])
}

/// The same with more patch values for the extractor.
fn cx_with(base: &str, more: &[(&str, &str)]) -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let mut patches = PatchSet::new();
    patches.set("instagram", "api_base", base.into());
    for (name, value) in more {
        patches.set("instagram", name, (*value).into());
    }
    ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches))
}

/// A local site with the page of the post `code`.
async fn site(code: &str, page: &str) -> ExtractCx {
    let base = serve_pages(vec![Page::new(
        &format!("/p/{code}/"),
        "text/html; charset=utf-8",
        page,
    )])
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
    let cx = site("CxAmPlE0001", VIDEO_PAGE).await;
    // Any of the link forms leads to the same request.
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
        assert!(video.url.path().ends_with("/clip-0001.mp4"));
        assert_eq!((video.width, video.height), (Some(720), Some(900)));
        assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");
    }
}

#[tokio::test]
async fn pictures_and_carousels() {
    let cx = site("CxAmPlE0003", PICTURE_PAGE).await;
    let link = "https://www.instagram.com/p/CxAmPlE0003/";
    let Extraction::File(file) = extract(&cx, link).await.expect("picture") else {
        panic!("expected a file");
    };
    assert_eq!(file.name, "Blue door, yellow wall.jpg");
    assert!(file.url.path().ends_with("/picture-0003.jpg"));

    let cx = site("CxAmPlE0004", CAROUSEL_PAGE).await;
    let link = "https://www.instagram.com/p/CxAmPlE0004/?img_index=2";
    let Extraction::Playlist(list) = extract(&cx, link).await.expect("carousel") else {
        panic!("expected a playlist");
    };
    assert_eq!(list.id, "CxAmPlE0004");
    assert_eq!(list.entries.len(), 4);
    assert!(matches!(
        &list.entries[1],
        PlaylistEntry::Media(info) if info.id == "CxAmPlE0004-3000000000000000042"
    ));
    assert!(matches!(&list.entries[2], PlaylistEntry::Url { .. }));
}

#[tokio::test]
async fn failures_by_kind() {
    let link = "https://www.instagram.com/p/CxAmPlE0005/";

    // The post exists, and the site does not show it without signing in.
    let cx = site("CxAmPlE0005", GATED_PAGE).await;
    let err = extract(&cx, link).await.expect_err("held back");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");

    // No such post: the "not available" view, served with HTTP 200.
    let cx = site("CxAmPlE0005", MISSING_PAGE).await;
    let err = extract(&cx, link).await.expect_err("missing");
    assert!(matches!(err, ExtractError::NotFound), "{err}");
    assert_eq!(
        err.to_string(),
        "what this link leads to is private, deleted or doesn't exist"
    );

    // The same from a server that answers 404.
    let cx = site("CxAmPlE0001", VIDEO_PAGE).await;
    let err = extract(&cx, link).await.expect_err("404");
    assert!(matches!(err, ExtractError::NotFound), "{err}");

    // A page that is neither a post nor that view: the site changed.
    let cx = site("CxAmPlE0005", "<html><body>something new</body></html>").await;
    let err = extract(&cx, link).await.expect_err("unknown page");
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
async fn profiles_are_named_and_tags_left_to_others() {
    // Turned down before any request: nothing listens at this address.
    let err = extract(
        &cx("http://127.0.0.1:9"),
        "https://www.instagram.com/sample.studio/",
    )
    .await
    .expect_err("profile");
    assert!(
        matches!(err, ExtractError::NotSupported("Instagram profiles")),
        "{err}"
    );

    let registry = allmedia_extractors::registry();
    for link in [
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

/// The value of a request header, whatever the case of its name.
fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    let (head, _) = request.split_once("\r\n\r\n")?;
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

/// One answer with a page, for a script.
fn page(body: &'static str) -> Answer {
    Answer {
        status: "200 OK",
        headers: "",
        content_type: HTML,
        body,
    }
}

/// One answer that sends the visitor on to `location`.
fn redirect(location: &'static str) -> Answer {
    Answer {
        status: "302 Found",
        headers: location,
        content_type: HTML,
        body: "",
    }
}

#[tokio::test]
async fn the_page_is_asked_for_the_way_a_browser_opens_a_link() {
    let (base, requests) = serve_script(vec![page(VIDEO_PAGE)]);
    let link = "https://www.instagram.com/reel/CxAmPlE0001/?igsh=example";
    let Extraction::Media(info) = extract(&cx(&base), link).await.expect("video") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "CxAmPlE0001");

    let request = requests.recv().expect("page request");
    // Whatever the link looked like, the post's own page, without the
    // link's tracking.
    assert!(request.starts_with("GET /p/CxAmPlE0001/ "), "{request}");
    assert!(header(&request, "user-agent").is_some_and(|ua| ua.starts_with("Mozilla/5.0")));
    assert!(header(&request, "accept").is_some_and(|a| a.starts_with("text/html")));
    // Without this header the site serves a page with no post in it.
    assert_eq!(header(&request, "sec-fetch-mode"), Some("navigate"));
    assert_eq!(header(&request, "cookie"), None);
    // The page carries the post, and that is all it takes: one request.
    assert_eq!(requests.iter().count(), 0);
}

#[tokio::test]
async fn the_request_is_changed_with_patches() {
    let (base, requests) = serve_script(vec![page(VIDEO_PAGE)]);
    let cx = cx_with(
        &base,
        &[
            ("post_path", "/reel/{shortcode}/"),
            ("user_agent", "ExampleBrowser/1.0"),
            ("fetch_mode_header", "X-Example-Mode"),
            ("fetch_mode", "open"),
        ],
    );
    let link = "https://www.instagram.com/p/CxAmPlE0001/";
    extract(&cx, link).await.expect("video");

    let request = requests.recv().expect("page request");
    assert!(request.starts_with("GET /reel/CxAmPlE0001/ "), "{request}");
    assert_eq!(header(&request, "user-agent"), Some("ExampleBrowser/1.0"));
    assert_eq!(header(&request, "x-example-mode"), Some("open"));
    assert_eq!(header(&request, "sec-fetch-mode"), None);
}

#[tokio::test]
async fn what_the_page_says_is_final() {
    // Each of these is settled by the page: one request, and nothing
    // after it (the script has no second answer to give).
    for (body, want_login) in [(GATED_PAGE, true), (MISSING_PAGE, false)] {
        let (base, requests) = serve_script(vec![page(body)]);
        let link = "https://www.instagram.com/p/CxAmPlE0005/";
        let err = extract(&cx(&base), link).await.expect_err("no post");
        if want_login {
            assert!(matches!(err, ExtractError::LoginRequired), "{err}");
        } else {
            assert!(matches!(err, ExtractError::NotFound), "{err}");
        }
        assert_eq!(requests.iter().count(), 1);
    }
}

#[tokio::test]
async fn a_share_link_is_followed_to_its_post() {
    let (base, requests) = serve_script(vec![
        redirect("Location: /reel/CxAmPlE0001/?igsh=example\r\n"),
        page(VIDEO_PAGE),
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
    assert_eq!(header(&share, "sec-fetch-mode"), Some("navigate"));
    // The page the redirect leads to is the post's own: no third request.
    let post = requests.recv().expect("page request");
    assert!(post.starts_with("GET /reel/CxAmPlE0001/"), "{post}");
    assert_eq!(requests.iter().count(), 0);
}

#[tokio::test]
async fn a_share_link_that_ends_elsewhere() {
    // On the sign-in page: the site wants a signed-in visitor.
    let (base, _requests) = serve_script(vec![
        redirect("Location: /accounts/login/?next=%2Fshare%2Freel%2FBAexampleToken%2F\r\n"),
        page(VIDEO_PAGE),
    ]);
    let link = "https://www.instagram.com/share/reel/BAexampleToken/";
    let err = extract(&cx(&base), link).await.expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");

    // On a profile.
    let (base, _requests) = serve_script(vec![
        redirect("Location: /sample.studio/\r\n"),
        page(VIDEO_PAGE),
    ]);
    let err = extract(&cx(&base), link).await.expect_err("profile");
    assert!(
        matches!(err, ExtractError::NotSupported("Instagram profiles")),
        "{err}"
    );

    // On a story.
    let (base, _requests) = serve_script(vec![
        redirect("Location: /stories/sample.studio/3000000000000000001/\r\n"),
        page(VIDEO_PAGE),
    ]);
    let err = extract(&cx(&base), link).await.expect_err("story");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");
}

#[tokio::test]
async fn a_post_link_sent_to_the_sign_in_page() {
    // The page behind the redirect even carries a post. It is the sign-in
    // page's address that counts.
    let (base, requests) = serve_script(vec![
        redirect("Location: /accounts/login/?next=%2Fp%2FCxAmPlE0001%2F\r\n"),
        page(VIDEO_PAGE),
    ]);
    let link = "https://www.instagram.com/p/CxAmPlE0001/";
    let err = extract(&cx(&base), link).await.expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    // The post page and the page it was sent on to, and nothing after them.
    assert_eq!(requests.iter().count(), 2);
}

#[tokio::test]
async fn a_refused_page_is_final() {
    let link = "https://www.instagram.com/reel/CxAmPlE0001/";
    for (status, body) in [
        ("429 Too Many Requests", "slow down"),
        ("401 Unauthorized", "sign in"),
        ("403 Forbidden", "no"),
    ] {
        let (base, requests) = serve_script(vec![Answer {
            status,
            headers: "",
            content_type: HTML,
            body,
        }]);
        let err = extract(&cx(&base), link).await.expect_err("refused");
        match status {
            "429 Too Many Requests" => {
                assert!(matches!(err, ExtractError::RateLimited), "{err}");
                assert_eq!(
                    err.to_string(),
                    "the site is limiting requests right now; try again later"
                );
            }
            "401 Unauthorized" => assert!(matches!(err, ExtractError::LoginRequired), "{err}"),
            _ => assert!(matches!(err, ExtractError::Refused(_)), "{err}"),
        }
        // One request and no second try.
        assert_eq!(requests.iter().count(), 1);
    }
}
