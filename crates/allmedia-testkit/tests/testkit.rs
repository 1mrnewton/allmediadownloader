//! The test servers, checked with the real HTTP client.

#![allow(clippy::unwrap_used)]

use std::{sync::atomic::Ordering, time::Duration};

use allmedia_net::{Method, Net, NetConfig, RetryPolicy, StatusCode, Url, header};
use allmedia_testkit::{ServerConfig, serve};

fn net() -> Net {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
        },
        ..NetConfig::default()
    };
    Net::new(&config).unwrap()
}

/// A range request, optionally with `If-Range`.
async fn ranged(net: &Net, url: Url, if_range: Option<&str>) -> allmedia_net::NetResponse {
    let mut b = net.get(url).header("Range", "bytes=5-9");
    if let Some(v) = if_range {
        b = b.header("If-Range", v);
    }
    net.send_builder(b).await.unwrap()
}

#[tokio::test]
async fn requests_are_logged_with_method_headers_and_body() {
    let server = serve(ServerConfig::new(1000)).await;
    let net = net();

    let get = net
        .get(server.url())
        .header("Range", "bytes=10-19")
        .header("Cookie", "session=abc");
    assert_eq!(
        net.send_builder(get).await.unwrap().bytes().await.unwrap(),
        server.body[10..20]
    );
    let post = net
        .request(Method::POST, server.url())
        .header("X-Token", "t1")
        .body("hello");
    net.send_builder(post).await.unwrap();

    let log = server.state.requests_to("/file.bin");
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].method, "GET");
    assert_eq!(log[0].header("range"), Some("bytes=10-19"));
    assert_eq!(log[0].header("COOKIE"), Some("session=abc"));
    assert_eq!(log[0].header("x-token"), None);
    assert!(log[0].body.is_empty());
    assert_eq!(log[1].method, "POST");
    assert_eq!(log[1].header("x-token"), Some("t1"));
    assert_eq!(log[1].body, b"hello");
    assert!(server.state.requests_to("/other").is_empty());
}

#[tokio::test]
async fn redirects_lead_to_a_path_or_to_another_server() {
    let first = serve(ServerConfig::new(100)).await;
    let second = serve(ServerConfig::new(300)).await;
    let net = net();

    // Same server, by path.
    let start = first.redirect("/start", "/file.bin");
    let res = net.send_builder(net.get(start)).await.unwrap();
    assert_eq!(res.url(), &first.url());
    assert_eq!(res.bytes().await.unwrap(), first.body[..]);

    // Another server, by absolute URL. Setting it again replaces the target.
    let hop = first.redirect("/start", second.url().as_str());
    let res = net.send_builder(net.get(hop)).await.unwrap();
    assert_eq!(res.url(), &second.url());
    assert_eq!(res.bytes().await.unwrap(), second.body[..]);

    assert_eq!(first.state.requests_to("/start").len(), 2);
    assert_eq!(second.state.requests_to("/file.bin").len(), 1);
}

#[tokio::test]
async fn validators_are_sent_only_when_set() {
    let server = serve(ServerConfig::new(100)).await;
    let net = net();

    let res = ranged(&net, server.url(), None).await;
    assert_eq!(res.headers().get(header::ETAG).unwrap(), "\"v1\"");
    assert!(res.headers().get(header::LAST_MODIFIED).is_none());

    let date = "Wed, 21 Oct 2015 07:28:00 GMT";
    *server.state.last_modified.lock().unwrap() = date.into();
    server.state.etag.lock().unwrap().clear();
    let res = ranged(&net, server.url(), None).await;
    assert!(res.headers().get(header::ETAG).is_none());
    assert_eq!(res.headers().get(header::LAST_MODIFIED).unwrap(), date);
}

#[tokio::test]
async fn if_range_decides_between_the_range_and_the_whole_file() {
    let server = serve(ServerConfig::new(100)).await;
    let date = "Wed, 21 Oct 2015 07:28:00 GMT";
    *server.state.last_modified.lock().unwrap() = date.into();
    let net = net();

    // The version the client knows: it gets its range.
    for known in ["\"v1\"", date] {
        let res = ranged(&net, server.url(), Some(known)).await;
        assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(res.bytes().await.unwrap(), server.body[5..10]);
    }

    // Another version: the whole file, with 200.
    let res = ranged(&net, server.url(), Some("\"v0\"")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers().get(header::CONTENT_RANGE).is_none());
    assert_eq!(res.bytes().await.unwrap(), server.body[..]);

    // A server that ignores If-Range answers 206 whatever it says.
    server.state.ignore_if_range.store(true, Ordering::SeqCst);
    let res = ranged(&net, server.url(), Some("\"v0\"")).await;
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);

    // Every Range header is logged, whatever the answer was.
    assert_eq!(server.state.range_log.lock().unwrap().len(), 4);
}
