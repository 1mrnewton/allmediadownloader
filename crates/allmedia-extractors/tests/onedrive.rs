//! OneDrive and SharePoint links through the registry, against local stand-ins.

use std::sync::Arc;

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{Playlist, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages, serve_pages_logged};
use serde_json::{Value, json};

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
    personal_from(&serve_pages(pages).await, LINK).await
}

/// Extracts a personal share with the API under `base`.
async fn personal_from(base: &str, link: &str) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("onedrive", "token_url", json!(format!("{base}/token")));
    patches.set("onedrive", "api_base", json!(base));
    extract(patches, link).await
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

    let got = personal(
        TOKEN,
        Some(r#"{"name": "Notes", "package": {}, "folder": {}}"#),
    )
    .await;
    assert!(
        matches!(got, Err(ExtractError::NotSupported("OneNote notebooks"))),
        "{got:?}"
    );

    let got = personal("{}", None).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
}

const FOLDER: &str = include_str!("fixtures/onedrive-folder.json");
const LIST: &str = include_str!("fixtures/onedrive-folder-list.json");
const DRIVE: &str = "0123456789ABCDEF";
/// The shared folder in `FOLDER`, and the one in `LIST`.
const TOP: &str = "0123456789ABCDEF!105";
const SUB: &str = "0123456789ABCDEF!s00000000000000000000000000000001";

fn children_path(folder: &str) -> String {
    format!(
        "/drives/{DRIVE}/items/{folder}/children?%24top=1000\
         &%24select=id%2Cname%2Cfile%2Cfolder%2Cpackage%2CremoteItem"
    )
}

fn reply(path: &str, body: &str) -> Page {
    Page::new(path, "application/json", body)
}

/// One page of a list, with files numbered from `from`.
fn files(path: &str, from: usize, count: usize, next: Option<&str>) -> Page {
    let files: Vec<Value> = (from..from + count)
        .map(|n| json!({"id": format!("{DRIVE}!{n}"), "file": {}}))
        .collect();
    let mut list = json!({"value": files});
    if let Some(next) = next {
        list["@odata.nextLink"] = json!(next);
    }
    reply(path, &list.to_string())
}

/// `LINK`'s share is a folder, and `pages` are the lists.
async fn folder(pages: Vec<Page>) -> Result<Playlist, ExtractError> {
    let mut all = vec![reply("/token", TOKEN), reply(ITEM_PATH, FOLDER)];
    all.extend(pages);
    match personal_from(&serve_pages(all).await, LINK).await? {
        Extraction::Playlist(list) => Ok(list),
        other => panic!("expected a list: {other:?}"),
    }
}

fn links(list: &Playlist) -> Vec<String> {
    list.entries
        .iter()
        .map(|entry| match entry {
            PlaylistEntry::Url { url, .. } => url.to_string(),
            PlaylistEntry::Media(_) => panic!("expected links"),
        })
        .collect()
}

/// What the list calls its files.
fn names(list: &Playlist) -> Vec<&str> {
    list.entries
        .iter()
        .map(|entry| match entry {
            PlaylistEntry::Url { title, .. } => title.as_deref().unwrap_or("?"),
            PlaylistEntry::Media(_) => panic!("expected links"),
        })
        .collect()
}

#[tokio::test]
async fn a_shared_folder_with_files_and_a_folder() {
    let list = folder(vec![
        reply(&children_path(TOP), LIST),
        files(&children_path(SUB), 7, 1, None),
    ])
    .await
    .expect("list");
    assert_eq!(list.extractor, "onedrive");
    assert_eq!(list.id, TOP);
    assert_eq!(list.webpage_url.as_str(), LINK);
    assert_eq!(
        list.title.as_deref(),
        Some("Field notes (without notebooks and shortcuts)")
    );
    // Each one leads to the share and says which file of it is meant.
    let entry = |id: &str| {
        format!(
            "https://onedrive.live.com/?cid={DRIVE}&id={DRIVE}%21{id}\
             &redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM%3D"
        )
    };
    assert_eq!(
        links(&list),
        [
            entry("s00000000000000000000000000000002"),
            entry("s00000000000000000000000000000003"),
            entry("7"),
        ]
    );
    // One without a name is no reason to do without the list.
    assert_eq!(names(&list), ["Übung 1 & 2.txt", "map.txt", "?"]);
}

