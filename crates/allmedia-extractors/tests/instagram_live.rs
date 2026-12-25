//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test instagram_live -- --ignored --nocapture`.
//!
//! Two posts, half a minute apart: for each its page, and the first bytes of
//! two of its files.
//! The site is quick to turn anonymous visitors away: run this once, never
//! in a loop, and not again for a while after a refusal.

use std::time::Duration;

use allmedia_extract::{
    DEFAULT_SELECTOR, ExtractCx, ExtractError, Extraction, Selection, Selector, Url,
    types::{Format, FormatKind, MediaInfo},
};
use allmedia_net::{Net, NetConfig, RetryPolicy, StatusCode};

/// A public reel of the site's own account. It has no sound.
const REEL: &str = "https://www.instagram.com/reel/Chunk8-jurw/";
/// A public reel with sound. Its direct file and the manifest's largest
/// encoding share a path and are two files.
const REEL_WITH_SOUND: &str = "https://www.instagram.com/reel/CDUMkliABpa/";

/// The one video of the post at `link`.
async fn video(cx: &ExtractCx, link: &str) -> MediaInfo {
    let registry = allmedia_extractors::registry();
    let url = Url::parse(link).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("instagram"));

    let info = match registry.extract(cx, &url).await {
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
    println!("{}", info.id);
    for f in &info.formats {
        println!(
            "  {} {:?} {:?}x{:?} {:?} bytes",
            f.id, f.kind, f.width, f.height, f.filesize
        );
    }
    // The direct file and the encodings of the manifest, no two under one id.
    assert!(info.formats.len() > 1, "{:?}", info.formats);
    let mut ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), info.formats.len());
    *info
}

fn pick<'a>(info: &'a MediaInfo, selector: &str) -> &'a Format {
    let selector = Selector::parse(selector).expect("selector");
    match selector.select(&info.formats, info.duration_ms) {
        Some(Selection::Single(format)) => format,
        other => panic!("no single format: {other:?}"),
    }
}

/// Compares what is listed for a file with the file: its size, and the
/// tracks its header names. Returns the size.
async fn check_file(cx: &ExtractCx, info: &MediaInfo, format: &Format) -> u64 {
    // With the headers the extractor said are needed.
    let headers: Vec<(&str, &str)> = info
        .http_headers
        .iter()
        .chain(&format.http_headers)
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain([("Range", "bytes=0-65535")])
        .collect();
    let response = cx.get(&format.url, &headers).await.expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let range = response.headers()["content-range"].to_str().expect("text");
    let size: u64 = range
        .rsplit('/')
        .next()
        .and_then(|total| total.parse().ok())
        .expect("a total size");
    let head = response.bytes().await.expect("first bytes");
    // A track's handler box says what the track holds.
    let has = |handler: &[u8]| {
        head.windows(16)
            .any(|w| w.starts_with(b"hdlr") && w.ends_with(handler))
    };
    let (picture, sound) = (has(b"vide"), has(b"soun"));
    println!(
        "  {}: {size} bytes, picture {picture}, sound {sound}",
        format.id
    );
    if let Some(listed) = format.filesize {
        assert_eq!(listed, size, "{}", format.id);
    }
    assert!(picture, "{}", format.id);
    assert_eq!(sound, format.kind.has_audio(), "{}", format.id);
    size
}

#[tokio::test]
#[ignore = "talks to instagram.com"]
async fn public_reels_and_their_files() {
    // One try per request: a refusal is an answer, not something to repeat.
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));

    let info = video(&cx, REEL).await;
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
    // Without any sound the direct file is one of the silent ones, and not
    // the largest.
    let direct = info.formats.iter().find(|f| f.id == "video");
    let direct = direct.expect("the direct file");
    assert_eq!(direct.kind, FormatKind::VideoOnly);
    assert!(
        direct.width.is_some() && direct.height.is_some(),
        "{direct:?}"
    );
    let largest = pick(&info, DEFAULT_SELECTOR);
    assert_eq!((largest.width, largest.height), (Some(720), Some(1280)));
    check_file(&cx, &info, direct).await;
    check_file(&cx, &info, largest).await;

    tokio::time::sleep(Duration::from_secs(30)).await;

    let info = video(&cx, REEL_WITH_SOUND).await;
    let (direct, largest) = (pick(&info, "b"), pick(&info, "bv"));
    assert_eq!((largest.width, largest.height), (Some(720), Some(1280)));
    assert!(
        info.formats.iter().any(|f| f.kind == FormatKind::AudioOnly),
        "{:?}",
        info.formats
    );
    let direct_size = check_file(&cx, &info, direct).await;
    let largest_size = check_file(&cx, &info, largest).await;
    assert_ne!(direct_size, largest_size, "two files, whatever their path");
}
