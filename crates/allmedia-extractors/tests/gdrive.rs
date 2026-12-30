//! Google Drive links through the registry, against a local server.

use std::sync::Arc;

use allmedia_extract::{
    DEFAULT_PAGE_LIMIT, ExtractCx, ExtractError, Extraction, PatchSet, Url,
    types::{FileInfo, Playlist, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, serve_pages};

const FILE_ID: &str = "1SampleSampleSampleSampleSample001";
const CONFIRM: &str = include_str!("fixtures/gdrive-confirm.html");
const QUOTA: &str = include_str!("fixtures/gdrive-quota.html");
const FOLDER: &str = include_str!("fixtures/gdrive-folder.html");
const EMPTY: &str = include_str!("fixtures/gdrive-folder-empty.html");

const HTML: &str = "text/html; charset=utf-8";
const FIRST: &str = "/download?id=1SampleSampleSampleSampleSample001&export=download";
const CONFIRMED: &str = "/download?id=1SampleSampleSampleSampleSample001&export=download\
                         &confirm=t&uuid=00000000-0000-4000-8000-000000000001";

/// A page that arrives as a file. The local server writes the content type
/// into the reply head as it is, so a second header can follow it.
fn file(path: &str, disposition: &str, body: &str) -> Page {
    let head = format!("application/octet-stream\r\nContent-Disposition: {disposition}");
    Page::new(path, &head, body)
}

/// The virus-scan page with its form pointing at the server it came from.
fn confirm_page() -> String {
    CONFIRM.replace("https://drive.usercontent.google.com", "")
}

/// Extracts `link` with everything Google Drive serves under `base`.
async fn extract_from(base: &str, link: &str) -> Result<Extraction, ExtractError> {
    extract_reading(DEFAULT_PAGE_LIMIT, base, link).await
}

/// The same, with only the first `limit` bytes of a page read.
async fn extract_reading(limit: usize, base: &str, link: &str) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("gdrive", "download_url", format!("{base}/download").into());
    patches.set("gdrive", "folder_url", format!("{base}/folder").into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches))
        .with_page_limit(limit);
    let url = Url::parse(link).expect("url");
    let registry = allmedia_extractors::registry();
    assert_eq!(registry.find(&url).map(|e| e.id()), Some("gdrive"));
    registry.extract(&cx, &url).await
}

async fn extract(pages: Vec<Page>, link: &str) -> (String, Result<FileInfo, ExtractError>) {
    let base = serve_pages(pages).await;
    let result = extract_from(&base, link).await.map(|found| match found {
        Extraction::File(file) => *file,
        other => panic!("expected a file, got {other:?}"),
    });
    (base, result)
}