#[tokio::test]
async fn an_entry_of_a_folder_is_a_file() {
    let id = "0123456789ABCDEF!s00000000000000000000000000000002";
    let item_path = format!("/drives/{DRIVE}/items/{id}");
    let server = serve_pages_logged(vec![
        reply("/token", TOKEN),
        reply(ITEM_PATH, FOLDER),
        reply(&children_path(TOP), LIST),
        files(&children_path(SUB), 7, 1, None),
        reply(&item_path, include_str!("fixtures/onedrive-item.json")),
    ])
    .await;
    let got = personal_from(&server.base, LINK).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    let link = &links(&list)[0];
    let url = Url::parse(link).expect("url");
    let registry = allmedia_extractors::registry();
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("onedrive"));

    let got = personal_from(&server.base, link).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "Holiday plan.ts");
    assert_eq!(file.webpage_url.as_str(), link);
    // The share is opened first, by the same visitor.
    assert_eq!(server.requests_to(ITEM_PATH).len(), 2);
    for path in [ITEM_PATH, &item_path] {
        let last = server.requests_to(path).pop().expect("request");
        assert_eq!(last.header("authorization"), Some("Badger invented"));
        assert_eq!(last.header("prefer"), Some("autoredeem"));
    }

    // A folder inside, as its address reads in a browser.
    let inside = "https://onedrive.live.com/?id=0123456789ABCDEF%21s2\
                  &redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM";
    let got = personal_from(&server.base, inside).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

/// The address a browser shows for a share has an id too, that of the share.
#[tokio::test]
async fn an_id_of_the_share_itself_asks_no_more() {
    let link = |id: &str| {
        format!(
            "https://onedrive.live.com/?cid={DRIVE}&id={DRIVE}%21{id}\
             &redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM"
        )
    };
    let got = personal_from(
        &serve_pages(vec![
            reply("/token", TOKEN),
            reply(ITEM_PATH, include_str!("fixtures/onedrive-item.json")),
        ])
        .await,
        &link("sabc"),
    )
    .await;
    assert!(matches!(got, Ok(Extraction::File(_))), "{got:?}");

    let base = serve_pages(vec![
        reply("/token", TOKEN),
        reply(ITEM_PATH, FOLDER),
        files(&children_path(TOP), 0, 2, None),
    ])
    .await;
    let got = personal_from(&base, &link("105")).await;
    assert!(matches!(got, Ok(Extraction::Playlist(_))), "{got:?}");
}

/// Needs a cookie from the share link, which the client doesn't keep.
#[tokio::test]
async fn sharepoint_folders_are_not_there_yet() {
    let link = "https://sample.sharepoint.com/:f:/s/team/EToken";
    let got = extract(PatchSet::new(), link).await;
    assert!(
        matches!(got, Err(ExtractError::NotSupported("SharePoint folders"))),
        "{got:?}"
    );
}

#[tokio::test]
async fn a_folder_on_several_pages() {
    let top = children_path(TOP);
    let list = folder(vec![
        files(&top, 0, 200, Some("/next?%24skiptoken=1")),
        files(
            "/next?%24skiptoken=1",
            200,
            200,
            Some("/next?%24skiptoken=2"),
        ),
        files("/next?%24skiptoken=2", 400, 50, None),
    ])
    .await
    .expect("list");
    assert_eq!(list.entries.len(), 450);
    assert_eq!(list.title.as_deref(), Some("Field notes"));

    // The visitor's token goes to no other host.
    let away = files(&top, 0, 200, Some("https://elsewhere.example/next"));
    let got = folder(vec![away]).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
}

#[tokio::test]
async fn a_folder_with_too_many_files_is_cut_and_says_so() {
    let list = folder(vec![
        files(&children_path(TOP), 0, 600, Some("/next?1")),
        files("/next?1", 600, 600, Some("/next?2")),
    ])
    .await
    .expect("list");
    assert_eq!(list.entries.len(), 1000);
    assert_eq!(
        list.title.as_deref(),
        Some("Field notes (first 1000 files)")
    );
}

#[tokio::test]
async fn folders_without_a_list() {
    let got = folder(vec![files(&children_path(TOP), 0, 0, None)]).await;
    assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");
    let got = folder(vec![reply(&children_path(TOP), "{}")]).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");

    let refused = async |status: u16, code: &str, message: &str| {
        let error = json!({"error": {"code": code, "message": message}});
        let page = reply(ITEM_PATH, &error.to_string()).with_status(status);
        let base = serve_pages(vec![reply("/token", TOKEN), page]).await;
        personal_from(&base, LINK).await.expect_err("refusal")
    };
    let gone = "Requested sharing link could not be found";
    let err = refused(404, "itemNotFound", gone).await;
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
    let err = refused(403, "accessDenied", "Access denied").await;
    assert!(matches!(err, ExtractError::LoginRequired), "{err:?}");
    let err = refused(403, "accessDenied", "This link needs a Password").await;
    assert!(
        matches!(&err, ExtractError::Refused(why) if why.contains("password")),
        "{err:?}"
    );
    let err = refused(401, "unauthenticated", "").await;
    assert!(matches!(err, ExtractError::Parse { .. }), "{err:?}");
    let err = refused(429, "activityLimitReached", "").await;
    assert!(matches!(err, ExtractError::RateLimited), "{err:?}");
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
