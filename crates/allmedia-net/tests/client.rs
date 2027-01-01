//! End-to-end tests for `Net` against a tiny scripted HTTP server.
//! No mock-server crate: a 50-line TCP server is enough and keeps the
//! dependency tree small.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_net::{
    LimitNotes, Method, Net, NetConfig, NetError, RetryPolicy, SendOptions, StatusCode, Url,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    time::Instant,
};

/// One canned reply: status line + extra headers + body, sent after `delay`.
#[derive(Clone)]
struct Reply {
    status: &'static str,
    headers: &'static str,
    body: &'static str,
    delay: Duration,
}

impl Reply {
    fn ok(body: &'static str) -> Self {
        Self {
            status: "200 OK",
            headers: "",
            body,
            delay: Duration::ZERO,
        }
    }

    /// Closes the connection without an answer.
    fn hang_up() -> Self {
        Self::status("")
    }

    fn status(status: &'static str) -> Self {
        Self {
            status,
            headers: "",
            body: "",
            delay: Duration::ZERO,
        }
    }
}

#[derive(Default)]
struct Stats {
    requests: AtomicUsize,
    /// Method of every request, in order.
    methods: Mutex<Vec<String>>,
}

impl Stats {
    fn methods(&self) -> Vec<String> {
        self.methods.lock().unwrap().clone()
    }
}

/// Serves `script` in order (the last reply repeats once the script runs out).
async fn serve(script: Vec<Reply>) -> (Url, Arc<Stats>) {
    serve_on(TcpListener::bind("127.0.0.1:0").await.unwrap(), script)
}

fn serve_on(listener: TcpListener, script: Vec<Reply>) -> (Url, Arc<Stats>) {
    let url = Url::parse(&format!("http://{}/file", listener.local_addr().unwrap())).unwrap();
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let stats = Arc::new(Stats::default());

    let server_stats = stats.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let script = script.clone();
            let stats = server_stats.clone();
            tokio::spawn(async move {
                let Some(head) = read_request(&mut socket).await else {
                    return;
                };

                let method = head.split(' ').next().unwrap().to_owned();
                stats.methods.lock().unwrap().push(method);
                stats.requests.fetch_add(1, Ordering::SeqCst);

                let reply = {
                    let mut s = script.lock().unwrap();
                    if s.len() > 1 {
                        s.pop_front().unwrap()
                    } else {
                        s.front().unwrap().clone()
                    }
                };
                tokio::time::sleep(reply.delay).await;
                let response = format!(
                    "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.headers,
                    reply.body
                );
                if !reply.status.is_empty() {
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
                socket.shutdown().await.ok();
            });
        }
    });

    (url, stats)
}

/// Reads one request and returns its head. The body is read too: closing a
/// socket with unread data resets it, and the client could lose the reply.
async fn read_request(socket: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).into_owned();
            let body: usize = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, len)| len.trim().parse().unwrap());
            if buf.len() >= end + 4 + body {
                return Some(head);
            }
        }
        let n = socket.read(&mut chunk).await.unwrap();
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// Ends a wait for something that never comes, and says nothing about how long
/// anything takes.
const HANG: Duration = Duration::from_secs(60);

/// The next connection to `listener`, once its request has been read.
async fn next_request(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = tokio::time::timeout(HANG, listener.accept())
        .await
        .expect("no request in 60 s: it hangs")
        .unwrap();
    read_request(&mut socket).await.unwrap();
    socket
}

/// Whether no connection waits for `listener` to take it. They are taken in
/// the order they came in, so the next one is then the one made here.
async fn nobody_waits_at(listener: &TcpListener) -> bool {
    let last = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (_, next) = listener.accept().await.unwrap();
    next == last.local_addr().unwrap()
}

/// Answers a request with `body` and ends the connection.
async fn answer(mut socket: TcpStream, body: &str) {
    let len = body.len();
    let reply =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}");
    socket.write_all(reply.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

/// What a GET of `url` brings: the body, or the words of the error.
async fn failure_or_text(net: &Net, url: Url) -> String {
    match net.send_builder(net.get(url)).await {
        Ok(res) => res.text().await.unwrap_or_else(|err| err.to_string()),
        Err(err) => err.to_string(),
    }
}

fn fast_retry_config() -> NetConfig {
    NetConfig {
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        },
        ..NetConfig::default()
    }
}

