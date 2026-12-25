//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test pinterest_live -- --ignored`.
//! A handful of requests; don't run it in a loop.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Selection, Selector, Url};
use allmedia_net::{Net, NetConfig, StatusCode};

/// A video by a public institution's own account.
const VIDEO: &str = "https://www.pinterest.com/pin/142567144447870085/";
/// A code that leads nowhere: the redirects end on the front page.
const DEAD_SHORT_LINK: &str = "https://pin.it/zzzzzzzzz";

#[tokio::test]
#[ignore = "talks to pinterest.com"]
async fn public_video_and_its_file() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();
    let url = Url::parse(VIDEO).expect("url");
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("pinterest"));

    let Extraction::Media(info) = registry.extract(&cx, &url).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.id, "142567144447870085");
    assert!(!info.title.is_empty());
    assert!(info.duration_ms.is_some_and(|d| d > 0));

    let Some(Selection::Single(best)) = Selector::parse("b")
        .expect("selector")
        .select(&info.formats, info.duration_ms)
    else {
        panic!("no single best format");
    };
    let response = cx
        .get(&best.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);

    let short = Url::parse(DEAD_SHORT_LINK).expect("url");
    let err = registry.extract(&cx, &short).await.expect_err("dead link");
    assert!(matches!(err, ExtractError::NotFound), "{err}");
}
