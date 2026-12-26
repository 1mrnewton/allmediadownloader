//! `ExtractCx` requests over real HTTP, against local servers.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Extractor, Generic, Url};
use allmedia_net::{
    HopHeaders, Net, NetConfig, RetryPolicy,
    header::{COOKIE, HeaderMap},
};
use allmedia_testkit::{Page, serve_pages, serve_pages_logged};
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
async fn head_asks_for_the_headers_only() {
    let (url, request) = serve_once("200 OK", "").await;
    let cx = cx().with_link_headers(&url, &[("Cookie".into(), "sid=1".into())]);
    let response = cx.head(&url, &[("X-Client", "web")]).await.expect("head");
    assert_eq!(response.status().as_u16(), 200);

    let request = request.await.expect("request").to_ascii_lowercase();
    assert!(request.starts_with("head /api "), "{request}");
    assert!(request.contains("x-client: web"), "{request}");
    assert!(request.contains("cookie: sid=1"), "{request}");
}

#[tokio::test]
async fn a_redirect_leaves_the_links_headers_on_its_origin() {
    let second = serve_pages_logged(vec![Page::new("/page", "text/html", "second")]).await;
    let first = serve_pages_logged(vec![
        Page::redirect("/away", &format!("{}/page", second.base)),
        Page::redirect("/here", "/page"),
        Page::new("/page", "text/html", "first"),
    ])
    .await;
    let back = serve_pages_logged(vec![Page::redirect(
        "/back",
        &format!("{}/page", first.base),
    )])
    .await;
    let start = serve_pages_logged(vec![Page::redirect(
        "/start",
        &format!("{}/back", back.base),
    )])
    .await;

    let given = [
        ("X-Token", "own-1"),
        ("Cookie", "own-2"),
        ("Referer", "https://own-3.example/"),
    ];
    let given = given.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let link = |base: &str, path: &str| Url::parse(&format!("{base}{path}")).expect("a link");
    let all = |r: &allmedia_testkit::RequestRecord| {
        given
            .iter()
            .all(|(name, value)| r.header(name) == Some(value))
    };
    let none = |r: &allmedia_testkit::RequestRecord| !format!("{r:?}").contains("own-");

    // To a second origin, for each way of asking.
    let away = link(&first.base, "/away");
    let cx = cx().with_link_headers(&away, &given);
    cx.get_text(&away, &[]).await.expect("page");
    cx.get_any(&away, &[]).await.expect("page");
    cx.head(&away, &[]).await.expect("page");
    let asked = first.requests_to("/away");
    assert!(asked.len() == 3 && asked.iter().all(all), "{asked:?}");
    let asked = second.requests_to("/page");
    assert!(asked.len() == 3 && asked.iter().all(none), "{asked:?}");

    // On the same origin they go along.
    let here = link(&first.base, "/here");
    cx.get_text(&here, &[]).await.expect("page");
    let asked = first.requests_to("/page");
    assert!(asked.len() == 1 && asked.iter().all(all), "{asked:?}");

    // Over two others to the first, which isn't their origin here.
    let start_link = link(&start.base, "/start");
    let cx = self::cx().with_link_headers(&start_link, &given);
    cx.get_text(&start_link, &[]).await.expect("page");
    assert!(start.requests_to("/start").iter().all(all));
    assert!(back.requests_to("/back").iter().all(none));
    assert!(none(&first.requests_to("/page")[1]));
}