#[tokio::test]
async fn returns_body_on_success() {
    let (url, stats) = serve(vec![Reply::ok("hello")]).await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let res = net.send_builder(net.get(url)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.status_error().is_none());
    assert_eq!(res.content_length(), Some(5));
    assert_eq!(res.text().await.unwrap(), "hello");
    assert_eq!(stats.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn retries_transient_status_then_succeeds() {
    let (url, stats) = serve(vec![
        Reply::status("503 Service Unavailable"),
        Reply {
            status: "429 Too Many Requests",
            headers: "Retry-After: 0\r\n",
            body: "",
            delay: Duration::ZERO,
        },
        Reply::ok("finally"),
    ])
    .await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let res = net.send_builder(net.get(url)).await.unwrap();
    assert_eq!(res.text().await.unwrap(), "finally");
    assert_eq!(stats.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn gives_up_after_max_attempts() {
    let (url, stats) = serve(vec![Reply::status("503 Service Unavailable")]).await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let err = net.send_builder(net.get(url)).await.unwrap_err();
    assert_eq!(err.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(stats.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn does_not_retry_client_errors() {
    let (url, stats) = serve(vec![Reply::status("403 Forbidden")]).await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let err = net.send_builder(net.get(url)).await.unwrap_err();
    assert!(matches!(
        err,
        NetError::Status {
            status: StatusCode::FORBIDDEN,
            ..
        }
    ));
    assert!(
        err.is_link_expired(),
        "403 should trigger a link refresh upstream"
    );
    assert_eq!(stats.requests.load(Ordering::SeqCst), 1);
}

/// `send_any` hands over a refusal in full; `send` reports the same reply as
/// an error.
#[tokio::test]
async fn send_any_returns_refusals_with_headers_and_body() {
    for (line, status) in [
        ("404 Not Found", StatusCode::NOT_FOUND),
        ("403 Forbidden", StatusCode::FORBIDDEN),
    ] {
        let (url, stats) = serve(vec![Reply {
            status: line,
            headers: "Content-Type: application/json\r\nX-Reason: gone\r\n",
            body: r#"{"error":"removed by its owner"}"#,
            delay: Duration::ZERO,
        }])
        .await;
        let net = Net::new(&fast_retry_config()).unwrap();

        let res = net.send_builder_any(net.get(url.clone())).await.unwrap();
        assert_eq!(res.status(), status);
        assert_eq!(res.url(), &url);
        assert_eq!(res.headers()["x-reason"], "gone");
        let refused = res.status_error().unwrap();
        assert_eq!(
            (refused.status(), refused.url()),
            (Some(status), Some(&url))
        );
        assert_eq!(
            res.text().await.unwrap(),
            r#"{"error":"removed by its owner"}"#
        );
        assert_eq!(stats.requests.load(Ordering::SeqCst), 1, "not retried");

        let err = net.send_builder(net.get(url.clone())).await.unwrap_err();
        match err {
            NetError::Status {
                status: s, url: u, ..
            } => assert_eq!((s, *u), (status, url)),
            other => panic!("got {other:?}"),
        }
    }
}

#[tokio::test]
async fn send_any_retries_then_returns_the_last_reply() {
    let (url, stats) = serve(vec![
        Reply::status("503 Service Unavailable"),
        Reply::status("503 Service Unavailable"),
        Reply {
            body: "still down",
            ..Reply::status("503 Service Unavailable")
        },
    ])
    .await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let res = net.send_builder_any(net.get(url)).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.text().await.unwrap(), "still down");
    assert_eq!(stats.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn send_any_holds_the_host_slot_until_the_reply_is_dropped() {
    let (url, _) = serve(vec![Reply::status("404 Not Found")]).await;
    let net = Net::new(&fast_retry_config()).unwrap();
    let all = net.limiter().max_per_host();

    let res = net.send_builder_any(net.get(url.clone())).await.unwrap();
    assert_eq!(net.limiter().available(&url).unwrap(), all - 1);
    drop(res);
    assert_eq!(net.limiter().available(&url).unwrap(), all);
}

#[tokio::test]
async fn post_is_sent_once_when_the_server_may_have_acted() {
    for reply in [
        Reply::status("500 Internal Server Error"),
        Reply::status("502 Bad Gateway"),
        Reply::hang_up(),
    ] {
        let (url, stats) = serve(vec![reply]).await;
        let net = Net::new(&fast_retry_config()).unwrap();

        let request = net.request(Method::POST, url).body("a=1");
        net.send_builder(request).await.unwrap_err();
        assert_eq!(stats.methods(), ["POST"]);
    }
}

#[tokio::test]
async fn post_is_repeated_when_the_server_turned_it_away() {
    let (url, stats) = serve(vec![
        Reply::status("503 Service Unavailable"),
        Reply::status("429 Too Many Requests"),
        Reply::ok("done"),
    ])
    .await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let request = net.request(Method::POST, url).body("a=1");
    let res = net.send_builder(request).await.unwrap();
    assert_eq!(res.text().await.unwrap(), "done");
    assert_eq!(stats.methods(), ["POST", "POST", "POST"]);
}

#[tokio::test]
async fn post_is_repeated_when_the_connection_was_refused() {
    // A bound socket keeps the port, but refuses connections until it listens.
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    let server = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        serve_on(socket.listen(16).unwrap(), vec![Reply::ok("up")])
    });
    let net = Net::new(&NetConfig {
        retry: RetryPolicy {
            max_attempts: 6,
            base_delay: Duration::from_millis(50),
            max_delay: Duration::from_secs(1),
        },
        ..NetConfig::default()
    })
    .unwrap();

    let url = Url::parse(&format!("http://{addr}/file")).unwrap();
    let request = net.request(Method::POST, url).body("a=1");
    let res = net.send_builder(request).await.unwrap();
    assert_eq!(res.text().await.unwrap(), "up");
    assert_eq!(server.await.unwrap().1.methods(), ["POST"]);
}

/// A server that answers a POST with a redirect has acted on it. Trouble on
/// the page it points to is no reason to POST again.
#[tokio::test]
async fn post_is_not_repeated_after_a_redirect() {
    let see_other = |location: &'static str| Reply {
        headers: location,
        ..Reply::status("303 See Other")
    };
    let net = Net::new(&fast_retry_config()).unwrap();

    // Back to the same link, which then fails.
    let (url, stats) = serve(vec![
        see_other("Location: /file\r\n"),
        Reply::status("503 Service Unavailable"),
    ])
    .await;
    let request = net.request(Method::POST, url).body("a=1");
    let res = net.send_builder_any(request).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(stats.methods(), ["POST", "GET"]);

    // To a server that can't be reached (port 1 is reserved and unused).
    let (url, stats) = serve(vec![see_other("Location: http://127.0.0.1:1/\r\n")]).await;
    let request = net.request(Method::POST, url).body("a=1");
    let err = net.send_builder(request).await.unwrap_err();
    assert!(matches!(err, NetError::Transport(_)), "got {err:?}");
    assert_eq!(stats.methods(), ["POST"]);
}

#[tokio::test]
async fn retry_after_date_is_sat_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/file", listener.local_addr().unwrap())).unwrap();
    // No backoff of its own, so any wait comes from the header.
    let cap = Duration::from_secs(3600);
    let net = Net::new(&NetConfig {
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::ZERO,
            max_delay: cap,
        },
        // However far the clock is taken, a client that has come back stays at
        // the server's door, and is seen there.
        connect_timeout: 2 * cap,
        read_timeout: 2 * cap,
        ..NetConfig::default()
    })
    .unwrap();
    let notes = LimitNotes::new();
    let options = SendOptions::new().note_limits(&notes);
    let sending = tokio::spawn(async move {
        let request = net.get(url).build().unwrap();
        net.send_with(request, &options).await.unwrap().text().await
    });

    let mut refused = next_request(&listener).await;
    assert_eq!(notes.now(), None);
    // To the second the longest wait there is.
    let busy = b"HTTP/1.1 503 Service Unavailable\r\n\
        Date: Wed, 21 Oct 2015 07:28:00 GMT\r\n\
        Retry-After: Wed, 21 Oct 2015 08:28:00 GMT\r\n\
        Content-Length: 0\r\nConnection: close\r\n\r\n";
    refused.write_all(busy).await.unwrap();
    refused.shutdown().await.unwrap();
    // The client hangs up once it has the reply. Then it has nothing under way
    // any more, and the clock can stop: it goes on only when everybody waits,
    // and then to where the next wait ends. The client's wait may have begun a
    // little before that, which is what the last minute is for.
    let _ = refused.read(&mut [0]).await;
    let minute = Duration::from_secs(60);
    tokio::time::pause();
    tokio::time::sleep(cap - minute).await;
    tokio::time::resume();
    assert!(nobody_waits_at(&listener).await, "it came back too soon");
    let noted = notes.now().unwrap();
    assert_eq!(noted.host, "127.0.0.1");
    assert_eq!(noted.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(noted.wait <= minute, "{:?}", noted.wait);
    tokio::time::pause();
    tokio::time::sleep(minute).await;
    tokio::time::resume();
    answer(next_request(&listener).await, "back").await;
    assert_eq!(sending.await.unwrap().unwrap(), "back");
    assert_eq!(notes.now(), None);
}

/// One that asks for more than the client sits out is left alone, and the
/// failure says for how long.
#[tokio::test]
async fn a_long_retry_after_is_not_followed_by_another_request() {
    for (headers, wait) in [
        ("Retry-After: 3600\r\n", 3600),
        ("Retry-After: 99999999999999999999999\r\n", u64::MAX),
        (
            "Date: Wed, 21 Oct 2015 07:28:00 GMT\r\n\
             Retry-After: Wed, 21 Oct 2015 07:28:31 GMT\r\n",
            31,
        ),
    ] {
        let (url, stats) = serve(vec![Reply {
            headers,
            ..Reply::status("429 Too Many Requests")
        }])
        .await;
        // With the waits that the app has.
        let net = Net::new(&NetConfig::default()).unwrap();
        let notes = LimitNotes::new();
        let options = SendOptions::new().note_limits(&notes);

        let request = net.get(url.clone()).build().unwrap();
        let refused = net.send_with(request, &options).await.unwrap_err();
        let wait = Duration::from_secs(wait);
        assert!(!net.sits_out(wait));
        assert_eq!(refused.status(), Some(StatusCode::TOO_MANY_REQUESTS));
        assert_eq!(refused.retry_after(), Some(wait));
        assert!(notes.now().unwrap().wait > Duration::from_secs(20));
        assert_eq!(stats.requests.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn retry_after_is_readable_on_a_refusal() {
    for (headers, wait) in [
        ("Retry-After: 120\r\n", Some(120)),
        (
            "Date: Wed, 21 Oct 2015 07:28:00 GMT\r\n\
             Retry-After: Wed, 21 Oct 2015 07:30:00 GMT\r\n",
            Some(120),
        ),
        ("", None),
    ] {
        let (url, _) = serve(vec![Reply {
            headers,
            ..Reply::status("429 Too Many Requests")
        }])
        .await;
        let net = Net::new(&NetConfig {
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        })
        .unwrap();

        let res = net.send_builder_any(net.get(url)).await.unwrap();
        assert_eq!(res.retry_after(), wait.map(Duration::from_secs));
    }
}

#[tokio::test]
async fn http1_only_client_completes_a_request() {
    let (url, _) = serve(vec![Reply::ok("hello")]).await;
    let net = Net::new(&NetConfig {
        http1_only: true,
        ..fast_retry_config()
    })
    .unwrap();

    let res = net.send_builder(net.get(url)).await.unwrap();
    assert_eq!(res.text().await.unwrap(), "hello");
}

/// Over HTTPS the protocol is agreed in the TLS handshake, so what matters is
/// what the client offers there. Its first message is not encrypted.
#[tokio::test]
async fn http1_only_does_not_offer_http2() {
    for http1_only in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
        let hello = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            // A TLS record: 5 bytes of header, ending in the length.
            let mut header = [0u8; 5];
            socket.read_exact(&mut header).await.unwrap();
            let mut hello = vec![0u8; usize::from(u16::from_be_bytes([header[3], header[4]]))];
            socket.read_exact(&mut hello).await.unwrap();
            hello
        });
        let net = Net::new(&NetConfig {
            http1_only,
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        })
        .unwrap();
        net.send_builder(net.get(url)).await.unwrap_err();

        let hello = hello.await.unwrap();
        // Protocol names are sent with their length in front.
        let offers = |name: &[u8]| hello.windows(name.len()).any(|w| w == name);
        assert!(offers(b"\x08http/1.1"));
        assert_eq!(offers(b"\x02h2\x08http/1.1"), !http1_only);
    }
}

#[test]
fn unsupported_proxy_schemes_are_refused_up_front() {
    let with_proxy = |proxy: &str| {
        Net::new(&NetConfig {
            proxy: Some(Url::parse(proxy).unwrap()),
            ..NetConfig::default()
        })
    };
    for scheme in ["socks4", "socks4a", "socks5", "socks5h", "ftp"] {
        let err = with_proxy(&format!("{scheme}://user:hunter2@127.0.0.1:1080")).unwrap_err();
        assert!(matches!(err, NetError::Config(_)), "got {err:?}");
        let text = err.to_string();
        assert!(text.contains(&format!("{scheme}://")), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }
    // Typed without `http://`: `user` would be the scheme.
    for proxy in ["user:hunter2@127.0.0.1:1080", "localhost:1080"] {
        let err = with_proxy(proxy).unwrap_err();
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(text.contains("http://proxy.example:8080"), "{text}");
            assert!(
                !text.contains("user") && !text.contains("hunter2"),
                "{text}"
            );
        }
    }
    with_proxy("http://127.0.0.1:8080").unwrap();
    with_proxy("https://127.0.0.1:8080").unwrap();
}

#[tokio::test]
async fn transport_error_messages_leave_out_the_query() {
    let (mut url, _) = serve(vec![Reply::hang_up()]).await;
    url.set_query(Some("sig=s3cr3t"));
    let net = Net::new(&fast_retry_config()).unwrap();

    let err = net.send_builder(net.get(url)).await.unwrap_err();
    let text = err.to_string();
    assert!(text.contains("/file"), "{text}");
    assert!(!text.contains("sig") && !text.contains("s3cr3t"), "{text}");
}

#[tokio::test]
async fn stops_after_max_redirects() {
    let (url, stats) = serve(vec![Reply {
        headers: "Location: /file\r\n",
        ..Reply::status("302 Found")
    }])
    .await;
    let net = Net::new(&NetConfig {
        max_redirects: 2,
        ..fast_retry_config()
    })
    .unwrap();

    let err = net.send_builder(net.get(url)).await.unwrap_err();
    assert!(matches!(err, NetError::Transport(e) if e.is_redirect()));
    assert_eq!(stats.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn get_is_repeated_after_server_errors_and_lost_connections() {
    let (url, stats) = serve(vec![
        Reply::status("500 Internal Server Error"),
        Reply::hang_up(),
        Reply::ok("ok"),
    ])
    .await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let res = net.send_builder(net.get(url)).await.unwrap();
    assert_eq!(res.text().await.unwrap(), "ok");
    assert_eq!(stats.methods(), ["GET", "GET", "GET"]);
}

#[tokio::test]
async fn host_limit_caps_concurrent_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/file", listener.local_addr().unwrap())).unwrap();
    let config = NetConfig {
        max_connections_per_host: 2,
        ..fast_retry_config()
    };
    let net = Net::new(&config).unwrap();

    let tasks: Vec<_> = (0..6)
        .map(|_| {
            let (net, url) = (net.clone(), url.clone());
            // Reads the body inside the task, so that the place is held until
            // it is done.
            tokio::spawn(async move { failure_or_text(&net, url).await })
        })
        .collect();

    // Two are there at once, and never a third before one of them is answered.
    let mut held = VecDeque::new();
    for answered in 0..6 {
        while held.len() < 2.min(6 - answered) {
            held.push_back(next_request(&listener).await);
        }
        assert!(nobody_waits_at(&listener).await, "a third at once");
        answer(held.pop_front().unwrap(), "x").await;
    }
    for task in tasks {
        assert_eq!(task.await.unwrap(), "x");
    }
}

#[tokio::test]
async fn streams_body_in_chunks() {
    let (url, _) = serve(vec![Reply::ok("0123456789")]).await;
    let net = Net::new(&fast_retry_config()).unwrap();

    let mut res = net.send_builder(net.get(url)).await.unwrap();
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, b"0123456789");
}

#[tokio::test]
async fn connection_refused_is_a_transport_error() {
    // Bind then drop to get a port that is (almost certainly) closed.
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .unwrap();

    let err = net.send_builder(net.get(url)).await.unwrap_err();
    assert!(matches!(err, NetError::Transport(_)), "got {err:?}");
}

/// The message of a failed GET of `url` (with a login and a secret in its
/// query), tried once.
async fn failure(mut url: Url, config: NetConfig) -> String {
    url.set_query(Some("sig=s3cr3t"));
    url.set_username("someone").unwrap();
    url.set_password(Some("hunter2")).unwrap();
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..config
    })
    .unwrap();
    let err = match net.send_builder(net.get(url)).await {
        Ok(res) => res.bytes().await.unwrap_err(),
        Err(err) => err,
    };
    for text in [err.to_string(), format!("{err:?}")] {
        for secret in ["sig", "s3cr3t", "someone", "hunter2"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
    err.to_string()
}

/// Accepts connections and writes `reply` after the request, then closes.
async fn raw_server(reply: &'static [u8]) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(reply).await;
            let _ = socket.shutdown().await;
        }
    });
    addr
}

#[tokio::test]
async fn message_names_an_unknown_host() {
    let url = Url::parse("http://no-such-host.invalid/file.bin").unwrap();
    assert_eq!(
        failure(url, NetConfig::default()).await,
        "network error: host not found (http://no-such-host.invalid/file.bin)"
    );
}

#[tokio::test]
async fn message_names_a_refused_connection() {
    // Port 1 is reserved and unused.
    let url = Url::parse("http://127.0.0.1:1/f").unwrap();
    assert_eq!(
        failure(url.clone(), NetConfig::default()).await,
        format!("network error: connection refused ({url})")
    );
}

/// Takes every connection and resets it, after it has read what comes first or
/// without that.
async fn resetting_server(reads: bool) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            if reads {
                let _ = socket.read(&mut [0; 4096]).await;
            }
            socket.set_zero_linger().unwrap();
        }
    });
    addr
}

