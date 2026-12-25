//! Google Drive links through the registry, against a local server.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::FileInfo};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

const FILE_ID: &str = "1SampleSampleSampleSampleSample001";
const CONFIRM: &str = include_str!("fixtures/gdrive-confirm.html");
const QUOTA: &str = include_str!("fixtures/gdrive-quota.html");

const HTML: &str = "text/html; charset=utf-8";
const FIRST: &str = "/download?id=1SampleSampleSampleSampleSample001&export=download";
const CONFIRMED: &str = "/download?id=1SampleSampleSampleSampleSample001&export=download\
                         &confirm=t&uuid=00000000-0000-4000-8000-000000000001";

/// A page that arrives as a file. The local server writes the content type
/// into the reply head as it is, so a second header can follow it.
fn file(path: &str, disposition: &str, body: &str) -> Page {
    let head = format!("application/octet-stream\r\nContent-Disposition: {disposition}");
    Page::new(path, &head, body)
}

/// The virus-scan page with its form pointing at the server it came from.
fn confirm_page() -> String {
    CONFIRM.replace("https://drive.usercontent.google.com", "")
}

async fn extract(pages: Vec<Page>, link: &str) -> (String, Result<FileInfo, ExtractError>) {
    let base = serve_pages(pages).await;
    let mut patches = PatchSet::new();
    patches.set("gdrive", "download_url", format!("{base}/download").into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    let url = Url::parse(link).expect("url");
    let registry = allmedia_extractors::registry();
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("gdrive"));
    let result = registry.extract(&cx, &url).await.map(|found| match found {
        Extraction::File(file) => *file,
        other => panic!("expected a file, got {other:?}"),
    });
    (base, result)
}

fn view_link() -> String {
    format!("https://drive.google.com/file/d/{FILE_ID}/view?usp=sharing")
}

#[tokio::test]
async fn a_small_file_is_handed_back_at_once() {
    let disposition = "attachment; filename=\"notes?.txt\"; filename*=UTF-8''notes%C3%A9.txt";
    let (base, found) = extract(vec![file(FIRST, disposition, "hello")], &view_link()).await;
    let found = found.expect("file");
    assert_eq!(found.extractor, "gdrive");
    assert_eq!(found.name, "notesé.txt");
    assert_eq!(found.url.as_str(), format!("{base}{FIRST}"));
    assert_eq!(found.webpage_url.as_str(), view_link());
    assert_eq!(found.size, Some(5));
    assert!(found.http_headers.is_empty());
}

#[tokio::test]
async fn a_large_file_is_found_behind_the_virus_scan_page() {
    let pages = vec![
        Page::new(FIRST, HTML, confirm_page()),
        file(
            CONFIRMED,
            "attachment; filename=\"Field notes & maps.tar.gz\"",
            "a large file",
        ),
    ];
    let (base, found) = extract(pages, &view_link()).await;
    let found = found.expect("file");
    assert_eq!(found.name, "Field notes & maps.tar.gz");
    assert_eq!(found.url.as_str(), format!("{base}{CONFIRMED}"));
    assert_eq!(found.size, Some(12));
}

#[tokio::test]
async fn the_name_on_the_page_fills_in_for_a_missing_one() {
    let pages = vec![
        Page::new(FIRST, HTML, confirm_page()),
        file(CONFIRMED, "attachment", "x"),
    ];
    let found = extract(pages, &view_link()).await.1.expect("file");
    assert_eq!(found.name, "Field notes & maps.tar.gz");
}

#[tokio::test]
async fn a_used_up_quota_is_not_mistaken_for_the_file() {
    let direct = vec![Page::new(FIRST, HTML, QUOTA)];
    let after_confirming = vec![
        Page::new(FIRST, HTML, confirm_page()),
        Page::new(CONFIRMED, HTML, QUOTA),
    ];
    for pages in [direct, after_confirming] {
        let err = extract(pages, &view_link()).await.1.expect_err("quota");
        assert!(matches!(err, ExtractError::Refused(_)), "{err:?}");
        assert!(err.to_string().contains("download limit"), "{err}");
    }
}

#[tokio::test]
async fn missing_files_and_folders() {
    let err = extract(vec![], &view_link()).await.1.expect_err("missing");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");

    let folder = format!("https://drive.google.com/drive/folders/{FILE_ID}");
    let err = extract(vec![], &folder).await.1.expect_err("folder");
    assert_eq!(err.to_string(), "Google Drive folders aren't supported yet");
}

/// A private file redirects to the sign-in page. The local server can't
/// redirect, so here the server itself plays the sign-in host.
#[tokio::test]
async fn a_private_file_leads_to_the_sign_in_page() {
    let base = serve_pages(vec![Page::new(FIRST, HTML, "<title>Sign in</title>")]).await;
    let mut patches = PatchSet::new();
    patches.set("gdrive", "download_url", format!("{base}/download").into());
    patches.set("gdrive", "sign_in_host", "127.0.0.1".into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    let url = Url::parse(&view_link()).expect("url");
    let err = allmedia_extractors::registry()
        .extract(&cx, &url)
        .await
        .expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err:?}");
}
