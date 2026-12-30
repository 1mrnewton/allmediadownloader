//! Cookies, logins and queries stay out of everything that is shown.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fmt::{self, Write},
    sync::{Mutex, PoisonError},
};

use allmedia_ipc::{Browser, Client, Cookie, Event, Extension, Header, Link, Reply, Request};
use support::{Folder, LIMIT, primary, secondary};
use tracing::{
    Metadata, Subscriber,
    field::{Field, Visit},
    span,
};

static LOG: Mutex<String> = Mutex::new(String::new());

/// Writes down every field of every event, of every level.
struct Everything;

impl Subscriber for Everything {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
        event.record(&mut Fields(&mut log));
        log.push('\n');
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = write!(self.0, " {field}={value:?}");
    }
}

fn link() -> Link {
    let mut link = Link::new("https://anna:hunter2@files.example/v.mp4?sig=s3cr3t#s3cr3t");
    link.page_url = Some("https://anna:hunter2@page.example/watch?sig=s3cr3t".into());
    link.page_title = Some("s3cr3t".into());
    link.headers = vec![
        Header::new("Cookie", "session=s3cr3t"),
        Header::new("Authorization", "Basic s3cr3t"),
    ];
    link
}

fn with(change: impl FnOnce(&mut Link)) -> Request {
    let mut link = link();
    change(&mut link);
    Request::Add { links: vec![link] }
}

fn cookies(value: &str) -> Request {
    Request::Cookies {
        site: "files.example".into(),
        cookies: vec![Cookie {
            name: "session".into(),
            value: value.into(),
            domain: "files.example".into(),
            host_only: true,
            path: "/".into(),
            secure: true,
            http_only: true,
            session: true,
            expiration_date: None,
            partition_key: None,
        }],
    }
}