/// Firewalls that block a site by its name end a connection like this.
#[tokio::test]
async fn a_server_that_resets_the_handshake_was_reached() {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    let net = Net::new(&config).unwrap();
    for reads in [true, false] {
        let addr = resetting_server(reads).await;
        let url = Url::parse(&format!("https://{addr}/f")).unwrap();
        // When the reset comes differs, and with that the error.
        for _ in 0..20 {
            let sent = net.send_builder(net.get(url.clone())).await;
            let err = sent.unwrap_err();
            assert_eq!(err.unreached(), None, "{reads}: {err:?}");
            assert!(!err.is_refused_connection(), "{err}");
            let words = "the secure connection (TLS) failed: the server closed the connection";
            assert!(err.to_string().contains(words), "{err}");
        }
    }
}

/// A plain `http` link has no secure connection that could fail.
#[tokio::test]
async fn a_reset_is_blamed_on_the_secure_connection_only_where_there_is_one() {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    let net = Net::new(&config).unwrap();
    for reads in [true, false] {
        let addr = resetting_server(reads).await;
        let link = |scheme| Url::parse(&format!("{scheme}://{addr}/f")).unwrap();
        // When the reset comes differs, and with that the error.
        for _ in 0..20 {
            let sent = net.send_builder(net.get(link("http"))).await;
            let err = sent.unwrap_err();
            assert_eq!(err.unreached(), None, "{reads}: {err:?}");
            let text = err.to_string();
            assert!(text.contains("closed") && !text.contains("TLS"), "{text}");
        }

        // A reset while the connection is still being made is a matter of
        // chance there. With a handshake it is certain, and the error is the
        // same but for the link.
        let sent = net.send_builder(net.get(link("https"))).await;
        let NetError::Transport(e) = sent.unwrap_err() else {
            panic!("a server is no proxy");
        };
        assert!(e.is_connect(), "{e:?}");
        let err = NetError::Transport(e.with_url(link("http")));
        let words = format!("network error: the server closed the connection (http://{addr}/f)");
        assert_eq!(err.to_string(), words);
        assert_eq!(err.unreached(), None, "somebody was there");
    }
}

