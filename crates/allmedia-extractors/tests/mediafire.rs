//! MediaFire links through the registry, against a local stand-in.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{Playlist, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, serve_pages, serve_pages_logged};
use serde_json::{Value, json};

const LINK: &str = "https://www.mediafire.com/file/abcde12345fghij/notes/file";
const FILE_PATH: &str = "/file/abcde12345fghij";
const BLOCKED: &str = include_str!("fixtures/mediafire-blocked.html");

async fn extract(link: &str, page: &str) -> Result<Extraction, ExtractError> {
    let page = Page::new(FILE_PATH, "text/html; charset=UTF-8", page);
    extract_from(link, serve_pages(vec![page]).await).await
}

/// Extracts `link` with the site's pages under `base`.
async fn extract_from(link: &str, base: String) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("mediafire", "base", json!(base));
    let config = NetConfig {
        retry: RetryPolicy {
            base_delay: Duration::ZERO,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net")).with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &Url::parse(link).expect("url"))
        .await
}

#[tokio::test]
async fn reads_the_link_behind_the_button() {
    for link in [LINK, "https://www.mediafire.com/?abcde12345fghij"] {
        let got = extract(link, include_str!("fixtures/mediafire-file.html")).await;
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!(file.extractor, "mediafire");
        assert_eq!(file.name, "Notes & drafts (final).tar.gz");
        assert_eq!(file.url.host_str(), Some("download1001.mediafire.com"));
        assert_eq!(file.size, None, "the page only shows a rounded size");
        assert_eq!(file.webpage_url.as_str(), link);
    }
}

#[tokio::test]
async fn refusals() {
    let got = extract(LINK, include_str!("fixtures/mediafire-password.html")).await;
    assert!(matches!(got, Err(ExtractError::Refused(_))), "{got:?}");

    let got = extract("https://www.mediafire.com/file/gone5gone5gone5", "").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

const FOLDER: &str = "https://www.mediafire.com/folder/abcde12345fgh/Notes_%26_drafts";
const TOP: &str = "abcde12345fgh";
const SUB: &str = "zyxwv98765utr";
const INFO: &str = include_str!("fixtures/mediafire-folder-info.json");
const FILES: &str = include_str!("fixtures/mediafire-folder-files.json");
const FOLDERS: &str = include_str!("fixtures/mediafire-folder-folders.json");

fn info_path(key: &str) -> String {
    format!("/api/1.5/folder/get_info.php?folder_key={key}&response_format=json")
}

fn chunk_path(key: &str, kind: &str, chunk: usize) -> String {
    format!(
        "/api/1.5/folder/get_content.php?folder_key={key}&content_type={kind}&chunk={chunk}\
         &chunk_size=1000&response_format=json"
    )
}

fn json_page(path: &str, body: &str) -> Page {
    Page::new(path, "application/json", body)
}

/// What the site says about the folder `TOP`.
fn info(files: usize, folders: usize) -> Page {
    let mut info: Value = serde_json::from_str(INFO).expect("json");
    let about = &mut info["response"]["folder_info"];
    about["file_count"] = json!(files.to_string());
    about["folder_count"] = json!(folders.to_string());
    json_page(&info_path(TOP), &info.to_string())
}

/// One reply about the files in `key`, numbered from `from`.
fn files(key: &str, chunk: usize, from: usize, count: usize, more: bool) -> Page {
    let files: Vec<Value> = (from..from + count)
        .map(|n| {
            let link = format!("https://www.mediafire.com/file/{n:015}/{n}.txt/file");
            json!({"quickkey": format!("{n:015}"), "links": {"normal_download": link}})
        })
        .collect();
    let content = json!({"files": files, "more_chunks": if more { "yes" } else { "no" }});
    let reply = json!({"response": {"folder_content": content, "result": "Success"}});
    json_page(&chunk_path(key, "files", chunk), &reply.to_string())
}

/// The site's way to say no.
fn no(path: &str, number: u32, message: &str) -> Page {
    let reply = json!({"response": {"message": message, "error": number, "result": "Error"}});
    json_page(path, &reply.to_string()).with_status(if number == 112 { 404 } else { 403 })
}

async fn list(pages: Vec<Page>) -> Result<Playlist, ExtractError> {
    match extract_from(FOLDER, serve_pages(pages).await).await? {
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
async fn a_folder_with_files_and_a_folder() {
    let server = serve_pages_logged(vec![
        json_page(&info_path(TOP), INFO),
        json_page(&chunk_path(TOP, "files", 1), FILES),
        json_page(&chunk_path(TOP, "folders", 1), FOLDERS),
        files(SUB, 1, 7, 1, false),
    ])
    .await;
    let got = extract_from(FOLDER, server.base.clone()).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    assert_eq!(list.extractor, "mediafire");
    assert_eq!(list.id, TOP);
    assert_eq!(list.title.as_deref(), Some("Notes & drafts"));
    assert_eq!(list.webpage_url.as_str(), FOLDER);
    assert_eq!(
        links(&list),
        [
            "https://www.mediafire.com/file/abcde12345fghij/Notes_%26_drafts_%28final%29.tar.gz/file",
            "https://www.mediafire.com/file/bcdef12345fghij/locked.zip/file",
            "https://www.mediafire.com/file/000000000000007/7.txt/file",
        ]
    );
    assert_eq!(
        names(&list),
        ["Notes & drafts (final).tar.gz", "locked.zip", "?"]
    );
    // The folder inside is said to hold no folders, so nobody asked.
    assert_eq!(server.request_log.lock().expect("log").len(), 4);
}

/// Each entry is a file for the same extractor. One with a password says so
/// when its turn comes.
#[tokio::test]
async fn the_entries_of_a_folder_are_files() {
    let html = "text/html; charset=UTF-8";
    let base = serve_pages(vec![
        info(2, 0),
        json_page(&chunk_path(TOP, "files", 1), FILES),
        Page::new(
            FILE_PATH,
            html,
            include_str!("fixtures/mediafire-file.html"),
        ),
        Page::new(
            "/file/bcdef12345fghij",
            html,
            include_str!("fixtures/mediafire-password.html"),
        ),
    ])
    .await;
    let got = extract_from(FOLDER, base.clone()).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    let links = links(&list);
    let registry = allmedia_extractors::registry();
    for link in &links {
        let url = Url::parse(link).expect("url");
        assert_eq!(registry.find(&url).map(|e| e.id()), Some("mediafire"));
    }
    let got = extract_from(&links[0], base.clone()).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "Notes & drafts (final).tar.gz");
    let got = extract_from(&links[1], base).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("password")),
        "{got:?}"
    );
}

#[tokio::test]
async fn a_folder_in_several_chunks() {
    let list = list(vec![
        info(250, 0),
        files(TOP, 1, 0, 100, true),
        files(TOP, 2, 100, 100, true),
        files(TOP, 3, 200, 50, false),
    ])
    .await
    .expect("list");
    assert_eq!(list.entries.len(), 250);
    assert_eq!(list.title.as_deref(), Some("Notes & drafts"));
    let links = links(&list);
    assert!(links[249].ends_with("/249.txt/file"), "{}", links[249]);
}

#[tokio::test]
async fn a_folder_with_too_many_files_is_cut_and_says_so() {
    let base = serve_pages_logged(vec![
        info(5000, 1),
        files(TOP, 1, 0, 600, true),
        files(TOP, 2, 600, 600, true),
        files(TOP, 3, 1200, 600, true),
    ])
    .await;
    let got = extract_from(FOLDER, base.base.clone()).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    assert_eq!(list.entries.len(), 1000);
    assert_eq!(
        list.title.as_deref(),
        Some("Notes & drafts (first 1000 files)")
    );
    assert!(base.requests_to(&chunk_path(TOP, "files", 3)).is_empty());
    assert!(base.requests_to(&chunk_path(TOP, "folders", 1)).is_empty());
}

#[tokio::test]
async fn folders_without_a_list() {
    let top = info_path(TOP);
    let got = list(vec![info(0, 0)]).await;
    assert!(matches!(got, Err(ExtractError::NoMedia(_))), "{got:?}");

    let got = list(vec![no(&top, 112, "Unknown or invalid FolderKey")]).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    let got = list(vec![no(&top, 114, "Access denied")]).await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");

    let got = list(vec![no(&top, 199, "The password\u{7} is wrong.")]).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why))
            if why == "MediaFire says \"The password is wrong\""),
        "{got:?}"
    );

    let got = list(vec![no(&top, 100, "x").with_status(429)]).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");

    let got = list(vec![no(&top, 100, "Internal error").with_status(500)]).await;
    assert!(
        matches!(&got, Err(e) if e.http_status() == Some(500)),
        "{got:?}"
    );

    let got = list(vec![json_page(&top, "<html>")]).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
    // The site has it, but what is in it looks different than it did.
    let odd = r#"{"response": {"folder_content": {}, "result": "Success"}}"#;
    let odd = json_page(&chunk_path(TOP, "files", 1), odd);
    let got = list(vec![info(1, 0), odd]).await;
    assert!(matches!(got, Err(ExtractError::Parse { .. })), "{got:?}");
}

