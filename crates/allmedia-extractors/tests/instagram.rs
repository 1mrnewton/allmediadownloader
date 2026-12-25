//! The Instagram extractor end to end, against a local server: the link is
//! routed by the registry, and both requests go to the address in the patch set.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

const PAGE: &str = include_str!("fixtures/instagram-post.html");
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