#[tokio::test]
async fn replies_are_counted_whatever_they_say() {
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    let net = Net::new(&config).unwrap();
    let there = net.clone();
    let send = async |url: &Url| drop(net.send_builder(net.get(url.clone())).await);

    // Port 1 is reserved and unused.
    send(&Url::parse("http://127.0.0.1:1/f").unwrap()).await;
    let (silent, _) = serve(vec![Reply::hang_up()]).await;
    send(&silent).await;
    assert_eq!(there.answers(), 0);

    let (url, _) = serve(vec![
        Reply::ok("here"),
        Reply::status("404 Not Found"),
        Reply::status("302 Found"),
    ])
    .await;
    send(&url).await;
    assert_eq!(there.answers(), 1);
    send(&url).await;
    assert_eq!(there.answers(), 2);
    let once = net.get(url).build().unwrap();
    net.send_once(once, |_| true).await.unwrap();
    assert_eq!(there.answers(), 3);
}

/// What an error says about whether the server was there: the link it was not
/// reached at, and whether the connection was refused.
#[tokio::test]
async fn an_error_tells_whether_the_server_was_reached() {
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        read_timeout: Duration::from_millis(100),
        ..NetConfig::default()
    })
    .unwrap();
    let failed = async |url: &Url| match net.send_builder(net.get(url.clone())).await {
        Ok(res) => res.bytes().await.unwrap_err(),
        Err(err) => err,
    };

    // Port 1 is reserved and unused.
    let mut url = Url::parse("http://someone@127.0.0.1:1/f?sig=s3cr3t").unwrap();
    let err = failed(&url).await;
    assert_eq!(err.unreached().unwrap().origin(), url.origin());
    assert!(err.is_refused_connection());
    url.set_scheme("https").unwrap();
    assert!(failed(&url).await.unreached().is_some());

    let unknown = Url::parse("https://no-such-host.invalid/f").unwrap();
    let err = failed(&unknown).await;
    assert_eq!(err.unreached(), Some(&unknown));
    assert!(!err.is_refused_connection());

    // Somebody is there: no secure connection, two ways, a hung-up one, half
    // an answer, none in time, and one that is an error.
    let no_tls = raw_server(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
    let closes = raw_server(b"").await;
    let half = raw_server(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf").await;
    let slow = Reply {
        delay: Duration::from_secs(5),
        ..Reply::ok("late")
    };
    let (slow, _) = serve(vec![slow]).await;
    let (gone, _) = serve(vec![Reply::status("404 Not Found")]).await;
    for url in [
        format!("https://{no_tls}/f"),
        format!("https://{closes}/f"),
        format!("http://{closes}/f"),
        format!("http://{half}/f"),
        slow.into(),
        gone.into(),
    ] {
        let err = failed(&Url::parse(&url).unwrap()).await;
        assert_eq!(err.unreached(), None, "{url}: {err}");
        assert!(!err.is_refused_connection(), "{url}: {err}");
    }
}

#[tokio::test]
async fn message_names_a_timeout() {
    let config = NetConfig {
        read_timeout: Duration::from_millis(100),
        ..NetConfig::default()
    };
    // No reply at all.
    let (url, _) = serve(vec![Reply {
        delay: Duration::from_secs(5),
        ..Reply::ok("late")
    }])
    .await;
    let text = failure(url, config.clone()).await;
    assert!(
        text.starts_with("network error: timed out waiting for the server ("),
        "{text}"
    );

    // A reply that stops half way.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/f", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        let head = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf";
        socket.write_all(head).await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let text = failure(url, config).await;
    assert!(
        text.starts_with("network error: timed out waiting for the server ("),
        "{text}"
    );
}

#[tokio::test]
async fn message_names_a_tls_failure() {
    // A plain HTTP server, and one that hangs up on the handshake.
    for reply in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], b""] {
        let addr = raw_server(reply).await;
        let url = Url::parse(&format!("https://{addr}/f")).unwrap();
        let text = failure(url, NetConfig::default()).await;
        assert!(
            text.starts_with("network error: the secure connection (TLS) failed: "),
            "{text}"
        );
        assert!(text.ends_with(&format!("(https://{addr}/f)")), "{text}");
    }
}