/// JSON of any shape is an error, not a crash.
#[tokio::test]
async fn replies_that_are_no_objects() {
    let top = info_path(TOP);
    for body in ["[]", "\"no\"", "5", "true", "null", r#"{"response": []}"#] {
        let got = list(vec![json_page(&top, body)]).await;
        assert!(
            matches!(got, Err(ExtractError::Parse { .. })),
            "{body}: {got:?}"
        );
        let got = list(vec![json_page(&top, body).with_status(403)]).await;
        assert!(
            matches!(&got, Err(e) if e.http_status() == Some(403)),
            "{body}: {got:?}"
        );
    }
    for content in ["[]", "\"x\"", "5", "null", r#"{"files": 1, "folders": 1}"#] {
        let reply =
            format!(r#"{{"response": {{"folder_content": {content}, "result": "Success"}}}}"#);
        let odd = |kind| json_page(&chunk_path(TOP, kind, 1), &reply);
        let got = list(vec![info(1, 0), odd("files")]).await;
        assert!(
            matches!(got, Err(ExtractError::Parse { .. })),
            "{content}: {got:?}"
        );
        // The files were fine, the folders are not.
        let pages = vec![info(1, 1), files(TOP, 1, 0, 1, false), odd("folders")];
        let got = list(pages).await;
        assert!(
            matches!(got, Err(ExtractError::Parse { .. })),
            "{content}: {got:?}"
        );
    }
}

/// A refused file leads to an error page whose address holds the reason.
#[tokio::test]
async fn refusals_explained_by_the_error_page() {
    for (number, reason) in [
        (378, "removed this file for breaking its rules"),
        (399, "MediaFire says \"File Held & Reviewed\""),
    ] {
        let to = format!("/error.php?errno={number}&origin=download");
        let pages = vec![
            Page::redirect(FILE_PATH, &to),
            Page::new(&to, "text/html", BLOCKED).with_status(404),
        ];
        let got = extract_from(LINK, serve_pages(pages).await).await;
        let Err(ExtractError::Refused(why)) = got else {
            panic!("expected a refusal: {got:?}");
        };
        assert!(why.contains(reason), "{number}: {why}");
    }
}

/// The same page, broken off: its body is a chunk that is announced longer
/// than what comes of it.
fn cut(mut page: Page) -> Page {
    page.body.splice(..0, *b"ffff\r\n");
    page.with_header("Transfer-Encoding", "chunked")
}

/// What the status and the address say counts, whatever becomes of the body.
#[tokio::test]
async fn refusals_with_a_body_that_breaks_off() {
    let from_error_page = async |errno: u32, body: &str| {
        let to = format!("/error.php?errno={errno}&origin=download");
        let pages = vec![
            Page::redirect(FILE_PATH, &to),
            cut(Page::new(&to, "text/html", body).with_status(404)),
        ];
        extract_from(LINK, serve_pages(pages).await).await
    };
    let got = from_error_page(320, "<html>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = from_error_page(378, "<html>").await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("breaking its rules")),
        "{got:?}"
    );
    // A number not known here: as much as the page got to say.
    let got = from_error_page(399, "<html>").await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
    let got = from_error_page(399, BLOCKED).await;
    assert!(
        matches!(&got, Err(ExtractError::Refused(why)) if why.contains("File Held & Reviewed")),
        "{got:?}"
    );

    let busy = cut(Page::new(FILE_PATH, "text/html", "<html>").with_status(429));
    let got = extract_from(LINK, serve_pages(vec![busy]).await).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");
}

/// Sends every client this head and then nothing more, with the connection
/// left open.
fn stalling_server(head: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    thread::spawn(move || {
        let mut open = Vec::new();
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let _ = socket.read(&mut [0u8; 4096]);
            let _ = socket.write_all(head.as_bytes());
            open.push(socket);
        }
    });
    base
}

/// Where the address and the status say enough, nobody waits for the page.
#[tokio::test]
async fn refusals_with_a_body_that_never_comes() {
    let start = Instant::now();

    let page = stalling_server("HTTP/1.1 404 Not Found\r\nContent-Length: 999\r\n\r\n");
    let to = format!("{page}/error.php?errno=320");
    let base = serve_pages(vec![Page::redirect(FILE_PATH, &to)]).await;
    let got = extract_from(LINK, base).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    let busy = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 999\r\n\r\n";
    let got = extract_from(LINK, stalling_server(busy)).await;
    assert!(matches!(got, Err(ExtractError::RateLimited)), "{got:?}");

    let took = start.elapsed();
    assert!(took < Duration::from_secs(4), "{took:?}");
}