async fn list(pages: Vec<Page>, link: &str) -> Result<Playlist, ExtractError> {
    let base = serve_pages(pages).await;
    extract_from(&base, link).await.map(|found| match found {
        Extraction::Playlist(list) => list,
        other => panic!("expected a list, got {other:?}"),
    })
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

fn view_link() -> String {
    format!("https://drive.google.com/file/d/{FILE_ID}/view?usp=sharing")
}

#[tokio::test]
async fn a_small_file_is_handed_back_at_once() {
    let disposition = "attachment; filename=\"notes?.txt\"; filename*=UTF-8''notes%C3%A9.txt";
    let (base, found) = extract(vec![file(FIRST, disposition, "hello")], &view_link()).await;
    let found = found.expect("file");
    assert_eq!(found.extractor, "gdrive");
    assert_eq!(found.name, "notesé.txt");
    assert_eq!(found.url.as_str(), format!("{base}{FIRST}"));
    assert_eq!(found.webpage_url.as_str(), view_link());
    assert_eq!(found.size, Some(5));
    assert!(found.http_headers.is_empty());
}

#[tokio::test]
async fn a_large_file_is_found_behind_the_virus_scan_page() {
    let pages = vec![
        Page::new(FIRST, HTML, confirm_page()),
        file(
            CONFIRMED,
            "attachment; filename=\"Field notes & maps.tar.gz\"",
            "a large file",
        ),
    ];
    let (base, found) = extract(pages, &view_link()).await;
    let found = found.expect("file");
    assert_eq!(found.name, "Field notes & maps.tar.gz");
    assert_eq!(found.url.as_str(), format!("{base}{CONFIRMED}"));
    assert_eq!(found.size, Some(12));
}

#[tokio::test]
async fn the_name_on_the_page_fills_in_for_a_missing_one() {
    let pages = vec![
        Page::new(FIRST, HTML, confirm_page()),
        file(CONFIRMED, "attachment", "x"),
    ];
    let found = extract(pages, &view_link()).await.1.expect("file");
    assert_eq!(found.name, "Field notes & maps.tar.gz");
}

#[tokio::test]
async fn a_used_up_quota_is_not_mistaken_for_the_file() {
    let direct = vec![Page::new(FIRST, HTML, QUOTA)];
    let after_confirming = vec![
        Page::new(FIRST, HTML, confirm_page()),
        Page::new(CONFIRMED, HTML, QUOTA),
    ];
    for pages in [direct, after_confirming] {
        let err = extract(pages, &view_link()).await.1.expect_err("quota");
        assert!(matches!(err, ExtractError::Refused(_)), "{err:?}");
        assert!(err.to_string().contains("download limit"), "{err}");
    }
}

#[tokio::test]
async fn a_missing_file() {
    let err = extract(vec![], &view_link()).await.1.expect_err("missing");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
}

const FOLDER_LINK: &str =
    "https://drive.google.com/drive/folders/1SampleSampleSampleSampleSampleTop?usp=sharing";
const TOP: &str = "/folder?id=1SampleSampleSampleSampleSampleTop";
const SUB: &str = "/folder?id=1SampleSampleSampleSampleSampleSub";

/// A folder's page with these entries, as `(title, link)`.
fn folder_page(name: &str, entries: impl IntoIterator<Item = (String, String)>) -> String {
    let mut list = String::from("<div class=\"flip-entries\">");
    for (title, link) in entries {
        list.push_str(&format!(
            "<div class=\"flip-entry\"><a href=\"{link}\">\
             <div class=\"flip-entry-title\">{title}</div></a></div>"
        ));
    }
    EMPTY
        .replace("Nothing yet", name)
        .replace("<div class=\"flip-entries\">", &list)
}

#[tokio::test]
async fn a_folder_with_files_and_a_folder() {
    // The folder inside leads back up as well, as a shortcut can: once as it
    // was shared, once with a key the link that was given doesn't have.
    let inside = folder_page(
        "More",
        [
            (
                "deep.txt".to_owned(),
                "https://drive.google.com/file/d/1SampleSampleSampleSampleSample003/view".into(),
            ),
            ("Up".to_owned(), FOLDER_LINK.replace("?usp=sharing", "")),
            (
                "Up again".to_owned(),
                FOLDER_LINK.replace("usp=sharing", "resourcekey=0-SampleKey"),
            ),
        ],
    );
    let pages = vec![
        Page::new(TOP, HTML, FOLDER),
        Page::new(&format!("{TOP}&resourcekey=0-SampleKey"), HTML, FOLDER),
        Page::new(SUB, HTML, inside),
    ];
    let found = list(pages, FOLDER_LINK).await.expect("list");
    assert_eq!(found.extractor, "gdrive");
    assert_eq!(found.id, "1SampleSampleSampleSampleSampleTop");
    assert_eq!(found.webpage_url.as_str(), FOLDER_LINK);
    // One entry is a document that has no file.
    assert_eq!(
        found.title.as_deref(),
        Some("Field notes & maps (without Google documents)")
    );
    assert_eq!(
        links(&found),
        [
            "https://drive.google.com/file/d/1SampleSampleSampleSampleSample001/view?usp=drive_web",
            "https://drive.google.com/file/d/1SampleSampleSampleSampleSample002/view?usp=drive_web&resourcekey=0-SampleKey",
            "https://drive.google.com/file/d/1SampleSampleSampleSampleSample003/view",
        ]
    );
    assert_eq!(names(&found), ["notes.txt", "map <old>.png", "deep.txt"]);
}

#[tokio::test]
async fn the_entries_of_a_folder_are_files() {
    let keyed = "/download?id=1SampleSampleSampleSampleSample002&export=download\
                 &resourcekey=0-SampleKey";
    let base = serve_pages(vec![
        Page::new(TOP, HTML, FOLDER),
        Page::new(SUB, HTML, EMPTY),
        file(FIRST, "attachment; filename=\"notes.txt\"", "hello"),
        file(keyed, "attachment; filename=\"map.png\"", "a map"),
    ])
    .await;
    let Ok(Extraction::Playlist(list)) = extract_from(&base, FOLDER_LINK).await else {
        panic!("expected a list");
    };
    let mut names = Vec::new();
    for link in links(&list) {
        match extract_from(&base, &link).await {
            Ok(Extraction::File(file)) => names.push(file.name),
            other => panic!("{link}: {other:?}"),
        }
    }
    assert_eq!(names, ["notes.txt", "map.png"]);
}

/// Also for a folder, Google Drive's own "open" links are given out.
#[tokio::test]
async fn an_open_link_can_be_a_folder() {
    let open = "https://drive.google.com/open?id=1SampleSampleSampleSampleSampleTop";
    let pages = vec![Page::new(TOP, HTML, FOLDER), Page::new(SUB, HTML, EMPTY)];
    let found = list(pages, open).await.expect("list");
    assert_eq!(found.entries.len(), 2);

    let open = format!("https://drive.google.com/open?id={FILE_ID}");
    let page = file(FIRST, "attachment; filename=\"notes.txt\"", "hello");
    let found = extract(vec![page], &open).await.1.expect("file");
    assert_eq!(found.name, "notes.txt");

    let err = extract(vec![], &open).await.1.expect_err("neither");
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
}

/// The page of a folder holds all of it, however much that is.
#[tokio::test]
async fn a_folder_with_too_many_files_is_cut_and_says_so() {
    let page = |count: usize| {
        let files = (0..count).map(|n| {
            let link =
                format!("https://drive.google.com/file/d/1SampleSampleSampleSample{n:09}/view");
            (format!("{n}.txt"), link)
        });
        vec![Page::new(TOP, HTML, folder_page("Many", files))]
    };
    let found = list(page(1001), FOLDER_LINK).await.expect("list");
    assert_eq!(found.entries.len(), 1000);
    assert_eq!(found.title.as_deref(), Some("Many (first 1000 files)"));

    let found = list(page(1000), FOLDER_LINK).await.expect("list");
    assert_eq!(found.entries.len(), 1000);
    assert_eq!(found.title.as_deref(), Some("Many"));
}

/// Only files count towards the limit, whatever else is on the page and
/// wherever it is.
#[tokio::test]
async fn documents_and_folders_do_not_use_up_the_limit_of_files() {
    let page = |kinds: &[(&str, usize)]| {
        let mut n = 0;
        let mut entries = Vec::new();
        for (kind, count) in kinds {
            for _ in 0..*count {
                let link = match *kind {
                    "file" => "https://drive.google.com/file/d/{id}/view",
                    "folder" => "https://drive.google.com/drive/folders/{id}",
                    _ => "https://docs.google.com/document/d/{id}/edit",
                };
                let id = format!("1SampleSampleSampleSample{n:09}");
                entries.push((n.to_string(), link.replace("{id}", &id)));
                n += 1;
            }
        }
        Page::new(TOP, HTML, folder_page("Mix", entries))
    };
    for (kinds, files, title) in [
        (
            &[("document", 990), ("file", 500)][..],
            500,
            "Mix (without Google documents)",
        ),
        (
            &[("document", 1000), ("file", 5)],
            5,
            "Mix (without Google documents)",
        ),
        // As many files as fit are not too many, whatever follows.
        (
            &[("document", 600), ("file", 1000), ("document", 1)],
            1000,
            "Mix (without Google documents)",
        ),
        (
            &[("document", 600), ("file", 1001)],
            1000,
            "Mix (first 1000 files, without Google documents)",
        ),
        // Nobody looks into the folder, so there may be more.
        (
            &[("file", 1000), ("folder", 1)],
            1000,
            "Mix (first 1000 files)",
        ),
    ] {
        let found = list(vec![page(kinds)], FOLDER_LINK).await.expect("list");
        assert_eq!(found.entries.len(), files, "{kinds:?}");
        assert_eq!(found.title.as_deref(), Some(title), "{kinds:?}");
    }

    // 200 folders are opened, and all of these are empty.
    let mut pages = vec![page(&[("folder", 1000), ("file", 5)])];
    pages.extend((0..200).map(|n| {
        let path = format!("/folder?id=1SampleSampleSampleSample{n:09}");
        Page::new(&path, HTML, EMPTY)
    }));
    let found = list(pages, FOLDER_LINK).await.expect("list");
    assert_eq!(found.entries.len(), 5);
    assert_eq!(
        found.title.as_deref(),
        Some("Mix (without 800 more folders)")
    );
}

/// Of a page longer than an extractor reads, the rest is missing.
#[tokio::test]
async fn a_folder_page_that_is_too_long_is_cut_and_says_so() {
    let files = (0..20).map(|n| {
        let link = format!("https://drive.google.com/file/d/1SampleSampleSampleSample{n:09}/view");
        (format!("{n}.txt"), link)
    });
    let page = folder_page("Long", files);
    let half = page.len() / 2;
    let base = serve_pages(vec![Page::new(TOP, HTML, page)]).await;
    let got = extract_reading(half, &base, FOLDER_LINK).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    let count = list.entries.len();
    assert!((1..20).contains(&count), "{count}");
    assert_eq!(list.title, Some(format!("Long (first {count} files)")));
}

#[tokio::test]
async fn folders_without_a_list() {
    let refused = async |page: Page| {
        list(vec![page], FOLDER_LINK)
            .await
            .expect_err("no list of files")
    };
    let err = refused(Page::new(TOP, HTML, EMPTY)).await;
    assert!(matches!(err, ExtractError::NoMedia(_)), "{err:?}");
    let sign_in = "<h1>You must sign in to access this content</h1>";
    let err = refused(Page::new(TOP, HTML, sign_in).with_status(401)).await;
    assert!(matches!(err, ExtractError::LoginRequired), "{err:?}");
    let err = refused(Page::new(TOP, HTML, "404").with_status(404)).await;
    assert!(matches!(err, ExtractError::NotFound), "{err:?}");
    let err = refused(Page::new(TOP, HTML, "").with_status(403)).await;
    assert!(matches!(err, ExtractError::Refused(_)), "{err:?}");
    let err = refused(Page::new(TOP, HTML, "<title>New look</title>")).await;
    assert!(matches!(err, ExtractError::Parse { .. }), "{err:?}");
}

/// A private file redirects to the sign-in page. The local server can't
/// redirect, so here the server itself plays the sign-in host.
#[tokio::test]
async fn a_private_file_leads_to_the_sign_in_page() {
    let base = serve_pages(vec![Page::new(FIRST, HTML, "<title>Sign in</title>")]).await;
    let mut patches = PatchSet::new();
    patches.set("gdrive", "download_url", format!("{base}/download").into());
    patches.set("gdrive", "sign_in_host", "127.0.0.1".into());
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    let url = Url::parse(&view_link()).expect("url");
    let err = allmedia_extractors::registry()
        .extract(&cx, &url)
        .await
        .expect_err("sign-in page");
    assert!(matches!(err, ExtractError::LoginRequired), "{err:?}");
}