#[tokio::test]
async fn message_names_too_many_redirects() {
    let (url, _) = serve(vec![Reply {
        headers: "Location: /file?sig=s3cr3t\r\n",
        ..Reply::status("302 Found")
    }])
    .await;
    assert_eq!(
        failure(url.clone(), NetConfig::default()).await,
        format!("network error: too many redirects ({url})")
    );
}

/// The link that failed is the one to name. The first one did answer.
#[tokio::test]
async fn message_names_the_link_a_redirect_led_to() {
    for (location, message) in [
        (
            "Location: http://no-such-host.invalid/x?sig=s3cr3t\r\n",
            "host not found (http://no-such-host.invalid/x)",
        ),
        // Port 1 is reserved and unused.
        (
            "Location: http://someone:hunter2@127.0.0.1:1/y\r\n",
            "connection refused (http://127.0.0.1:1/y)",
        ),
    ] {
        let (url, _) = serve(vec![
            Reply {
                headers: "Location: /file\r\n",
                ..Reply::status("302 Found")
            },
            Reply {
                headers: location,
                ..Reply::status("302 Found")
            },
        ])
        .await;
        assert_eq!(
            failure(url, NetConfig::default()).await,
            format!("network error: {message}")
        );
    }

    // The last redirect allowed leads to /b, which sends another.
    let (url, _) = serve(vec![
        Reply {
            headers: "Location: /b\r\n",
            ..Reply::status("302 Found")
        },
        Reply {
            headers: "Location: /c\r\n",
            ..Reply::status("302 Found")
        },
    ])
    .await;
    let config = NetConfig {
        max_redirects: 1,
        ..NetConfig::default()
    };
    assert_eq!(
        failure(url.clone(), config).await,
        format!(
            "network error: too many redirects ({})",
            url.join("/b").unwrap()
        )
    );
}

