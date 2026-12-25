//! OneDrive and SharePoint links through the registry, against local stand-ins.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use serde_json::json;

const LINK: &str = "https://1drv.ms/u/s!abc";
/// `LINK` as the shares API takes it.
const ITEM_PATH: &str = "/shares/u!aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM/driveItem";
const TOKEN: &str = r#"{"authScheme": "badger", "token": "invented"}"#;

async fn extract(patches: PatchSet, link: &str) -> Result<Extraction, ExtractError> {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(link).expect("url"))
        .await
}

async fn personal(token: &str, item: Option<&str>) -> Result<Extraction, ExtractError> {
    let mut pages = vec![Page::new("/token", "application/json", token)];
    pages.extend(item.map(|item| Page::new(ITEM_PATH, "application/json", item)));
    let base = serve_pages(pages).await;
    let mut patches = PatchSet::new();
    patches.set("onedrive", "token_url", json!(format!("{base}/token")));
    patches.set("onedrive", "api_base", json!(base));
    extract(patches, LINK).await
}

#[tokio::test]
async fn a_personal_share_is_a_file() {
    let got = personal(TOKEN, Some(include_str!("fixtures/onedrive-item.json"))).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.extractor, "onedrive");
    assert_eq!(file.name, "Holiday plan.ts");
    assert_eq!(file.size, Some(469_857_120));
    assert_eq!(file.webpage_url.as_str(), LINK);
}

#[tokio::test]
async fn personal_refusals() {
    let got = personal(TOKEN, None).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    let got = personal(TOKEN, Some(r#"{"name": "Trip", "folder": {}}"#)).await;
    assert!(
        matches!(got, Err(ExtractError::NotSupported("OneDrive folders"))),
        "{got:?}"
    );

    let got = personal("{}", None).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
}

#[tokio::test]
async fn a_sharepoint_share_is_a_file() {
    let mut config = ServerConfig::new(5000);
    config.content_disposition = Some(
        "attachment;filename*=utf-8''Yearly%20report%2Epdf;filename=\"Yearly report.pdf\"".into(),
    );
    let server = serve(config).await;
    let path = "/sites/team/_layouts/15/download.aspx?share=EToken";
    *server.state.valid_path.lock().expect("lock") = path.into();
    let mut patches = PatchSet::new();
    patches.set("onedrive", "sharepoint_base", json!(server.base));

    let got = extract(
        patches.clone(),
        "https://t.sharepoint.com/:b:/s/team/EToken?e=x",
    )
    .await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "Yearly report.pdf");
    assert_eq!(file.size, Some(5000));
    assert_eq!(file.url, server.url_for(path));

    // Any other share gets 403 from this server.
    let got = extract(patches, "https://t.sharepoint.com/:b:/s/team/EOther").await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");
}

#[tokio::test]
async fn a_sign_in_page_is_not_a_file() {
    let page = Page::new(
        "/sites/team/_layouts/15/download.aspx?share=EToken",
        "text/html; charset=utf-8",
        "<html><title>Sign in to your account</title></html>",
    );
    let mut patches = PatchSet::new();
    let base = serve_pages(vec![page]).await;
    patches.set("onedrive", "sharepoint_base", json!(base));
    let got = extract(patches, "https://t.sharepoint.com/:b:/s/team/EToken").await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");
}
