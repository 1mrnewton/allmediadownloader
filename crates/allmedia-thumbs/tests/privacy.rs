//! Where a request goes, and what goes along with it.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

mod common;

use allmedia_testkit::{
    Page, PageServer, RequestRecord, Server, ServerConfig, serve, serve_pages_logged,
};
use allmedia_thumbs::{Limits, ThumbRequest};

use common::*;

#[tokio::test]
async fn a_public_page_can_not_name_a_private_address() {
    let server = serve_pages_logged(vec![picture("/a.jpg", JPEG)]).await;
    let port = url(&server.base).port().unwrap();
    let folder = TempFolder::new("private");
    let thumbs = folder.thumbs(Limits::default());
    for host in ["127.0.0.1", "2130706433", "localhost", "LocalHost."] {
        let link = url(&format!("http://{host}:{port}/a.jpg"));
        let answer = soon(thumbs.get(ThumbRequest::new(link))).await;
        assert!(matches!(answer, Ok(None)), "{host}: {answer:?}");
    }
    assert_eq!(asked(&server), 0);

    // The same link on a page of the user's own network, right after it was
    // refused for the public one.
    let link = format!("http://127.0.0.1:{port}/a.jpg");
    assert!(soon(thumbs.get(local(&link))).await.unwrap().is_some());
    assert_eq!(asked(&server), 1);
}

#[tokio::test]
async fn only_links_of_the_web_are_followed() {
    let server = serve_pages_logged(vec![Page::redirect("/a", "file:///etc/hosts")]).await;
    let folder = TempFolder::new("schemes");
    let thumbs = folder.thumbs(Limits::default());
    for link in [
        "file:///etc/hosts",
        "ftp://files.example/a.jpg",
        "data:image/png;base64,iVBORw0KGgo=",
        &format!("{}/a", server.base),
    ] {
        let answer = soon(thumbs.get(local(link))).await;
        assert!(matches!(answer, Ok(None)), "{link}: {answer:?}");
    }
}

/// The value of a header in each request to `path`, in order.
fn sent(server: &PageServer, path: &str, header: &str) -> Vec<Option<String>> {
    let requests = server.requests_to(path);
    let value = |r: &RequestRecord| r.header(header).map(str::to_owned);
    requests.iter().map(value).collect()
}

#[tokio::test]
async fn headers_go_to_the_origin_of_the_link_only() {
    let other = serve_pages_logged(vec![picture("/away.jpg", JPEG)]).await;
    let away = format!("{}/away.jpg", other.base);
    let site = serve_pages_logged(vec![
        Page::redirect("/first", "/second"),
        Page::redirect("/second", &away),
    ])
    .await;
    let folder = TempFolder::new("headers");
    let thumbs = folder.thumbs(Limits::default());
    let given = [
        ("Referer", "https://page.example/"),
        ("Cookie", "session=hunter2"),
        ("X-Token", "hunter2"),
        ("User-Agent", "Site/1.0"),
    ];
    let link = format!("{}/first", site.base).replace("//", "//me:pass@");
    let request = ThumbRequest {
        headers: given.map(|(n, v)| (n.into(), v.into())).into(),
        ..local(&link)
    };
    assert!(!format!("{request:?}").contains("hunter2"));
    assert!(!format!("{request:?}").contains("pass"));
    assert!(soon(thumbs.get(request)).await.unwrap().is_some());

    let login = ("Authorization", "Basic bWU6cGFzcw==");
    for (name, value) in given.into_iter().chain([login]) {
        for path in ["/first", "/second"] {
            assert_eq!(sent(&site, path, name), [Some(value.to_owned())], "{name}");
        }
        assert_ne!(sent(&other, "/away.jpg", name)[0].as_deref(), Some(value));
    }
    let request = &other.requests_to("/away.jpg")[0];
    assert_eq!(request.header("cookie"), None);
    assert_eq!(request.header("referer"), None);
    assert_eq!(request.header("authorization"), None);
    // This is ours, and goes everywhere.
    assert!(request.header("accept").unwrap().starts_with("image/"));
}

#[tokio::test]
async fn headers_do_not_come_back_with_a_way_back() {
    let site = serve(ServerConfig::new(0)).await;
    let other = serve(ServerConfig::new(0)).await;
    site.add_body("/a.jpg", JPEG.to_vec(), "1");
    let bridge = other.redirect("/bridge", site.url_for("/a.jpg").as_str());
    let request = ThumbRequest {
        headers: vec![("Cookie".into(), "session=hunter2".into())],
        ..local(site.redirect("/first", bridge.as_str()).as_str())
    };
    let folder = TempFolder::new("bridge");
    let thumbs = folder.thumbs(Limits::default());
    assert!(soon(thumbs.get(request)).await.unwrap().is_some());

    let cookie = |server: &Server, path: &str| -> Vec<Option<String>> {
        let requests = server.state.requests_to(path);
        let value = |r: &RequestRecord| r.header("cookie").map(str::to_owned);
        requests.iter().map(value).collect()
    };
    assert_eq!(cookie(&site, "/first"), [Some("session=hunter2".into())]);
    assert_eq!(cookie(&other, "/bridge"), [None]);
    assert_eq!(cookie(&site, "/a.jpg"), [None]);
}

#[tokio::test]
async fn a_picture_may_move_five_times() {
    let mut pages: Vec<Page> = (0..6)
        .map(|n| Page::redirect(&format!("/{n}"), &format!("/{}", n + 1)))
        .collect();
    pages.push(picture("/6", JPEG));
    let server = serve_pages_logged(pages).await;
    let folder = TempFolder::new("moves");
    let thumbs = folder.thumbs(Limits::default());
    let get = async |path: &str| {
        let request = local(&format!("{}{path}", server.base));
        soon(thumbs.get(request)).await.unwrap()
    };
    assert_eq!(get("/0").await, None);
    assert_eq!(server.requests_to("/6").len(), 0);
    assert!(get("/1").await.is_some());
}