#[tokio::test]
async fn message_names_a_connection_that_closed_early() {
    for reply in [
        // No reply, half a head, half a body, half of a chunked body.
        &b""[..],
        b"HTTP/1.1 200 OK\r\nContent-",
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\na\r\nhalf",
    ] {
        let url = Url::parse(&format!("http://{}/f", raw_server(reply).await)).unwrap();
        assert_eq!(
            failure(url.clone(), NetConfig::default()).await,
            format!("network error: the connection closed before the reply was complete ({url})"),
            "after {:?}",
            String::from_utf8_lossy(reply)
        );
    }
}

#[tokio::test]
async fn message_names_a_reply_that_is_not_http() {
    let random: Vec<u8> = (0..=255).rev().cycle().take(4096).collect();
    for reply in [
        random.leak(),
        &b"SSH-2.0-OpenSSH_9.9\r\n"[..],
        b"<html>hello</html>",
        &[0; 100],
        b"HTTP/1.1 200 OK\r\nno colon in this line\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: ten\r\n\r\n",
        // Fine up to the first size in the body.
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nten\r\nhello",
    ] {
        let url = Url::parse(&format!("http://{}/f", raw_server(reply).await)).unwrap();
        assert_eq!(
            failure(url.clone(), NetConfig::default()).await,
            format!("network error: the server's reply was not valid HTTP ({url})"),
            "after {:?}",
            String::from_utf8_lossy(&reply[..reply.len().min(80)])
        );
    }
}

