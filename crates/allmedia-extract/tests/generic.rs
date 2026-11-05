//! The generic extractor over real HTTP, against a local server.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Generic, Registry, Selection, Selector, Url,
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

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

    for (path, want) in [
        ("/blog", "no video or audio"),
        ("/data.json", "no video or audio"),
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
