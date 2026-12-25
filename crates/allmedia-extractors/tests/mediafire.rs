//! MediaFire links through the registry, against a local stand-in.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};
use serde_json::json;

const LINK: &str = "https://www.mediafire.com/file/abcde12345fghij/notes/file";
const FILE_PATH: &str = "/file/abcde12345fghij";
const BLOCKED: &str = include_str!("fixtures/mediafire-blocked.html");

async fn extract(link: &str, page: &str) -> Result<Extraction, ExtractError> {
    let page = Page::new(FILE_PATH, "text/html; charset=UTF-8", page);
    extract_from(link, serve_pages(vec![page]).await).await
}

/// Extracts `link` with the site's pages under `base`.
async fn extract_from(link: &str, base: String) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("mediafire", "base", json!(base));
    let config = NetConfig {
        retry: RetryPolicy {
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(link).expect("url"))
        .await
}

#[tokio::test]
async fn reads_the_link_behind_the_button() {
    for link in [LINK, "https://www.mediafire.com/?abcde12345fghij"] {
        let got = extract(link, include_str!("fixtures/mediafire-file.html")).await;
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!(file.extractor, "mediafire");
        assert_eq!(file.name, "Notes & drafts (final).tar.gz");
        assert_eq!(file.url.host_str(), Some("download1001.mediafire.com"));
        assert_eq!(file.size, None, "the page only shows a rounded size");
        assert_eq!(file.webpage_url.as_str(), link);
    }
}

#[tokio::test]
async fn refusals() {
    let got = extract(LINK, include_str!("fixtures/mediafire-password.html")).await;
    assert!(matches!(got, Err(ExtractError::Refused(_))), "{got:?}");

    let got = extract("https://www.mediafire.com/file/gone5gone5gone5", "").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    let got = extract("https://www.mediafire.com/folder/abcde12345fgh/x", "").await;
    assert!(
        matches!(got, Err(ExtractError::NotSupported("MediaFire folders"))),
        "{got:?}"
    );
}

/// A refused file leads to an error page whose address holds the reason.
#[tokio::test]
async fn refusals_explained_by_the_error_page() {
    for (number, reason) in [
        (378, "removed this file for breaking its rules"),
        (399, "MediaFire says \"File Held & Reviewed\""),
    ] {
        let to = format!("/error.php?errno={number}&origin=download");
        let pages = vec![
            Page::redirect(FILE_PATH, &to),
            Page::new(&to, "text/html", BLOCKED).with_status(404),
        ];
        let got = extract_from(LINK, serve_pages(pages).await).await;
        let Err(ExtractError::Refused(why)) = got else {
            panic!("expected a refusal: {got:?}");
        };
        assert!(why.contains(reason), "{number}: {why}");
    }
}

/// The same page, broken off: its body is a chunk that is announced longer
/// than what comes of it.
fn cut(mut page: Page) -> Page {
    page.body.splice(..0, *b"ffff\r\n");
    page.with_header("Transfer-Encoding", "chunked")
}

/// What the status and the address say counts, whatever becomes of the body.
#[tokio::test]
async fn refusals_with_a_body_that_breaks_off() {
    let from_error_page = async |errno: u32, body: &str| {
        let to = format!("/error.php?errno={errno}&origin=download");
        let pages = vec![
            Page::redirect(FILE_PATH, &to),
            cut(Page::new(&to, "text/html", body).with_status(404)),
        ];
        extract_from(LINK, serve_pages(pages).await).await
    };
    let got = from_error_page(320, "<html>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = from_error_page(378, "<html>").await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("breaking its rules")),
        "{got:?}"
    );
    // A number not known here: as much as the page got to say.
    let got = from_error_page(399, "<html>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = from_error_page(399, BLOCKED).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("File Held & Reviewed")),
        "{got:?}"
    );

    let busy = cut(Page::new(FILE_PATH, "text/html", "<html>").with_status(429));
    let got = extract_from(LINK, serve_pages(vec![busy]).await).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");
}

/// Sends every client this head and then nothing more, with the connection
/// left open.
fn stalling_server(head: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    thread::spawn(move || {
        let mut open = Vec::new();
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let _ = socket.read(&mut [0u8; 4096]);
            let _ = socket.write_all(head.as_bytes());
            open.push(socket);
        }
    });
    base
}

/// Where the address and the status say enough, nobody waits for the page.
#[tokio::test]
async fn refusals_with_a_body_that_never_comes() {
    let start = Instant::now();

    let page = stalling_server("HTTP/1.1 404 Not Found\r\nContent-Length: 999\r\n\r\n");
    let to = format!("{page}/error.php?errno=320");
    let base = serve_pages(vec![Page::redirect(FILE_PATH, &to)]).await;
    let got = extract_from(LINK, base).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    let busy = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 999\r\n\r\n";
    let got = extract_from(LINK, stalling_server(busy)).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");

    let took = start.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
}