#[tokio::test]
async fn message_names_a_reply_that_cannot_be_unpacked() {
    let reply = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 5\r\n\r\nhello";
    let url = Url::parse(&format!("http://{}/f", raw_server(reply).await)).unwrap();
    assert_eq!(
        failure(url.clone(), NetConfig::default()).await,
        format!("network error: the server's reply could not be unpacked ({url})")
    );
}

#[tokio::test]
async fn a_file_is_handed_over_as_it_was_sent() {
    // "hello", packed.
    let reply = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 25\r\n\r\n\
        \x1f\x8b\x08\0\0\0\0\0\x02\x03\xcb\x48\xcd\xc9\xc9\x07\0\x86\xa6\x10\x36\x05\0\0\0";
    let net = Net::new(&fast_retry_config()).unwrap();
    for (options, unpacked) in [
        (SendOptions::new(), true),
        (SendOptions::new().file(), false),
        (SendOptions::new().file_part(), false),
    ] {
        let url = Url::parse(&format!("http://{}/f", raw_server(reply).await)).unwrap();
        let request = net.get(url).build().unwrap();
        let reply = net.send_with(request, &options).await.unwrap();
        assert_eq!(reply.headers().contains_key("content-encoding"), !unpacked);
        assert_eq!(reply.content_length(), (!unpacked).then_some(25));
        let body = reply.bytes().await.unwrap();
        assert_eq!(body == "hello", unpacked);
        assert_eq!(body.starts_with(b"\x1f\x8b"), !unpacked);
    }
}