#[tokio::test]
async fn headers_made_for_a_link_go_to_that_one() {
    let second = serve_pages_logged(vec![Page::new("/page", "text/html", "second")]).await;
    let first = serve_pages_logged(vec![Page::redirect(
        "/away",
        &format!("{}/page", second.base),
    )])
    .await;
    // As cookies are added to those that a request has already.
    let cx = cx().with_hop_headers(HopHeaders::new(|url, headers| {
        let own = headers.get(COOKIE).map(|own| own.to_str().expect("text"));
        let both = format!("{};{}", own.unwrap_or_default(), url.port().expect("port"));
        HeaderMap::from_iter([(COOKIE, both.parse().expect("value"))])
    }));
    let away = Url::parse(&format!("{}/away", first.base)).expect("url");
    let own = [("Cookie", "own=1")];
    cx.get(&away, &own).await.expect("page");
    cx.get_any(&away, &own).await.expect("page");
    cx.head(&away, &own).await.expect("page");
    cx.post(&away, &own, "a").await.expect("page");
    cx.post_any(&away, &own, "a").await.expect("page");
    for (server, path, own) in [(&first, "/away", "own=1"), (&second, "/page", "")] {
        let port = server.base.rsplit(':').next().expect("port");
        let asked = server.requests_to(path);
        assert_eq!(asked.len(), 5);
        for asked in asked {
            assert_eq!(asked.header("cookie"), Some(&*format!("{own};{port}")));
        }
    }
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

/// A page with a video: `head`, then the title as these bytes.
fn page(head: &str, title: &[u8]) -> Vec<u8> {
    [
        b"<!DOCTYPE html><html><head>",
        head.as_bytes(),
        b"<title>",
        title,
        b"</title><meta property=\"og:video\" content=\"/clip.mp4\"></head></html>",
    ]
    .concat()
}

/// The title the generic extractor gives a page served like this.
async fn title(cx: &ExtractCx, content_type: &str, body: Vec<u8>) -> String {
    let base = serve_pages(vec![Page::new("/watch", content_type, body)]).await;
    let url = Url::parse(&format!("{base}/watch")).expect("url");
    let found = Generic.extract(cx, &url).await.expect(content_type);
    let Extraction::Media(info) = found else {
        panic!("{content_type}: expected media");
    };
    assert_eq!(info.formats[0].url.path(), "/clip.mp4");
    info.title
}

#[tokio::test]
async fn titles_in_the_encodings_of_the_web() {
    const HTML: &str = "text/html";
    const RUSSIAN: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2 \xec\xe8\xf0";
    let utf_16 = |mark: [u8; 2], unit: fn(u16) -> [u8; 2]| {
        let page = String::from_utf8(page("", "Привет, 世界".as_bytes())).expect("UTF-8");
        let mut bytes = mark.to_vec();
        bytes.extend(page.encode_utf16().flat_map(unit));
        bytes
    };
    let marked = [&b"\xef\xbb\xbf"[..], &page("", "Привет, 世界".as_bytes())].concat();

    let cx = cx();
    for (what, content_type, body, want) in [
        (
            "windows-1251 by its header",
            "text/html; charset=windows-1251",
            page("", RUSSIAN),
            "Привет мир",
        ),
        (
            "windows-1251 by its <meta charset>",
            HTML,
            page("<meta charset=\"windows-1251\">", RUSSIAN),
            "Привет мир",
        ),
        (
            "windows-1251 by its <meta http-equiv>",
            HTML,
            page(
                "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=windows-1251\">",
                RUSSIAN,
            ),
            "Привет мир",
        ),
        (
            // Two of these letters end in the byte of a backslash.
            "Shift_JIS",
            HTML,
            page(
                "<meta charset=\"Shift_JIS\">",
                b"\x97\\\x8d\x90\x95\xd2 \x95\\\x83\\",
            ),
            "予告編 表ソ",
        ),
        (
            "GBK",
            "text/html; charset=GBK",
            page("", b"\xca\xd3\xc6\xb5\xb1\xea\xcc\xe2"),
            "视频标题",
        ),
        (
            "EUC-KR",
            HTML,
            page(
                "<meta charset='euc-kr'>",
                b"\xbe\xc8\xb3\xe7 \xbc\xbc\xbb\xf3",
            ),
            "안녕 세상",
        ),
        (
            "ISO-8859-1 without a word",
            HTML,
            page("", b"\xc9t\xe9 \xe0 la plage"),
            "Été à la plage",
        ),
        (
            "UTF-8 without a word",
            HTML,
            page("", "Привет, 世界".as_bytes()),
            "Привет, 世界",
        ),
        (
            "UTF-8 with a mark, and a header that is wrong",
            "text/html; charset=iso-8859-1",
            marked,
            "Привет, 世界",
        ),
        (
            "UTF-16, little end first",
            HTML,
            utf_16([0xff, 0xfe], u16::to_le_bytes),
            "Привет, 世界",
        ),
        (
            "UTF-16, big end first",
            HTML,
            utf_16([0xfe, 0xff], u16::to_be_bytes),
            "Привет, 世界",
        ),
    ] {
        assert_eq!(title(&cx, content_type, body).await, want, "{what}");
    }
}

#[tokio::test]
async fn json_is_utf_8_whatever_its_header_says() {
    const REPLY: &str = r#"{"title":"Привет, 世界"}"#;
    let types = [
        "application/json; charset=windows-1251",
        "application/json; charset=utf-16",
        "text/html; charset=windows-1251",
        "text/javascript; charset=iso-8859-1",
    ];
    let paths = ["/0", "/1", "/2", "/3"];
    let pages = paths.iter().zip(types);
    let base = serve_pages(pages.map(|(p, t)| Page::new(p, t, REPLY)).collect()).await;
    let cx = cx();
    for (path, content_type) in paths.iter().zip(types) {
        let url = Url::parse(&format!("{base}{path}")).expect("url");
        let reply: Value = cx.get_json("test", &url, &[]).await.expect(content_type);
        assert_eq!(reply["title"], "Привет, 世界", "{content_type}");
        let reply: Value = cx
            .post_json("test", &url, &[], &json!({}))
            .await
            .expect(content_type);
        assert_eq!(reply["title"], "Привет, 世界", "{content_type}");
    }
}

/// The limit is on the bytes of a page, not on the text they make.
#[tokio::test]
async fn a_page_is_cut_at_the_limit_whatever_its_encoding() {
    const LIMIT: usize = 100;
    let base = serve_pages(vec![
        Page::new("/ascii", "text/html", vec![b'a'; 300]),
        // One byte a letter here, two in the text.
        Page::new("/1251", "text/html; charset=windows-1251", vec![0xcf; 300]),
        // The limit falls within a letter: 1 byte, then 2 for each.
        Page::new("/utf-8", "text/html", format!("-{}", "П".repeat(150))),
        Page::new(
            "/gbk",
            "text/html; charset=gbk",
            [&b"-"[..], &[0xca; 300]].concat(),
        ),
    ])
    .await;
    let cx = cx().with_page_limit(LIMIT);
    let read = async |path: &str| {
        let url = Url::parse(&format!("{base}{path}")).expect("url");
        cx.get_text(&url, &[]).await.expect("page").1
    };
    assert_eq!(read("/ascii").await, "a".repeat(LIMIT));
    assert_eq!(read("/1251").await, "П".repeat(LIMIT));
    assert_eq!(read("/utf-8").await, format!("-{}\u{fffd}", "П".repeat(49)));
    assert_eq!(read("/gbk").await, format!("-{}\u{fffd}", "适".repeat(49)));
}
