//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test instagram_live -- --ignored --nocapture`.
//!
//! One request for the post's page and two for the first bytes of its files.
//! The site is quick to turn anonymous visitors away: run this once, never
//! in a loop, and not again for a while after a refusal.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Selection, Selector, Url};
use allmedia_net::{Net, NetConfig, RetryPolicy, StatusCode};

/// A public reel of the site's own account.
const REEL: &str = "https://www.instagram.com/reel/Chunk8-jurw/";

#[tokio::test]
#[ignore = "talks to instagram.com"]
async fn public_reel_and_its_file() {
    // One try per request: a refusal is an answer, not something to repeat.
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(REEL).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("instagram"));

    let info = match registry.extract(&cx, &url).await {
        Ok(Extraction::Media(info)) => info,
        Ok(other) => panic!("expected one video, got {other:?}"),
        // Not a fault in the extractor, and still not a pass: the day's
        // answer is in the message.
        Err(
            e
            @ (ExtractError::RateLimited | ExtractError::LoginRequired | ExtractError::Refused(_)),
        ) => panic!("the site turned this anonymous visitor away today: {e} ({e:?})"),
        // The same view is served for a request the site does not take
        // for a browser's, so look at the request before the post.
        Err(e @ ExtractError::NotFound) => {
            panic!("the site showed its \"not available\" view for a post that exists: {e}")
        }
        Err(e) => panic!("extract: {e} ({e:?})"),
    };
    println!("{info:#?}");
    assert_eq!(info.id, "Chunk8-jurw");
    assert!(!info.title.is_empty());
    assert_eq!(
        info.webpage_url.as_str(),
        "https://www.instagram.com/reel/Chunk8-jurw/"
    );
    assert!(info.duration_ms.is_some_and(|d| d > 0));
    assert_eq!(
        info.uploader.as_ref().and_then(|u| u.id.as_deref()),
        Some("instagram")
    );
    assert!(!info.thumbnails.is_empty());

    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format in {:?}", info.formats);
    };
    assert!(best.width.is_some() && best.height.is_some(), "{best:?}");

    // The direct file, and the encodings of the page's manifest: larger ones
    // and no two under one id.
    for f in &info.formats {
        println!(
            "{} {:?}x{:?} {:?} bytes",
            f.id, f.width, f.height, f.filesize
        );
    }
    assert!(info.formats.len() > 1, "{:?}", info.formats);
    let mut ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), info.formats.len());
    let Some(Selection::Single(largest)) = Selector::parse("bv")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no encoding of the manifest in {:?}", info.formats);
    };
    assert_eq!((largest.width, largest.height), (Some(720), Some(1280)));

    // The first 100 bytes, with the headers the extractor said are needed.
    for format in [best, largest] {
        let headers: Vec<(&str, &str)> = info
            .http_headers
            .iter()
            .chain(&format.http_headers)
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain([("Range", "bytes=0-99")])
            .collect();
        let response = cx.get(&format.url, &headers).await.expect("file");
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        // The manifest's size is the whole file's.
        if let Some(size) = format.filesize {
            let range = response.headers()["content-range"].to_str().expect("text");
            assert_eq!(range, format!("bytes 0-99/{size}"));
        }
    }
}