#[tokio::test]
async fn message_names_a_link_that_is_not_http() {
    let url = Url::parse("ftp://files.example/f").unwrap();
    assert_eq!(
        failure(url, NetConfig::default()).await,
        "network error: the link can't be fetched (ftp://files.example/f)"
    );
}

#[tokio::test]
async fn a_reply_prints_no_secrets() {
    let (mut url, _) = serve(vec![Reply {
        headers: "Set-Cookie: session=s3cr3t\r\n",
        ..Reply::ok("hello")
    }])
    .await;
    url.set_query(Some("sig=s3cr3t"));
    let net = Net::new(&fast_retry_config()).unwrap();
    let text = format!("{:?}", net.send_builder(net.get(url)).await.unwrap());
    assert!(
        text.contains("status: 200") && text.contains("/file"),
        "{text}"
    );
    assert!(!text.contains("s3cr3t"), "{text}");
}

#[tokio::test]
async fn chunk_errors_name_the_link() {
    let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf";
    let url = Url::parse(&format!("http://{}/f", raw_server(reply).await)).unwrap();
    let net = Net::new(&fast_retry_config()).unwrap();
    let mut res = net.send_builder(net.get(url.clone())).await.unwrap();
    let err = loop {
        match res.chunk().await {
            Ok(chunk) => assert!(chunk.is_some(), "a cut body must not end cleanly"),
            Err(err) => break err,
        }
    };
    assert_eq!(
        err.to_string(),
        format!("network error: the connection closed before the reply was complete ({url})")
    );
}

/// The body of a refusal is extra: whatever is wrong with it, what came of it
/// is returned, and soon.
#[tokio::test]
async fn text_within_takes_what_arrives() {
    const LONGEST: Duration = Duration::from_secs(20);
    let net = Net::new(&fast_retry_config()).unwrap();
    let read = async |url: Url, limit| {
        let res = net.send_builder_any(net.get(url)).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        // The head comes in one piece with all there will be of the body, so
        // nothing is under way any more and the clock can stop. It goes on
        // only when there is nothing else to do, to the end of the next wait.
        tokio::time::pause();
        let start = Instant::now();
        let text = res.text_within(LONGEST, limit).await;
        let took = start.elapsed();
        tokio::time::resume();
        (text, took)
    };

    // Whole, and longer than wanted.
    let whole = Reply {
        body: "removed",
        ..Reply::status("404 Not Found")
    };
    let (url, _) = serve(vec![whole]).await;
    let (text, took) = read(url.clone(), 100).await;
    assert_eq!((&*text, took), ("removed", Duration::ZERO));
    let (text, took) = read(url, 3).await;
    assert_eq!((&*text, took), ("rem", Duration::ZERO));

    // Broken off.
    let cut = b"HTTP/1.1 404 Not Found\r\nContent-Length: 10\r\n\r\nhalf";
    let url = Url::parse(&format!("http://{}/f", raw_server(cut).await)).unwrap();
    assert_eq!(read(url, 100).await.0, "half");

    // Stalled.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/f", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        socket.write_all(cut).await.unwrap();
        // Stays open for as long as the client does.
        let _ = socket.read(&mut [0]).await;
    });
    let (text, took) = read(url, 100).await;
    // A timer ends on a whole millisecond.
    assert_eq!((&*text, took.as_secs()), ("half", LONGEST.as_secs()));
}

#[tokio::test]
async fn message_names_an_invalid_header() {
    let net = Net::new(&fast_retry_config()).unwrap();
    let url = Url::parse("http://127.0.0.1:1/f?sig=s3cr3t").unwrap();
    for (name, value, what) in [
        ("X-Bad Name", "v", "name"),
        ("X-Name", "line\nbreak", "value"),
    ] {
        let request = net.get(url.clone()).header(name, value);
        let text = net.send_builder(request).await.unwrap_err().to_string();
        assert!(
            text.starts_with(&format!(
                "network error: invalid header {what} in the request"
            )),
            "{text}"
        );
        assert!(!text.contains("s3cr3t"), "{text}");
    }
}

/// Real HTTPS through rustls + ring. Needs the internet, so it only runs with
/// `cargo test -- --ignored`.
#[tokio::test]
#[ignore = "needs network"]
async fn real_https_request() {
    let net = Net::new(&NetConfig::default()).unwrap();
    let res = net
        .send_builder(net.get(Url::parse("https://example.com/").unwrap()))
        .await
        .unwrap();
    assert!(res.text().await.unwrap().contains("Example Domain"));
}
