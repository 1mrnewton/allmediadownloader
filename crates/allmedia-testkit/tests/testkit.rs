//! The test servers, checked with the real HTTP client.

#![allow(clippy::unwrap_used)]

use std::{sync::atomic::Ordering, time::Duration};

use allmedia_net::{Method, Net, NetConfig, RetryPolicy, StatusCode, Url, header};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages, serve_pages_logged};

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

#[tokio::test]
async fn a_second_file_has_its_own_length_etag_and_bytes() {
    let server = serve(ServerConfig::new(100)).await;
    let other = server.add_file("/other.bin", 250, "\"other\"");
    let net = net();

    let res = ranged(&net, server.url_for("/other.bin"), None).await;
    assert_eq!(res.headers().get(header::ETAG).unwrap(), "\"other\"");
    assert_eq!(
        res.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 5-9/250"
    );
    assert_eq!(res.bytes().await.unwrap(), other[5..10]);
    assert!(other.iter().zip(server.body.iter()).all(|(a, b)| a != b));

    // The main file is untouched, and the second one outlives its link.
    let res = ranged(&net, server.url(), None).await;
    assert_eq!(res.bytes().await.unwrap(), server.body[5..10]);
    *server.state.valid_path.lock().unwrap() = "/moved".into();
    ranged(&net, server.url_for("/other.bin"), None).await;
}

#[tokio::test]
async fn a_file_of_the_tests_own_is_served_until_its_link_expires() {
    let server = serve(ServerConfig::new(100)).await;
    let body = server.add_body("/own?sig=1", b"0123456789".to_vec(), "\"own\"");
    let net = net();
    let url = server.url_for("/own?sig=1");
    let res = ranged(&net, url.clone(), None).await;
    assert_eq!(res.bytes().await.unwrap(), body[5..10]);

    server.expire("/own?sig=1");
    let error = net.send_builder(net.get(url)).await.unwrap_err();
    assert_eq!(error.status(), Some(StatusCode::FORBIDDEN));
    ranged(&net, server.url(), None).await;
}

#[tokio::test]
async fn a_protected_path_wants_its_password_on_every_request() {
    let server = serve(ServerConfig::new(1000)).await;
    let url = server.require_basic_auth("/file.bin", "user", "p@ss:word");
    assert_eq!(url, server.url(), "returned without credentials");
    let net = net();

    // No header, another scheme, the wrong password: all 401.
    for wrong in [None, Some("Bearer abc"), Some("Basic dXNlcjpub3Bl")] {
        let mut b = net.get(url.clone());
        if let Some(value) = wrong {
            b = b.header("Authorization", value);
        }
        let err = net.send_builder(b).await.unwrap_err();
        assert_eq!(err.status(), Some(StatusCode::UNAUTHORIZED), "{wrong:?}");
    }
    assert_eq!(server.state.unauthorized.load(Ordering::SeqCst), 3);

    // base64("user:p@ss:word")
    let b = net
        .get(url)
        .header("Authorization", "Basic dXNlcjpwQHNzOndvcmQ=")
        .header("Range", "bytes=5-9");
    let res = net.send_builder(b).await.unwrap();
    assert_eq!(res.bytes().await.unwrap(), server.body[5..10]);

    // Other paths are not protected, and a protected redirect is refused
    // before it redirects.
    server.add_file("/open.bin", 10, "\"o\"");
    ranged(&net, server.url_for("/open.bin"), None).await;
    server.redirect("/go", "/open.bin");
    server.require_basic_auth("/go", "a", "b");
    let err = net
        .send_builder(net.get(server.url_for("/go")))
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(StatusCode::UNAUTHORIZED));
}

#[tokio::test]
async fn a_path_that_wants_a_cookie() {
    let server = serve(ServerConfig::new(100)).await;
    let net = net();
    server.require_cookie("/file.bin", "pass=1");
    for (cookies, is_let_in) in [
        (None, false),
        (Some("pass=12"), false),
        (Some("a=b; pass=1"), true),
    ] {
        let mut b = net.get(server.url());
        if let Some(cookies) = cookies {
            b = b.header("Cookie", cookies);
        }
        let status = net.send_builder(b).await.map_err(|e| e.status());
        match is_let_in {
            true => assert!(status.is_ok(), "{cookies:?}"),
            false => assert_eq!(status.unwrap_err(), Some(StatusCode::FORBIDDEN)),
        }
    }
}

