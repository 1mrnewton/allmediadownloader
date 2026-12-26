//! The name a file gets from what its server sent and from its link. Every
//! name here goes through a real probe of a local server that answers with the
//! exact bytes of the test: header values are bytes, and some of these are not
//! UTF-8, so a `String` can't hold them.

#![allow(clippy::unwrap_used)]

use allmedia_engine::{Engine, UrlSource};
use allmedia_net::{Net, NetConfig, Url};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// Probes `path` on a server that answers with these headers besides the ones
/// a range needs, and returns the name the file gets.
async fn name(path: &str, headers: &[(&str, &[u8])]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{path}", listener.local_addr().unwrap());

    let mut answer = b"HTTP/1.1 206 Partial Content\r\n\
        Content-Range: bytes 0-0/10\r\n\
        Content-Length: 1\r\n\
        Connection: close\r\n"
        .to_vec();
    for (name, value) in headers {
        answer.extend_from_slice(name.as_bytes());
        answer.extend_from_slice(b": ");
        answer.extend_from_slice(value);
        answer.extend_from_slice(b"\r\n");
    }
    answer.extend_from_slice(b"\r\nx");
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert_ne!(socket.read_buf(&mut request).await.unwrap(), 0);
        }
        socket.write_all(&answer).await.unwrap();
        String::from_utf8(request).unwrap()
    });

    let engine = Engine::new(Net::new(&NetConfig::default()).unwrap());
    let source = UrlSource::new(Url::parse(&url).unwrap());
    let info = engine.probe(&source).await.unwrap();
    // The answer was understood, not only its name.
    assert_eq!(info.total, Some(10));
    let request = server.await.unwrap();
    assert!(
        request.starts_with(&format!("GET {path} ")),
        "the link changed on its way: {request}"
    );
    info.filename
}

/// The name of a file whose link ends in `from-link.bin` and whose server
/// sends this header.
async fn from_header(disposition: impl AsRef<[u8]>) -> String {
    let header = ("Content-Disposition", disposition.as_ref());
    name("/from-link.bin", &[header]).await
}

/// The name in the link of a file whose server sends none.
async fn from_link(path: &str) -> String {
    name(path, &[]).await
}

#[tokio::test]
async fn percent_signs_that_escape_nothing_stay() {
    assert_eq!(from_link("/100%+5off.zip").await, "100%+5off.zip");
    assert_eq!(from_link("/100%-5off.zip").await, "100%-5off.zip");
    assert_eq!(from_link("/50%zz.zip").await, "50%zz.zip");
    assert_eq!(from_link("/all%20of%20100%").await, "all of 100%");
    assert_eq!(from_link("/%E6%97%A5%e6%9c%ac.zip").await, "日本.zip");
}

#[tokio::test]
async fn header_with_raw_utf8_bytes() {
    let header = "attachment; filename=\"naïve 日本.zip\"";
    assert_eq!(from_header(header).await, "naïve 日本.zip");
    let header = "attachment; filename=naïve.zip";
    assert_eq!(from_header(header).await, "naïve.zip");
}

#[tokio::test]
async fn header_with_raw_latin1_bytes() {
    let header = b"attachment; filename=\"na\xEFve \xA9.zip\"";
    assert_eq!(from_header(header).await, "naïve ©.zip");
}

#[tokio::test]
async fn extended_name_in_either_charset_whatever_its_case() {
    for (value, wanted) in [
        ("UTF-8''na%C3%AFve%20%E6%97%A5.zip", "naïve 日.zip"),
        ("utf-8'en'na%C3%AFve.zip", "naïve.zip"),
        ("ISO-8859-1''na%EFve.zip", "naïve.zip"),
        ("iso-8859-1'en'%A3%20rates.zip", "£ rates.zip"),
    ] {
        let header = format!("attachment; filename*={value}");
        assert_eq!(from_header(header).await, wanted, "{value}");
        // It outranks the plain name, on whichever side of it.
        let header = format!("attachment; filename=plain.zip; filename*={value}");
        assert_eq!(from_header(header).await, wanted, "{value}");
        let header = format!("attachment; filename*={value}; filename=plain.zip");
        assert_eq!(from_header(header).await, wanted, "{value}");
    }
}

#[tokio::test]
async fn extended_name_that_cannot_be_read_leaves_the_plain_one() {
    for value in [
        // An unknown charset, or none, or a name that isn't in it.
        "x-unheard-of''%93%FA.zip",
        "''na%C3%AFve.zip",
        "naive.zip",
        "UTF-8'na%C3%AFve.zip",
        "UTF-8''na%EFve.zip",
    ] {
        let header = format!("attachment; filename=\"plain.zip\"; filename*={value}");
        assert_eq!(from_header(header).await, "plain.zip", "{value}");
        let header = format!("attachment; filename*={value}");
        assert_eq!(from_header(header).await, "from-link.bin", "{value}");
    }
}

#[tokio::test]
async fn a_name_encoded_in_the_plain_form() {
    for (value, wanted) in [
        ("encoded%20name%20(1).zip", "encoded name (1).zip"),
        ("=?UTF-8?B?w6l0w6kuemlw?=", "été.zip"),
        ("=?ISO-8859-1?Q?na=EFve_1.zip?=", "naïve 1.zip"),
        ("100%.zip", "100%.zip"),
    ] {
        let header = format!("attachment; filename=\"{value}\"");
        assert_eq!(from_header(header).await, wanted, "{value}");
    }
}

