//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test x_live -- --ignored`.
//! The test makes ten requests; don't run it in a loop, and stop at once
//! if it reports a rate limit.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selection, Selector, Url,
    types::{Format, FormatKind, PlaylistEntry, Protocol},
};
use allmedia_net::{Net, NetConfig, RetryPolicy, StatusCode};

/// A public post with one video.
const VIDEO: &str = "https://x.com/historyinmemes/status/1790637656616943991";
/// A post with four pictures, made by the site's own API demo account.
const PICTURES: &str = "https://twitter.com/FloodSocial/status/861627479294746624";

#[tokio::test]
#[ignore = "talks to x.com"]
async fn public_video_its_file_and_a_picture_post() {
    // One try per request: a refusal is reported, not argued with.
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("x"));

    let info = match registry.extract(&cx, &url).await {
        Ok(Extraction::Media(info)) => info,
        Ok(other) => panic!("expected media, got {other:?}"),
        // The site turning guests away is its answer for the day, and says
        // nothing about the code; anything else is a failure.
        Err(e @ (ExtractError::RateLimited | ExtractError::LoginRequired)) => {
            panic!("X refused the anonymous request today: {e:?}")
        }
        Err(e) => panic!("extract: {e:?}"),
    };
    assert!(info.id.starts_with("1790637656616943991-"), "{}", info.id);
    assert!(!info.title.is_empty());
    assert!(!info.title.contains("t.co/"), "{}", info.title);
    assert!(info.duration_ms.is_some_and(|d| d > 0));
    assert_eq!(
        info.uploader.as_ref().and_then(|u| u.id.as_deref()),
        Some("historyinmemes")
    );
    assert!(info.timestamp.is_some_and(|t| t > 1_700_000_000));
    assert!(info.best_thumbnail().is_some());

    // The stream has the files' sizes and the sound apart.
    let (files, streams): (Vec<&Format>, Vec<&Format>) = info
        .formats
        .iter()
        .partition(|f| f.protocol == Protocol::Http);
    assert!(files.len() > 1, "{files:?}");
    assert!(!streams.is_empty());
    assert!(
        streams.iter().all(|f| f.kind == FormatKind::AudioOnly),
        "{streams:?}"
    );
    let bitrates: Vec<_> = streams.iter().map(|f| f.tbr_kbps).collect();
    assert_eq!(bitrates, [32, 64, 128].map(Some));
    for file in &files {
        assert!(file.width.is_some() && file.height.is_some(), "{file:?}");
        assert!(file.tbr_kbps.is_some(), "{file:?}");
        assert!(file.filesize.is_some(), "{file:?}");
    }

    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format");
    };
    assert_eq!(Some(&best), files.last());
    // The first 100 bytes, with the headers the extractor said are needed
    // (none: the file links are open).
    let headers: Vec<(&str, &str)> = info
        .http_headers
        .iter()
        .chain(&best.http_headers)
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain([("Range", "bytes=0-99")])
        .collect();
    let response = cx.get(&best.url, &headers).await.expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    // `bytes 0-99/1404023`: the size it was listed with.
    let range = response.headers()["content-range"].to_str().expect("text");
    let total = range.rsplit('/').next().and_then(|n| n.parse().ok());
    assert_eq!(total, best.filesize, "{range}");
    drop(response);

    // Several pictures: a playlist of direct links at original size.
    let url = Url::parse(PICTURES).expect("url");
    let Extraction::Playlist(list) = registry.extract(&cx, &url).await.expect("pictures") else {
        panic!("expected a playlist");
    };
    assert_eq!(list.id, "861627479294746624");
    assert_eq!(list.entries.len(), 4);
    for entry in &list.entries {
        let PlaylistEntry::Url { url, .. } = entry else {
            panic!("expected a link, got {entry:?}");
        };
        assert_eq!(url.host_str(), Some("pbs.twimg.com"));
        assert_eq!(url.query(), Some("name=orig"));
    }
}
