//! Bodies in other encodings than UTF-8, over real HTTP.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use allmedia_net::{Net, NetConfig, NetResponse, Url, decode_text, header::HeaderValue};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// "Привет мир" in windows-1251.
const HELLO_1251: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2 \xec\xe8\xf0";

/// The reply to one request, answered with this `Content-Type` (none if it is
/// empty) and body. The server says the body is `missing` bytes longer.
async fn reply(content_type: &str, body: &[u8], missing: usize) -> NetResponse {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let mut answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n",
        body.len() + missing
    );
    if !content_type.is_empty() {
        answer.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    answer.push_str("Connection: close\r\n\r\n");
    let mut answer = answer.into_bytes();
    answer.extend_from_slice(body);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        // A reader that has enough hangs up.
        let _ = socket.write_all(&answer).await;
        let _ = socket.shutdown().await;
    });
    let net = Net::new(&NetConfig::default()).unwrap();
    net.send_builder(net.get(url)).await.unwrap()
}

async fn text(content_type: &str, body: &[u8]) -> String {
    reply(content_type, body, 0).await.text().await.unwrap()
}

fn page(head: &str, title: &[u8]) -> Vec<u8> {
    [head.as_bytes(), b"<title>", title, b"</title>"].concat()
}

#[tokio::test]
async fn text_is_in_the_encoding_the_reply_names() {
    let hello = page("", HELLO_1251);
    let want = "<title>Привет мир</title>";
    assert_eq!(text("text/html; charset=windows-1251", &hello).await, want);

    let named = page("<meta charset=windows-1251>", HELLO_1251);
    for content_type in ["text/html", "", "text/html; charset=no-such-thing"] {
        let text = text(content_type, &named).await;
        assert!(text.ends_with(want), "{content_type}: {text}");
    }

    // Nothing names it: UTF-8, or windows-1252.
    assert_eq!(text("text/html", want.as_bytes()).await, want);
    assert_eq!(
        text("text/html", b"\xc9t\xe9 \xe0 la plage").await,
        "Été à la plage"
    );
}

#[tokio::test]
async fn json_is_utf_8_whatever_its_header_says() {
    let json = r#"{"title":"Привет мир"}"#;
    let wrong = "application/json; charset=windows-1251";
    assert_eq!(text(wrong, json.as_bytes()).await, json);
}

#[tokio::test]
async fn text_within_reads_the_encoding_and_keeps_its_limit() {
    let wait = Duration::from_secs(5);
    let named = "text/html; charset=windows-1251";
    let res = reply(named, HELLO_1251, 0).await;
    assert_eq!(res.text_within(wait, 1024).await, "Привет мир");
    // The limit is on the bytes, of which each letter is one here.
    let res = reply(named, HELLO_1251, 0).await;
    assert_eq!(res.text_within(wait, 6).await, "Привет");
    // Broken off.
    let res = reply(named, &HELLO_1251[..3], 20).await;
    assert_eq!(res.text_within(wait, 1024).await, "При");
    // The limit falls within a letter.
    let res = reply("text/html", "Привет".as_bytes(), 0).await;
    assert_eq!(res.text_within(wait, 5).await, "Пр\u{fffd}");
}

/// Pages made to be hard to read: each gives some text, in little time and
/// space.
#[test]
fn hostile_pages() {
    const MB: usize = 1024 * 1024;
    let html = HeaderValue::from_static("text/html");
    let decode = |body: Vec<u8>| {
        let bytes = body.len();
        let text = decode_text(body, Some(&html));
        assert!(text.len() <= 3 * bytes, "{} of {bytes}", text.len());
        // Nor does it hold on to room for a longer one.
        assert!(
            text.capacity() <= bytes.max(text.len() + 64),
            "{} for {} of {bytes}",
            text.capacity(),
            text.len()
        );
        text
    };

    // A `<meta>` that goes on for a megabyte: what it names doesn't count.
    let endless = [&b"<meta x='"[..], &vec![b'a'; MB], b"' charset=koi8-r>\xcf"].concat();
    assert!(decode(endless).ends_with("koi8-r>Ï"));
    let label = [&b"<meta charset="[..], &vec![b'k'; MB], b">\xcf"].concat();
    assert!(decode(label).ends_with("k>Ï"));

    // Nothing but openings.
    for piece in [
        "<",
        "<!--",
        "<a ",
        "<meta ",
        "<meta charset",
        "=",
        "\"<",
        "<?xml ",
    ] {
        let body = piece.repeat(MB / piece.len());
        assert_eq!(decode(body.clone().into_bytes()), body);
    }

    // The most text there is for one byte, in each way to get at it.
    let euros = [&b"<meta charset=windows-1252>"[..], &vec![0x80; MB]].concat();
    assert_eq!(decode(euros).chars().filter(|c| *c == '€').count(), MB);
    let kana = [&b"<meta charset=shift_jis>"[..], &vec![0xb1; MB]].concat();
    assert_eq!(decode(kana).chars().filter(|c| *c == 'ｱ').count(), MB);
    let bad = [&b"<meta charset=utf-8>"[..], &vec![0xff; MB]].concat();
    assert_eq!(decode(bad).chars().filter(|c| *c == '\u{fffd}').count(), MB);

    // A character cut off at the end, in every encoding that has long ones.
    for (label, start) in [
        ("shift_jis", &b"\x97"[..]),
        ("gbk", b"\xca"),
        ("gb18030", b"\x81\x30\x81"),
        ("euc-kr", b"\xbe"),
        ("euc-jp", b"\x8f\xb0"),
        ("big5", b"\xc1"),
        ("iso-2022-jp", b"\x1b$B\x46"),
        ("utf-8", b"\xe4\xb8"),
    ] {
        let body = [b"<meta charset=", label.as_bytes(), b">", start].concat();
        assert!(decode(body).ends_with(">\u{fffd}"), "{label}");
    }
    assert_eq!(decode(b"\xff\xfea\0b".to_vec()), "a\u{fffd}");

    // A header is no better.
    let long = format!("text/html; {}", "charset ".repeat(100_000));
    let long = HeaderValue::from_str(&long).unwrap();
    assert_eq!(decode_text(b"\xe9".to_vec(), Some(&long)), "é");
    let bytes = HeaderValue::from_bytes(b"\xff/\xfe; charset=\xcf\xf0").unwrap();
    assert_eq!(decode_text(b"\xe9".to_vec(), Some(&bytes)), "é");
}