#[tokio::test]
async fn no_header_value_login_or_query_is_ever_shown() {
    tracing::subscriber::set_global_default(Everything).unwrap();
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let mut shown = String::new();
    let mut show = |what: &dyn fmt::Debug| {
        let _ = writeln!(shown, "{what:?}\n{what:#?}");
    };

    // Taken, refused with a message that repeats the link, and let go.
    for turn in 0..3 {
        let request = with(|_| {});
        show(&request);
        let app = async {
            let event = listener.next().await.unwrap();
            let text = format!("{event:?}");
            if let Event::Request { answer, .. } = event {
                match turn {
                    0 => assert!(answer.accept()),
                    1 => assert!(answer.refuse(&format!("can't take {}", link().url))),
                    _ => drop(answer),
                }
            }
            text
        };
        let (event, reply) = tokio::join!(app, client.send(&request, LIMIT));
        show(&event);
        show(&reply);
    }

    // Links that end nowhere in particular, or don't look like one.
    for (url, expected) in [
        (
            "https://anna:hunter2@h.example/f?q=my s3cr3t&sig=s3cr3t",
            "can't take https://h.example/…: Cookie …",
        ),
        (
            "https://anna:hun hunter2@h.example/f",
            "can't take https://h.example/…: Cookie …",
        ),
        (
            "anna:hunter2@h.example/f?sig=s3cr3t",
            "can't take …: Cookie …",
        ),
    ] {
        let request = with(|l| l.url = url.into());
        let app = async {
            let Some(Event::Request { answer, .. }) = listener.next().await else {
                panic!("no request came");
            };
            assert!(answer.refuse(&format!("can't take {url}: Cookie session=s3cr3t")));
        };
        let ((), reply) = tokio::join!(app, client.send(&request, LIMIT));
        show(&reply);
        let Reply::Refused(refusal) = reply.unwrap() else {
            panic!("it was refused");
        };
        assert_eq!(refusal.message, expected);
    }

    // Both kinds of quote, in a message that quotes them once more.
    let url = "anna:hunter2@h.example/f?q='a'&sig=\"s3cr3t\"";
    let cookie = "session=s3cr3t; b=\"O'Brien\"";
    let request = with(|l| {
        l.url = url.into();
        l.headers[0].value = cookie.into();
    });
    let app = async {
        let Some(Event::Request { answer, .. }) = listener.next().await else {
            panic!("no request came");
        };
        assert!(answer.refuse(&format!("can't take {url:?}: bad header {cookie:?}")));
    };
    let ((), reply) = tokio::join!(app, client.send(&request, LIMIT));
    show(&reply);
    let Reply::Refused(refusal) = reply.unwrap() else {
        panic!("it was refused");
    };
    assert_eq!(refusal.message, "can't take \"…\": bad header \"…\"");

    // The cookies of a site: taken, refused in words that repeat one, and
    // refused because nobody says that they are the extension's.
    let chrome = Extension::new(Browser::Chrome, "1").unwrap();
    let request = cookies("s3cr3t-value");
    show(&request);
    for turn in 0..2 {
        let app = async {
            loop {
                match listener.next().await.unwrap() {
                    Event::Request { answer, .. } if turn == 0 => break answer.accept(),
                    Event::Request { answer, .. } => break answer.refuse("bad: s3cr3t-value"),
                    _ => {}
                }
            }
        };
        let (heard, reply) = tokio::join!(app, client.send_from(Some(&chrome), &request, LIMIT));
        assert!(heard);
        show(&reply);
    }
    let reply = client.send(&request, LIMIT).await;
    assert!(matches!(reply, Ok(Reply::Refused(_))), "{reply:?}");
    show(&reply);

    // Refused before it is sent.
    for request in [
        with(|l| l.url.push('\n')),
        with(|l| l.headers[0].value.push('\n')),
        with(|l| l.headers[0].name = "Cookie: s3cr3t".into()),
        with(|l| l.url = format!("https://a.example/{}?s3cr3t", "a".repeat(20_000))),
        cookies("s3cr3t\r\nb: c"),
        cookies(&"s3cr3t".repeat(1000)),
    ] {
        show(&request);
        let error = client.send(&request, LIMIT).await.unwrap_err();
        show(&error);
        show(&error.to_string());
    }

    // Nobody there to take it.
    listener.close().await;
    let error = Client::new(&folder.endpoint())
        .send(&with(|_| {}), LIMIT)
        .await
        .unwrap_err();
    show(&error);
    show(&error.to_string());

    #[cfg(unix)]
    by_hand(&folder).await;

    let log = LOG.lock().unwrap_or_else(PoisonError::into_inner).clone();
    // The log and the output are there at all.
    assert!(log.contains("cookies=1"), "{log}");
    assert!(log.contains("https://files.example/…"), "{log}");
    assert!(log.contains("dropped a client") || cfg!(not(unix)), "{log}");
    assert!(shown.contains("Cookie: …"), "{shown}");
    for secret in ["s3cr3t", "hunter2", "anna", "sig=", "session"] {
        assert!(!log.contains(secret), "{secret} is in the log: {log}");
        assert!(!shown.contains(secret), "{secret} is shown: {shown}");
    }
}

/// Requests that our own client would not send, so that the listener has to
/// deal with them.
#[cfg(unix)]
async fn by_hand(folder: &Folder) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    let _listener = primary(&folder.endpoint()).await;
    for request in [
        r#"{"request":"s3cr3t"}"#,
        r#"{"request":"add","links":"s3cr3t"}"#,
        r#"{"request":"add","links":[{"url":"https://anna:hunter2@a.example/\n?sig=s3cr3t"}]}"#,
        r#"{"request":"add","links":[{"url":"a","headers":[{"name":"Cookie: s3cr3t","value":""}]}]}"#,
        r#"{"request":"add","links":[{"url":"s3cr3t"#,
        r#"{"request":"cookies","site":"a.example","cookies":[{"name":"s3cr3t","value":7}]}"#,
    ] {
        let mut stream = UnixStream::connect(folder.socket()).await.unwrap();
        for json in [r#"{"protocol":"allmedia-ipc","version":1}"#, request] {
            let length = u32::try_from(json.len()).unwrap();
            stream.write_u32_le(length).await.unwrap();
            stream.write_all(json.as_bytes()).await.unwrap();
        }
        stream.shutdown().await.unwrap();
        let mut replies = Vec::new();
        let _ = stream.read_to_end(&mut replies).await;
        let replies = String::from_utf8_lossy(&replies);
        assert!(!replies.contains("s3cr3t"), "{replies}");
    }
}
