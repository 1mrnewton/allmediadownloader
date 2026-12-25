//! The Pinterest extractor end to end, against a local server.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Selection, Selector, Url, types::Protocol,
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

/// The path a pin's data is asked on.
fn resource(id: &str) -> String {
    format!(
        "/resource/PinResource/get/?data=%7B%22options%22%3A%7B%22field_set_key%22%3A%22test_fields%22%2C%22id%22%3A%22{id}%22%7D%7D"
    )
}

async fn extract(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

#[tokio::test]
async fn pins_through_the_registry() {
    let page = |id: &str, body: &str| Page::new(&resource(id), "application/json", body);
    let signed_out = r#"{"resource_response":{"error":{"http_status":401},"data":null}}"#;
    let base = serve_pages(vec![
        page("1", include_str!("fixtures/pinterest-video.json")),
        page("2", include_str!("fixtures/pinterest-picture.json")),
        page("3", include_str!("fixtures/pinterest-story.json")),
        page("4", include_str!("fixtures/pinterest-not-found.json")),
        page("5", signed_out),
    ])
    .await;
    let mut patches = PatchSet::new();
    patches.set("pinterest", "api_base", base.into());
    patches.set("pinterest", "field_set", "test_fields".into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));

    let Ok(Extraction::Media(info)) = extract(&cx, "https://www.pinterest.com/pin/1/").await else {
        panic!("expected media");
    };
    assert_eq!(info.extractor, "pinterest");
    let selector = Selector::parse("b").expect("selector");
    assert!(matches!(
        selector.select(&info.formats, info.duration_ms),
        Some(Selection::Single(f)) if f.id == "v_720p" && f.protocol == Protocol::Http
    ));

    // A country's own domain and a link with the title in it.
    assert!(matches!(
        extract(&cx, "https://www.pinterest.co.uk/pin/paper-boat--2/").await,
        Ok(Extraction::File(file)) if file.name == "Paper boat.png"
    ));
    assert!(matches!(
        extract(&cx, "https://pinterest.com/pin/3").await,
        Ok(Extraction::Playlist(list)) if list.entries.len() == 3
    ));

    // 4 says so in the reply, 6 with the HTTP status.
    for id in ["4", "6"] {
        let link = format!("https://www.pinterest.com/pin/{id}/");
        assert!(matches!(
            extract(&cx, &link).await,
            Err(ExtractError::NotFound)
        ));
    }
    // Nothing is asked for these, the site doesn't resolve them.
    assert!(matches!(
        extract(&cx, "https://www.pinterest.com/pin/e1_AbC/").await,
        Err(ExtractError::NotSupported(_))
    ));
    assert!(matches!(
        extract(&cx, "https://www.pinterest.com/pin/5/").await,
        Err(ExtractError::LoginRequired)
    ));
}
