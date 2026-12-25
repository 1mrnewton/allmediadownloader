//! Dropbox links through the registry, against a local server.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::FileInfo};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

const GONE: &str = include_str!("fixtures/dropbox-gone.html");
const PASSWORD: &str = include_str!("fixtures/dropbox-password.html");

const HTML: &str = "text/html; charset=utf-8";

/// A page that arrives as a file. The local server writes the content type
/// into the reply head as it is, so a second header can follow it.
fn file(path: &str, content_type: &str, disposition: &str, body: &str) -> Page {
    let head = format!("{content_type}\r\nContent-Disposition: {disposition}");
    Page::new(path, &head, body)
}

/// Extracts `https://www.dropbox.com<link>` from a site with only `page`.
async fn extract(page: Page, link: &str) -> (String, Result<FileInfo, ExtractError>) {
    let base = serve_pages(vec![page]).await;
    let mut patches = PatchSet::new();
    patches.set("dropbox", "base_url", base.clone().into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    let url = Url::parse(&format!("https://www.dropbox.com{link}")).expect("url");
    let registry = allmedia_extractors::registry();
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("dropbox"));
    let result = registry.extract(&cx, &url).await.map(|found| match found {
        Extraction::File(file) => *file,
        other => panic!("expected a file, got {other:?}"),
    });
    (base, result)
}

#[tokio::test]
async fn a_shared_file() {
    let download = "/scl/fi/abc123/Notes.txt?rlkey=k1&st=s2&dl=1";
    let page = file(
        download,
        "application/binary",
        "attachment; filename=\"Notes ?.txt\"; filename*=UTF-8''Notes%20%C3%A9.txt",
        "hello",
    );
    let link = "/scl/fi/abc123/Notes.txt?rlkey=k1&st=s2&dl=0";
    let (base, found) = extract(page, link).await;
    let found = found.expect("file");
    assert_eq!(found.extractor, "dropbox");
    assert_eq!(found.name, "Notes é.txt");
    assert_eq!(found.url.as_str(), format!("{base}{download}"));
    assert_eq!(
        found.webpage_url.as_str(),
        format!("https://www.dropbox.com{link}")
    );
    assert_eq!(found.size, Some(5));
    assert!(found.http_headers.is_empty());
}

#[tokio::test]
async fn a_shared_folder_is_one_zip() {
    let download = "/scl/fo/abc123/AAkey?rlkey=k1&dl=1";
    let page = file(
        download,
        "application/zip",
        "attachment; filename=\"Field trip.zip\"; filename*=UTF-8''Field%20trip.zip",
        "PK",
    );
    let (base, found) = extract(page, "/scl/fo/abc123/AAkey?rlkey=k1&dl=0").await;
    let found = found.expect("zip");
    assert_eq!(found.name, "Field trip.zip");
    assert_eq!(found.url.as_str(), format!("{base}{download}"));
}

#[tokio::test]
async fn the_link_names_the_file_when_the_reply_does_not() {
    let page = Page::new("/s/abc123/My%20clip.mp4?dl=1", "application/binary", "x");
    let (_, found) = extract(page, "/s/abc123/My%20clip.mp4").await;
    assert_eq!(found.expect("file").name, "My clip.mp4");
}

#[tokio::test]
async fn a_shared_web_page_is_a_file_too() {
    let page = file(
        "/s/abc123/index.html?dl=1",
        HTML,
        "attachment; filename=\"index.html\"",
        GONE,
    );
    let (_, found) = extract(page, "/s/abc123/index.html").await;
    assert_eq!(found.expect("file").name, "index.html");
}

#[tokio::test]
async fn links_that_lead_to_no_file() {
    let path = "/scl/fi/abc123/a.pdf?rlkey=k1&dl=1";
    let link = "/scl/fi/abc123/a.pdf?rlkey=k1";

    let (_, deleted) = extract(Page::new(path, HTML, GONE), link).await;
    let err = deleted.expect_err("deleted");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");

    let (_, locked) = extract(Page::new(path, HTML, PASSWORD), link).await;
    let err = locked.expect_err("password");
    assert_eq!(
        err.to_string(),
        "the site refused: this Dropbox link is protected by a password"
    );

    let (_, missing) = extract(Page::new("/other", HTML, ""), link).await;
    let err = missing.expect_err("404");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
}
