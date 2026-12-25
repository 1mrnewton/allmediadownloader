//! The X extractor end to end through the registry, against a local server
//! standing in for the site's API. Nothing here leaves this machine.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages};

const VIDEO: &str = include_str!("fixtures/x-video.json");

/// A context whose X requests go to `base` instead of the site, with a
/// query short enough to serve by its exact address.
fn cx(base: &str) -> ExtractCx {
    let mut patches = PatchSet::new();
    for (name, value) in [
        ("api_base", base),
        ("query_id", "TestQuery"),
        ("operation", "PostById"),
        ("variables", r#"{"tweetId":"{id}"}"#),
        ("features", "{}"),
        ("field_toggles", "{}"),
    ] {
        patches.set("x", name, value.into());
    }
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches))
}

/// The address the extractor asks for post `id` at, under those patches.
fn query_path(id: &str) -> String {
    let mut url = Url::parse("http://localhost/graphql/TestQuery/PostById").expect("url");
    url.query_pairs_mut()
        .append_pair("variables", &format!(r#"{{"tweetId":"{id}"}}"#))
        .append_pair("features", "{}")
        .append_pair("fieldToggles", "{}");
    format!("{}?{}", url.path(), url.query().expect("query"))
}

/// A stand-in API: hands out a guest token and answers the post query for
/// each `(post id, reply)`. Returns its base address.
async fn api(replies: &[(&str, &str)]) -> String {
    let mut pages = vec![Page::new(
        "/1.1/guest/activate.json",
        "application/json",
        r#"{"guest_token":"1700000000000000999"}"#,
    )];
    for (id, reply) in replies {
        pages.push(Page::new(&query_path(id), "application/json", *reply));
    }
    serve_pages(pages).await
}

fn url(s: &str) -> Url {
    Url::parse(s).expect("url")
}

#[tokio::test]
async fn a_video_post_through_the_registry() {
    let base = api(&[("1700000000000000001", VIDEO)]).await;
    let (cx, registry) = (cx(&base), allmedia_extractors::registry());
    let link = url("https://x.com/sample_creator/status/1700000000000000001?s=20");
    assert_eq!(registry.find(&link).map(|e| e.id()), Some("x"));

    let Extraction::Media(info) = registry.extract(&cx, &link).await.expect("extract") else {
        panic!("expected media");
    };
    assert_eq!(info.extractor, "x");
    assert_eq!(info.id, "1700000000000000001");
    assert_eq!(info.title, "Morning walk by the lagoon & back 🌅🌅");
    assert_eq!(info.duration_ms, Some(15_488));
    let ids: Vec<&str> = info.formats.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["hls", "http-288", "http-832", "http-2176"]);

    // The same post by its other addresses, and read a second time: the
    // same media with the same format ids.
    for other in [
        "https://twitter.com/i/web/status/1700000000000000001",
        "https://mobile.twitter.com/someone_else/status/1700000000000000001/video/1",
        "https://x.com/sample_creator/status/1700000000000000001?s=20",
    ] {
        let again = registry.extract(&cx, &url(other)).await.expect(other);
        assert_eq!(again, Extraction::Media(info.clone()), "{other}");
    }
}
