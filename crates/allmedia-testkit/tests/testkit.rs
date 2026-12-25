//! The test servers, checked with the real HTTP client.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use allmedia_net::{Method, Net, NetConfig, RetryPolicy};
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
