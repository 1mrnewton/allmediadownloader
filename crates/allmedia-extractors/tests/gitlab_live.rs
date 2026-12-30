//! Against the real site. Run with
//! `cargo test -p allmedia-extractors --test gitlab_live -- --ignored`.
//! Six requests.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, StatusCode};

const RELEASE: &str = "https://gitlab.com/gitlab-org/cli/-/releases/v1.80.0";
const MISSING_FILE: &str =
    "https://gitlab.com/gitlab-org/cli/-/releases/v1.80.0/downloads/nofile.zip";
const PACKAGE_FILE: &str = "https://gitlab.com/gitlab-org/cli/-/package_files/423144801/download";

#[tokio::test]
#[ignore = "talks to gitlab.com"]
async fn public_release_and_its_files() {
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"));
    let registry = allmedia_extractors::registry();

    let page = Url::parse(RELEASE).expect("url");
    let got = registry.extract(&cx, &page).await.expect("extract");
    let Extraction::Playlist(list) = got else {
        panic!("expected a playlist: {got:?}");
    };
    assert_eq!(list.id, "v1.80.0");
    assert!(list.entries.len() > 5, "{:?}", list.entries);
    let PlaylistEntry::Url { url, .. } = &list.entries[0] else {
        panic!("expected a link");
    };
    let got = registry.extract(&cx, url).await.expect("asset");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    assert!(file.name.starts_with("glab_"), "{}", file.name);
    assert!(file.size.is_some_and(|size| size > 0), "{:?}", file.size);
    let response = cx
        .get(&file.url, &[("Range", "bytes=0-99")])
        .await
        .expect("file");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);

    let missing = Url::parse(MISSING_FILE).expect("url");
    let got = registry.extract(&cx, &missing).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    // The only kind of link whose name has to be asked for.
    let link = Url::parse(PACKAGE_FILE).expect("url");
    let got = registry.extract(&cx, &link).await.expect("package file");
    let Extraction::File(file) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "glab_1.141.0_linux_ppc64le.deb");
    assert_eq!(file.size, Some(20_156_684));
}
