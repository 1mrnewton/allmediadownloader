//! GitLab links through the registry, against a local stand-in for the API.

use std::sync::Arc;

use allmedia_extract::{ExtractCx, ExtractError, Extraction, PatchSet, Url, types::PlaylistEntry};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use serde_json::{Value, json};

const RELEASE: &str = include_str!("fixtures/gitlab-release.json");
const PAGE: &str = "https://gitlab.com/gitlab-org/cli/-/releases/v1.80.0";
/// The project's path is one segment here, so its slash is encoded.
const API: &str = "/projects/gitlab-org%2Fcli/releases/v1.80.0";

fn url(s: &str) -> Url {
    Url::parse(s).expect("url")
}

fn cx(api_base: &str) -> ExtractCx {
    let mut patches = PatchSet::new();
    patches.set("gitlab", "api_base", json!(api_base));
    ExtractCx::new(Net::new(&NetConfig::default()).expect("net")).with_patches(Arc::new(patches))
}

async fn extract(link: &str, path: &str, reply: &Value) -> Result<Extraction, ExtractError> {
    let page = Page::new(path, "application/json", reply.to_string());
    let base = serve_pages(vec![page]).await;
    allmedia_extractors::registry()
        .extract(&cx(&base), &url(link))
        .await
}

fn release() -> Value {
    serde_json::from_str(RELEASE).expect("fixture")
}

/// The links of a playlist, each of which must come back to this extractor.
/// The list calls each by the name of its file, which these links end in.
fn links(got: Result<Extraction, ExtractError>) -> Vec<String> {
    let Ok(Extraction::Playlist(list)) = got else {
        panic!("expected a playlist: {got:?}");
    };
    assert_eq!(list.extractor, "gitlab");
    assert_eq!(list.id, "v1.80.0");
    assert_eq!(list.title.as_deref(), Some("cli v1.80.0"));
    let registry = allmedia_extractors::registry();
    list.entries
        .iter()
        .map(|e| {
            let PlaylistEntry::Url { url, title, .. } = e else {
                panic!("expected a link: {e:?}");
            };
            let last = url.path_segments().and_then(|mut parts| parts.next_back());
            assert_eq!(title.as_deref(), last);
            assert_eq!(registry.site_for(url).map(|e| e.id()), Some("gitlab"));
            url.to_string()
        })
        .collect()
}

#[tokio::test]
async fn several_files_are_a_playlist() {
    let links = links(extract(PAGE, API, &release()).await);
    assert_eq!(
        links,
        [
            "https://gitlab.com/gitlab-org/cli/-/releases/v1.80.0/downloads/glab_1.80.0_windows_386.zip",
            "https://gitlab.com/gitlab-org/cli/-/releases/v1.80.0/downloads/glab_1.80.0_linux_arm64.apk",
        ]
    );
}

#[tokio::test]
async fn the_latest_release_has_its_own_address() {
    let links = links(
        extract(
            "https://gitlab.com/gitlab-org/cli/-/releases/permalink/latest",
            "/projects/gitlab-org%2Fcli/releases/permalink/latest",
            &release(),
        )
        .await,
    );
    assert_eq!(links.len(), 2);
}

#[tokio::test]
async fn one_file_is_a_file() {
    let mut release = release();
    release["assets"]["links"]
        .as_array_mut()
        .expect("links")
        .truncate(1);
    let got = extract(PAGE, API, &release).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.extractor, "gitlab");
    assert_eq!(file.name, "glab_1.80.0_windows_386.zip");
    assert_eq!(file.webpage_url.as_str(), PAGE);
}

#[tokio::test]
async fn a_release_without_files_gives_its_source() {
    let mut release = release();
    release["assets"]["links"] = json!([]);
    let links = links(extract(PAGE, API, &release).await);
    assert_eq!(links.len(), 4);
    assert_eq!(
        links[0],
        "https://gitlab.com/gitlab-org/cli/-/archive/v1.80.0/cli-v1.80.0.zip"
    );
}

#[tokio::test]
async fn a_package_file_is_named_by_its_headers() {
    let path = "/g/p/-/package_files/12/download";
    let link = url(&format!("https://gitlab.com{path}"));
    let ask = async |base: &str| {
        let mut patches = PatchSet::new();
        patches.set("gitlab", "web_base", json!(base));
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
            .with_patches(Arc::new(patches));
        allmedia_extractors::registry().extract(&cx, &link).await
    };

    let mut config = ServerConfig::new(5000);
    // A name in raw UTF-8, as some servers send it.
    config.content_disposition = Some("attachment; filename=\"Übung.deb\"".into());
    let server = serve(config).await;
    *server.state.valid_path.lock().expect("lock") = path.into();
    let got = ask(&server.base).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(file.name, "Übung.deb");
    assert_eq!(file.size, Some(5000));
    assert_eq!(file.url, server.url());
    assert_eq!(file.webpage_url, link);

    let sign_in = Page::new(path, "text/html; charset=utf-8", "<html>Sign in</html>");
    let got = ask(&serve_pages(vec![sign_in]).await).await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");
}

