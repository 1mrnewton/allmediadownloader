//! MediaFire links through the registry, against a local stand-in.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};
use serde_json::json;

const LINK: &str = "https://www.mediafire.com/file/abcde12345fghij/notes/file";

async fn extract(link: &str, page: &str) -> Result<Extraction, ExtractError> {
    let page = Page::new("/file/abcde12345fghij", "text/html; charset=UTF-8", page);
    let mut patches = PatchSet::new();
    patches.set("mediafire", "base", json!(serve_pages(vec![page]).await));
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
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
            Page::redirect("/file/abcde12345fghij", &to),
            Page::new(
                &to,
                "text/html",
                include_str!("fixtures/mediafire-blocked.html"),
            )
            .with_status(404),
        ];
        let mut patches = PatchSet::new();
        patches.set("mediafire", "base", json!(serve_pages(pages).await));
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
            .with_patches(Arc::new(patches));
        let got = allmedia_extractors::registry()
            .extract(&cx, &Url::parse(LINK).expect("url"))
            .await;
        let Err(ExtractError::Refused(why)) = got else {
            panic!("expected a refusal: {got:?}");
        };
        assert!(why.contains(reason), "{number}: {why}");
    }
}
