//! `ExtractCx` requests over real HTTP, against a one-shot local server.

use allmedia_extract::{ExtractCx, ExtractError, Url};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};

fn cx() -> ExtractCx {
    let config = NetConfig {
        retry: RetryPolicy {
            max_attempts: 1,
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    };
    ExtractCx::new(Net::new(&config).expect("net"))
}

/// Answers one request with `status` and `reply`, and hands back the request
/// as it arrived (head and body).
async fn serve_once(status: &'static str, reply: &'static str) -> (Url, oneshot::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = Url::parse(&format!(
        "http://{}/api",
        listener.local_addr().expect("addr")
    ))
    .expect("url");
    let (seen, request) = oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            let text = String::from_utf8_lossy(&buf).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if body.len() >= length {
                    let _ = seen.send(text);
                    break;
                }
            }
            let n = socket.read(&mut chunk).await.expect("read");
            if n == 0 {
                return;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
    });
    (url, request)
}

#[tokio::test]
async fn post_json_sends_the_body_and_reads_the_reply() {
    let (url, request) = serve_once("200 OK", r#"{"token":"abc"}"#).await;
    let reply: Value = cx()
        .post_json("test", &url, &[("X-Client", "web")], &json!({"id": 7}))
        .await
        .expect("post");
    assert_eq!(reply["token"], "abc");

    let request = request.await.expect("request").to_ascii_lowercase();
    assert!(request.starts_with("post /api "), "{request}");
    assert!(request.contains("content-type: application/json"));
    assert!(request.contains("x-client: web"));
    assert!(request.ends_with(r#"{"id":7}"#), "{request}");
}

#[tokio::test]
async fn post_sends_a_form_as_written() {
    let (url, request) = serve_once("200 OK", "{}").await;
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let response = cx().post(&url, &headers, "a=1&b=two").await.expect("post");
    assert_eq!(response.status().as_u16(), 200);

    let request = request.await.expect("request");
    assert!(request.ends_with("a=1&b=two"), "{request}");
}

#[tokio::test]
async fn a_refusal_keeps_its_status() {
    let (url, _request) = serve_once("404 Not Found", "{}").await;
    let err = cx().get(&url, &[]).await.expect_err("404");
    assert_eq!(err.http_status(), Some(404));
    assert_eq!(ExtractError::NotFound.http_status(), None);
}

#[tokio::test]
async fn get_any_returns_a_refusal_that_can_be_read() {
    const REPLY: &str = r#"{"reason":"private"}"#;
    let (mut url, _request) = serve_once("403 Forbidden", REPLY).await;
    url.set_query(Some("errno=378&key=s3cr3t"));
    let cx = cx();
    let response = cx.get_any(&url, &[]).await.expect("a reply");
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(response.headers()["content-type"], "application/json");
    let (landed, body) = cx.read_text(response).await.expect("body");
    assert_eq!((landed, body.as_str()), (url, REPLY));

    // The same reply through `get` is an error that knows its link.
    let (mut url, _request) = serve_once("403 Forbidden", REPLY).await;
    url.set_query(Some("errno=378&key=s3cr3t"));
    let err = cx.get(&url, &[]).await.expect_err("403");
    assert_eq!(err.http_status(), Some(403));
    assert_eq!(err.http_url(), Some(&url));
    assert!(!err.to_string().contains("s3cr3t"), "{err}");
    assert_eq!(ExtractError::NotFound.http_url(), None);
}

#[tokio::test]
async fn post_any_returns_a_refusal_that_can_be_read() {
    let (url, request) = serve_once("400 Bad Request", r#"{"error":"bad id"}"#).await;
    let cx = cx();
    let response = cx
        .post_any(&url, &[("X-Client", "web")], "id=7")
        .await
        .expect("a reply");
    assert_eq!(response.status().as_u16(), 400);
    let (_, body) = cx.read_text(response).await.expect("body");
    assert_eq!(body, r#"{"error":"bad id"}"#);

    let request = request.await.expect("request").to_ascii_lowercase();
    assert!(request.starts_with("post /api "), "{request}");
    assert!(request.contains("x-client: web"), "{request}");
    assert!(request.ends_with("id=7"), "{request}");
}

/// A body that breaks off must not hide the status it came with.
#[tokio::test]
async fn read_refusal_takes_a_body_that_breaks_off() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let _ = socket.read(&mut [0u8; 2048]).await;
        let reply = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 99\r\n\r\nprivate, and";
        let _ = socket.write_all(reply).await;
    });
    let url = Url::parse(&format!("http://{addr}/api")).expect("url");
    let cx = cx();
    let response = cx.get_any(&url, &[]).await.expect("a reply");
    assert_eq!(response.status().as_u16(), 403);
    assert_eq!(cx.read_refusal(response).await, "private, and");
}