#[tokio::test]
async fn a_decoded_name_is_no_path() {
    for value in [
        "filename=\"../../x\"",
        "filename=\"..%2F..%2Fx\"",
        "filename=\"..%5C..%5Cx\"",
        "filename=\"=?UTF-8?B?Li4vLi4veA==?=\"",
        "filename=\"=?UTF-8?Q?..=2F..=2Fx?=\"",
        "filename*=UTF-8''..%2F..%2Fx",
    ] {
        assert_eq!(from_header(value).await, "_.._x", "{value}");
    }
    // Nor does it bring what a disk refuses, or hide what the file is.
    let header = "attachment; filename=\"a%00b%0D%0A%3A.zip\"";
    assert_eq!(from_header(header).await, "a_b___.zip");
    let header = "attachment; filename=\"exe.%E2%80%AEgpj.exe\"";
    assert_eq!(from_header(header).await, "exe.gpj.exe");
    let header = "attachment; filename=\"=?UTF-8?Q?=2E=2E?=\"";
    assert_eq!(from_header(header).await, "from-link.bin");
}

#[tokio::test]
async fn quotes_in_the_wrong_places() {
    let header = "attachment; filename*=\"UTF-8''na%C3%AFve.zip\"";
    assert_eq!(from_header(header).await, "naïve.zip");
    let header = "attachment; filename=\"no end.zip";
    assert_eq!(from_header(header).await, "no end.zip");
}

#[tokio::test]
async fn quotes_pasted_into_a_quoted_name_do_not_end_it() {
    for (value, wanted) in [
        (
            "\"Bob \"The Man\" Smith - Live.mp3\"",
            "Bob _The Man_ Smith - Live.mp3",
        ),
        ("\"The \"Best\".mp4\"", "The _Best_.mp4"),
        ("\"\"Best\" of.mp4\"", "_Best_ of.mp4"),
    ] {
        for end in ["", ";", "; size=3", " ; size=\"3\""] {
            let header = format!("attachment; filename={value}{end}");
            assert_eq!(from_header(&header).await, wanted, "{header}");
        }
    }
}

#[tokio::test]
async fn a_single_quote_pasted_into_a_quoted_name_leaves_the_rest_of_the_header_alone() {
    for end in ["", ";", "; size=3", " ; size=\"3\""] {
        let header = format!("attachment; filename=\"19\" rack.pdf\"{end}");
        assert_eq!(from_header(&header).await, "19_ rack.pdf", "{header}");
    }
    let header = "attachment; filename=\"19\" rack.pdf\"; filename*=UTF-8''19%E2%80%B3%20rack.pdf";
    assert_eq!(from_header(header).await, "19″ rack.pdf");
    // Where the quotes pair up, a semicolon between two is part of the name.
    let header = "attachment; filename=\"Say \"no\"; then \"yes\".mp3\"; size=3";
    assert_eq!(from_header(header).await, "Say _no_; then _yes_.mp3");
}

#[tokio::test]
async fn header_without_a_usable_name_leaves_the_one_in_the_link() {
    for header in [
        "attachment; filename=\"\"",
        "attachment; filename=",
        "attachment; filename=\" . .. \"",
        "attachment; filename*=UTF-8''",
        "attachment; filename=\"\"; filename*=UTF-8''%20",
        "attachment",
        "",
    ] {
        assert_eq!(from_header(header).await, "from-link.bin", "{header:?}");
        // And only when that has none either.
        for path in ["/", "/%20", "/.%2E."] {
            let got = name(path, &[("Content-Disposition", header.as_bytes())]).await;
            assert_eq!(got, "download", "{path} {header:?}");
        }
    }
    assert_eq!(from_link("/").await, "download");
}

#[tokio::test]
async fn empty_extended_name_leaves_the_plain_one() {
    let header = "attachment; filename=\"plain.zip\"; filename*=UTF-8''";
    assert_eq!(from_header(header).await, "plain.zip");
    let header = "attachment; filename*=UTF-8''..; filename=\"plain.zip\"";
    assert_eq!(from_header(header).await, "plain.zip");
}

#[tokio::test]
async fn text_direction_characters_do_not_reach_the_name() {
    // Shown as "exe.exe.jpg", for what is a program.
    let header = "attachment; filename=\"exe.\u{202E}gpj.exe\"";
    assert_eq!(from_header(header).await, "exe.gpj.exe");
    let header = "attachment; filename*=UTF-8''exe.%E2%80%AEgpj.exe";
    assert_eq!(from_header(header).await, "exe.gpj.exe");
    assert_eq!(from_link("/exe.%E2%80%AEgpj.exe").await, "exe.gpj.exe");
    // The joiner in an emoji stays.
    let header = "attachment; filename=\"\u{1F469}\u{200D}\u{1F680}.png\"";
    assert_eq!(from_header(header).await, "\u{1F469}\u{200D}\u{1F680}.png");
}

#[tokio::test]
async fn link_with_escapes_in_latin1() {
    assert_eq!(from_link("/na%EFve.zip").await, "naïve.zip");
}

#[tokio::test]
async fn a_name_without_an_extension_gets_one_from_the_type() {
    for (path, content_type, expected) in [
        ("/watch", "video/mp4", "watch.mp4"),
        ("/get/1234", "application/pdf; charset=binary", "1234.pdf"),
        ("/", "image/jpeg", "download.jpg"),
        ("/clip.webm", "video/mp4", "clip.webm"),
        ("/watch", "application/octet-stream", "watch"),
        ("/watch", "text/html; charset=utf-8", "watch"),
    ] {
        let headers = [("Content-Type", content_type.as_bytes())];
        let got = name(path, &headers).await;
        assert_eq!(got, expected, "{path} as {content_type}");
    }
    // A name from the header, too.
    let headers: [(&str, &[u8]); 2] = [
        ("Content-Disposition", b"attachment; filename=\"Talk 3\""),
        ("Content-Type", b"audio/mpeg"),
    ];
    assert_eq!(name("/x.php", &headers).await, "Talk 3.mp3");
}