/// Extracts `link` with the site itself at `web_base`.
async fn ask(link: &str, web_base: &str) -> Result<Extraction, ExtractError> {
    let mut patches = PatchSet::new();
    patches.set("gitlab", "web_base", json!(web_base));
    let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
        .with_patches(Arc::new(patches));
    allmedia_extractors::registry()
        .extract(&cx, &url(link))
        .await
}

#[tokio::test]
async fn a_file_is_asked_for_and_not_loaded() {
    let path = "/g/p/-/releases/v1/downloads/a.zip";
    let link = format!("https://gitlab.com{path}");
    let server = serve(ServerConfig::new(5000)).await;
    *server.state.valid_path.lock().expect("lock") = "/packages/a%2Ezip".into();
    server.redirect(path, "/packages/a%2Ezip");
    let got = ask(&link, &server.base).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!(
        (file.name.as_str(), file.url.as_str(), file.size),
        ("a.zip", link.as_str(), Some(5000))
    );

    // Nothing at the address.
    let missing = "https://gitlab.com/g/p/-/releases/v1/downloads/b.zip";
    let got = ask(missing, &serve_pages(vec![]).await).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");
}

#[tokio::test]
async fn a_kept_web_page_is_a_file_and_a_sign_in_page_is_not() {
    let path = "/g/p/-/jobs/12/artifacts/raw/report/index.html";
    let link = format!("https://gitlab.com{path}");
    let report = Page::new(path, "text/html", "<html>Report</html>");
    let got = ask(&link, &serve_pages(vec![report]).await).await;
    let Ok(Extraction::File(file)) = got else {
        panic!("expected a file: {got:?}");
    };
    assert_eq!((file.name.as_str(), file.size), ("index.html", Some(19)));

    let closed = vec![
        Page::redirect(path, "/users/sign_in"),
        Page::new("/users/sign_in", "text/html", "<html>Sign in</html>"),
    ];
    let got = ask(&link, &serve_pages(closed).await).await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");
}

#[tokio::test]
async fn pages_are_named_without_a_request() {
    // Every request of this client goes to a proxy that isn't there.
    let config = NetConfig {
        proxy: Some(url("http://127.0.0.1:1")),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    let cx = ExtractCx::new(Net::new(&config).expect("net"));
    for (link, words) in [
        (
            "https://gitlab.com/gitlab-org/cli",
            "GitLab projects and groups aren't supported yet; \
             open a release and copy the link of a file",
        ),
        (
            "https://gitlab.com/gitlab-org/cli/-/releases",
            "lists of GitLab releases aren't supported yet; \
             open a release and copy the link of a file",
        ),
        (
            "https://gitlab.com/gitlab-org/cli/-/tree/main/docs",
            "GitLab folders aren't supported yet; \
             open a file and copy the link of its Open raw button",
        ),
        (
            "https://gitlab.com/gitlab-org/cli/-/blob/main/README.md",
            "GitLab file pages aren't supported yet; copy the link of the Open raw button",
        ),
        (
            "https://gitlab.com/gitlab-org/cli/-/issues/1",
            "GitLab issues and merge requests aren't supported yet; \
             copy the link of an attached file",
        ),
    ] {
        let got = allmedia_extractors::registry()
            .extract(&cx, &url(link))
            .await;
        let Err(error @ ExtractError::NotSupported(_)) = got else {
            panic!("{link}: {got:?}");
        };
        assert_eq!(error.to_string(), words, "{link}");
        // The command line shows this as it is. The desktop app has words of
        // its own for now; 100 characters is what one of its rows can hold.
        assert!(words.len() <= 100, "{words}");
    }
}

#[tokio::test]
async fn refusals() {
    let got = extract("https://gitlab.com/g/p/-/releases/v9", "/other", &json!({})).await;
    assert!(matches!(got, Err(ExtractError::NotFound)), "{got:?}");

    // This server answers 403 to everything but its own file.
    let server = serve(ServerConfig::new(1)).await;
    let got = allmedia_extractors::registry()
        .extract(&cx(&server.base), &url(PAGE))
        .await;
    assert!(matches!(got, Err(ExtractError::LoginRequired)), "{got:?}");
}