#[tokio::test]
async fn a_stream_has_no_length_and_no_ranges() {
    let server = serve(ServerConfig::new(100)).await;
    let stream = server.add_stream("/live", 40 * 1024);
    let net = net();

    let b = net
        .get(server.url_for("/live"))
        .header("Range", "bytes=5-9");
    let res = net.send_builder(b).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.content_length(), None);
    assert!(res.headers().get(header::CONTENT_RANGE).is_none());
    assert!(res.headers().get(header::ETAG).is_none());
    assert_eq!(res.bytes().await.unwrap(), stream[..]);
}

#[tokio::test]
async fn connections_and_bytes_are_counted_per_path() {
    let server = serve(ServerConfig::new(256 * 1024)).await;
    server.add_file("/other.bin", 256 * 1024, "\"other\"");
    let gate = server.hold("/file.bin", 16 * 1024);
    let _other = server.hold("/other.bin", 16 * 1024);
    let net = net();

    let mut main = Vec::new();
    for _ in 0..3 {
        let mut res = net.send_builder(net.get(server.url())).await.unwrap();
        res.chunk().await.unwrap();
        main.push(res);
    }
    let mut other = net
        .send_builder(net.get(server.url_for("/other.bin")))
        .await
        .unwrap();
    other.chunk().await.unwrap();

    assert_eq!(server.state.active_on("/file.bin"), 3);
    assert_eq!(server.state.active_on("/other.bin"), 1);
    assert_eq!(server.state.active_on("/nothing"), 0);
    assert_eq!(server.state.active.load(Ordering::SeqCst), 4);
    assert!(server.state.bytes_served_on("/file.bin") >= 3 * 16 * 1024);
    assert!(server.state.bytes_served_on("/other.bin") >= 16 * 1024);

    // Closed connections leave the count once the server writes again.
    drop(main);
    gate.open();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while server.state.active_on("/file.bin") > 0 {
        assert!(std::time::Instant::now() < deadline, "still counted");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.state.max_active_on("/file.bin"), 3);
    assert_eq!(server.state.active_on("/other.bin"), 1);
}

