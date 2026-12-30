//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test gdrive_live -- --ignored`.
//! It makes a handful of requests; don't run it in a loop.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Url,
    types::{FileInfo, PlaylistEntry},
};
use allmedia_net::{Net, NetConfig, StatusCode};

/// Five bytes of text.
const SMALL: &str = "https://drive.google.com/file/d/0B9P1L--7Wd2vU3VUVlFnbTgtS2c/view";
/// Big Buck Bunny (an open film), too large for the virus scan. Many people
/// load it: on some days Google answers that its download limit is used up.
/// Any public file this large can come to that, so the test takes the answer.
const LARGE: &str = "https://drive.google.com/uc?id=0ByeS4oOUV-49Zzh4R1J6R09zazQ&export=download";
/// A folder with folders in it, public for tests like this one. Its files are
/// text of a few bytes.
const FOLDER: &str = "https://drive.google.com/drive/folders/1oow464Z4Et95RAwtRZn6dLOFb_YYpLwL";

async fn ask(cx: &ExtractCx, link: &str) -> Result<Extraction, ExtractError> {
    let url = Url::parse(link).expect("url");
    allmedia_extractors::registry().extract(cx, &url).await
}

async fn find(cx: &ExtractCx, link: &str) -> FileInfo {
    match ask(cx, link).await {
        Ok(Extraction::File(file)) => *file,
        other => panic!("{link}: {other:?}"),
    }
}

/// The first 100 bytes, asked for the way a download does.
async fn start_of(cx: &ExtractCx, file: &FileInfo) -> Vec<u8> {
    assert!(file.http_headers.is_empty());
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    response.bytes().await.expect("bytes").to_vec()
}

#[tokio::test]
#[ignore = "talks to drive.google.com"]
async fn public_files_small_and_large() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));

    let small = find(&cx, SMALL).await;
    assert_eq!((small.name.as_str(), small.size), ("spam.txt", Some(5)));
    assert_eq!(start_of(&cx, &small).await.len(), 5);

    let large = match ask(&cx, LARGE).await {
        Ok(Extraction::File(file)) => file,
        Err(ExtractError::Refused(why)) if why.contains("download limit") => {
            println!("the large file was not checked today: {why}");
            return;
        }
        other => panic!("{LARGE}: {other:?}"),
    };
    assert_eq!(large.name, "Big Buck Bunny.mp4");
    assert_eq!(large.size, Some(185_972_864));
    assert!(large.url.query().is_some_and(|q| q.contains("confirm=")));
    // An MP4 starts with an `ftyp` box.
    assert_eq!(&start_of(&cx, &large).await[4..8], b"ftyp");
}

#[tokio::test]
#[ignore = "talks to drive.google.com"]
async fn a_public_folder() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let url = Url::parse(FOLDER).expect("url");
    let got = allmedia_extractors::registry().extract(&cx, &url).await;
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a list: {got:?}");
    };
    // One of its own, and those of the folders in it.
    assert_eq!(list.entries.len(), 4);
    assert_eq!(list.title.as_deref(), Some("deep_folder"));
    let Some(PlaylistEntry::Url { url, .. }) = list.entries.last() else {
        panic!("expected links: {list:?}");
    };
    let file = find(&cx, url.as_str()).await;
    assert_eq!(file.name, "file.txt");
}