#[tokio::test]
async fn connections_beyond_the_cap_get_the_chosen_status() {
    let server = serve(ServerConfig::new(256 * 1024)).await;
    let gate = server.hold("/file.bin", 16 * 1024);
    server.state.max_conns.store(1, Ordering::SeqCst);
    let net = net();
    let whole = || net.get(server.url()).header("Range", "bytes=0-");
    let mut first = net.send_builder(whole()).await.unwrap();
    first.chunk().await.unwrap();

    // 429 unless told otherwise.
    let refused = net.send_builder(whole()).await.unwrap_err();
    assert_eq!(refused.status(), Some(StatusCode::TOO_MANY_REQUESTS));
    for status in [403, 503] {
        server.state.cap_status.store(status, Ordering::SeqCst);
        let refused = net.send_builder(whole()).await.unwrap_err();
        assert_eq!(refused.status().unwrap(), status);
    }
    // The probe is let in.
    let probe = net.get(server.url()).header("Range", "bytes=0-0");
    net.send_builder(probe).await.unwrap();
    assert_eq!(server.state.rejected.load(Ordering::SeqCst), 3);

    // A closed connection frees its place.
    drop(first);
    gate.open();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while net.send_builder(whole()).await.is_err() {
        assert!(std::time::Instant::now() < deadline, "still refused");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn an_expired_link_can_let_open_transfers_run_on() {
    let server = serve(ServerConfig::new(512 * 1024)).await;
    let net = net();
    let old = server.url();
    for (run_on, status) in [(true, 410), (false, 403)] {
        *server.state.valid_path.lock().unwrap() = old.path().into();
        server.state.expired_run_on.store(run_on, Ordering::SeqCst);
        server.state.expired_status.store(status, Ordering::SeqCst);
        let gate = server.hold("/file.bin", 16 * 1024);
        let mut open = net.send_builder(net.get(old.clone())).await.unwrap();
        open.chunk().await.unwrap();
        *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();

        let refused = net.send_builder(net.get(old.clone())).await.unwrap_err();
        assert_eq!(refused.status().unwrap(), status);
        gate.open();
        assert_eq!(open.bytes().await.is_ok(), run_on);
    }
}

#[tokio::test]
async fn a_file_can_claim_to_be_larger_than_it_is() {
    let server = serve(ServerConfig::new(100)).await;
    server.state.announced_len.store(1 << 43, Ordering::SeqCst);
    let net = net();
    let part = ranged(&net, server.url(), None).await;
    let claimed = part.headers().get(header::CONTENT_RANGE).unwrap().clone();
    assert_eq!(claimed, "bytes 5-9/8796093022208");
    assert_eq!(part.bytes().await.unwrap(), server.body[5..10]);
    let whole = net.send_builder(net.get(server.url())).await.unwrap();
    assert_eq!(whole.content_length(), Some(1 << 43));
}

#[tokio::test]
async fn one_path_can_be_throttled_on_its_own() {
    let server = serve(ServerConfig::new(160 * 1024)).await;
    let other = server.add_file("/slow.bin", 160 * 1024, "\"slow\"");
    server.set_chunk_delay("/slow.bin", Duration::from_millis(40));
    let net = net();

    // Ten chunks with 40 ms after each: the slow file can't arrive in less
    // than 0.36 s. The main file has no delay; it is only checked to arrive.
    let start = std::time::Instant::now();
    let res = net
        .send_builder(net.get(server.url_for("/slow.bin")))
        .await
        .unwrap();
    assert_eq!(res.bytes().await.unwrap(), other[..]);
    assert!(
        start.elapsed() >= Duration::from_millis(360),
        "{:?}",
        start.elapsed()
    );
    let res = net.send_builder(net.get(server.url())).await.unwrap();
    assert_eq!(res.bytes().await.unwrap(), server.body[..]);
}

/// Reads the body until so many bytes are there.
async fn read(res: &mut allmedia_net::NetResponse, bytes: usize) -> Vec<u8> {
    let mut got = Vec::new();
    while got.len() < bytes {
        got.extend_from_slice(&res.chunk().await.unwrap().expect("more to come"));
    }
    got
}

#[tokio::test]
async fn a_gate_holds_every_transfer_on_its_path_until_it_is_opened() {
    const LEN: usize = 200 * 1024;
    const AFTER: usize = 32 * 1024;
    let server = serve(ServerConfig::new(LEN)).await;
    let other = server.add_file("/other.bin", LEN, "\"other\"");
    // Not a multiple of the pieces: no more than that is sent.
    let gate = server.hold("/file.bin", AFTER as u64 + 5000);
    let net = net();

    // The probe, a transfer that ends before the gate, and another path.
    let probe = net.get(server.url()).header("Range", "bytes=0-0");
    let probe = net.send_builder(probe).await.unwrap();
    assert_eq!(probe.bytes().await.unwrap(), server.body[..1]);
    let short = ranged(&net, server.url(), None).await;
    assert_eq!(short.bytes().await.unwrap(), server.body[5..10]);
    let free = net.get(server.url_for("/other.bin"));
    let free = net.send_builder(free).await.unwrap();
    assert_eq!(free.bytes().await.unwrap(), other[..]);
    assert_eq!(gate.held(), 0);

    let mut whole = net.send_builder(net.get(server.url())).await.unwrap();
    let part = net.get(server.url()).header("Range", "bytes=1000-");
    let mut part = net.send_builder(part).await.unwrap();
    gate.holds(2).await;
    assert_eq!(gate.held(), 2);
    // The probe, the short one, and the two that are held.
    let sent = 1 + 5 + 2 * AFTER as u64;
    assert_eq!(server.state.bytes_served_on("/file.bin"), sent);
    assert_eq!(server.state.active_on("/file.bin"), 2);

    // Everything sent so far can be read, and after that the rest.
    let mut got = [read(&mut whole, AFTER).await, read(&mut part, AFTER).await];
    assert_eq!([got[0].len(), got[1].len()], [AFTER, AFTER]);
    gate.open();
    got[0].extend_from_slice(&whole.bytes().await.unwrap());
    got[1].extend_from_slice(&part.bytes().await.unwrap());
    assert!(got[0] == server.body[..] && got[1] == server.body[1000..]);
    assert_eq!(gate.held(), 0);
    // It stays open.
    let later = net.send_builder(net.get(server.url())).await.unwrap();
    assert_eq!(later.bytes().await.unwrap(), server.body[..]);
}

#[tokio::test]
async fn a_transfer_held_by_two_gates_needs_both_and_meets_what_changed_meanwhile() {
    let server = serve(ServerConfig::new(256 * 1024)).await;
    let (first, all) = (
        server.hold_first("/file.bin", 16 * 1024),
        server.hold("/file.bin", 16 * 1024),
    );
    let net = net();
    let part = |range: &str| net.get(server.url()).header("Range", range);
    let slow = net.send_builder(part("bytes=0-")).await.unwrap();
    let fast = net.send_builder(part("bytes=65536-")).await.unwrap();
    tokio::join!(first.holds(1), all.holds(1));

    all.open();
    assert_eq!(fast.bytes().await.unwrap(), server.body[65536..]);
    assert_eq!(first.held(), 1);
    assert_eq!(server.state.active_on("/file.bin"), 1);

    // The link expires while it is held: it gets not one byte more.
    let sent = server.state.bytes_served_on("/file.bin");
    *server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
    first.open();
    assert!(slow.bytes().await.is_err(), "cut off");
    assert_eq!(server.state.bytes_served_on("/file.bin"), sent);
}

#[tokio::test]
async fn replacing_the_main_file_cuts_open_transfers() {
    let server = serve(ServerConfig::new(64 * 1024)).await;
    let gate = server.hold("/file.bin", 16 * 1024);
    let net = net();

    let mut res = net.send_builder(net.get(server.url())).await.unwrap();
    let first = res.chunk().await.unwrap().unwrap();
    let new = server.replace_file(1000, "\"v2\"");
    gate.open();
    let mut got = first.len();
    let cut = loop {
        match res.chunk().await {
            Ok(Some(chunk)) => got += chunk.len(),
            Ok(None) => break false,
            Err(_) => break true,
        }
    };
    assert!(cut, "the old transfer ran to the end ({got} bytes)");

    let res = ranged(&net, server.url(), None).await;
    assert_eq!(res.headers().get(header::ETAG).unwrap(), "\"v2\"");
    assert_eq!(
        res.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 5-9/1000"
    );
    assert_eq!(res.bytes().await.unwrap(), new[5..10]);
}

#[tokio::test]
async fn pages_answer_200_by_exact_path_and_404_otherwise() {
    let base = serve_pages(vec![Page::new("/a?x=1", "text/html", "<p>hi</p>")]).await;
    let net = net();
    let url = |path: &str| Url::parse(&format!("{base}{path}")).unwrap();

    let res = net.send_builder(net.get(url("/a?x=1"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html"
    );
    assert_eq!(res.text().await.unwrap(), "<p>hi</p>");

    let err = net.send_builder(net.get(url("/a"))).await.unwrap_err();
    assert_eq!(err.status(), Some(StatusCode::NOT_FOUND));
}

#[tokio::test]
async fn pages_can_have_a_status_and_extra_headers() {
    let server = serve_pages_logged(vec![
        Page::new("/limited", "application/json", r#"{"error":"slow down"}"#)
            .with_status(429)
            .with_header("Retry-After", "7"),
        Page::new("/login", "text/html", "ok")
            .with_header("Set-Cookie", "a=1")
            .with_header("Set-Cookie", "b=2"),
        Page::redirect("/old", "/login"),
    ])
    .await;
    let net = net();
    let url = |path: &str| Url::parse(&format!("{}{path}", server.base)).unwrap();

    // The client reports error statuses as errors; ask the server directly
    // to see the headers and the body.
    let err = net
        .send_builder(net.get(url("/limited")))
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(StatusCode::TOO_MANY_REQUESTS));
    let raw = raw_get(&server.base, "/limited").await;
    assert!(
        raw.starts_with("HTTP/1.1 429 Too Many Requests\r\n"),
        "{raw}"
    );
    assert!(raw.contains("\r\nRetry-After: 7\r\n"), "{raw}");
    assert!(raw.ends_with(r#"{"error":"slow down"}"#), "{raw}");

    let get = net.get(url("/old")).header("X-Test", "1");
    let res = net.send_builder(get).await.unwrap();
    assert_eq!(res.url().path(), "/login");
    let cookies: Vec<_> = res.headers().get_all(header::SET_COOKIE).iter().collect();
    assert_eq!(cookies, ["a=1", "b=2"]);

    // The log has every request, found or not, with its headers.
    assert_eq!(server.requests_to("/old")[0].header("x-test"), Some("1"));
    assert_eq!(server.requests_to("/login").len(), 1);
    assert_eq!(server.requests_to("/limited").len(), 2);
}

/// One `GET` over a plain socket; returns the whole response as text.
async fn raw_get(base: &str, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = base.strip_prefix("http://").unwrap();
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n");
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut out = String::new();
    socket.read_to_string(&mut out).await.unwrap();
    out
}
