//! The real program between a browser and an app, both played by the test.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use allmedia_ipc::{
    Browser, Claim, Client, Endpoint, Event, Extension, Header, Link, LinkKind, Listener,
    MAX_FILE_NAME, MAX_TITLE, Reply, Request, claim,
};
use serde_json::{Value, json};
use support::{ADD_ON, Folder, Host, LIMIT, add, assert_failed, cookies};
use tokio::{sync::mpsc, time::timeout};

/// What the helper does after it was started.
const PART: &str = "HOST_TEST_PART";
/// It is the app until its data folder is gone.
const APP: &str = "app";
/// It never listens.
const MUTE: &str = "mute";
/// It leaves its line and ends: see [`start_the_last`].
const LAST: &str = "last";

/// The host then gives the app 300 ms instead of 15 s for everything. How long
/// each of them really is, and that no more passes, is tested in `src/relay.rs`
/// with a clock that stands still.
const HURRY: (&str, &str) = ("ALLMEDIA_LIMIT_MS", "300");

/// The helper that the host starts as the app. As a test of its own it does
/// nothing. It writes a line to `started`, and the links it gets to `got`.
#[tokio::test]
async fn the_app() {
    let Ok(part) = env::var(PART) else {
        return;
    };
    let data = PathBuf::from(env::var_os("ALLMEDIA_DATA_DIR").unwrap());
    // Into the browser's pipes, if the host let us have them.
    println!("this must not reach the browser");
    eprintln!("this must not reach the browser");
    note(&data, "started", "started");
    if part == LAST {
        return;
    }
    if part == MUTE {
        while data.exists() {
            sleep(Duration::from_millis(50));
        }
        return;
    }
    let Claim::Primary(mut listener) = claim(&Endpoint::new(&data).unwrap()).await.unwrap() else {
        return;
    };
    while data.join("started").exists() {
        let next = timeout(Duration::from_millis(50), listener.next()).await;
        if let Ok(Some(Event::Request { request, answer })) = next {
            if let Request::Add { links } = request {
                links.iter().for_each(|link| note(&data, "got", &link.url));
            }
            answer.accept();
        }
    }
}

fn note(data: &Path, file: &str, line: &str) {
    let mut options = fs::OpenOptions::new();
    let mut file = options
        .append(true)
        .create(true)
        .open(data.join(file))
        .unwrap();
    // In one piece: two of them may write at once.
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn helper() -> PathBuf {
    let script = if cfg!(windows) { "app.cmd" } else { "app.sh" };
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/helper")
        .join(script)
}

/// The host with a helper to start.
fn with_helper(folder: &Folder, part: &str) -> Command {
    let mut command = Host::command(folder);
    command
        .env("ALLMEDIA_APP", helper())
        .env("HOST_TEST_PROGRAM", env::current_exe().unwrap())
        .env(PART, part);
    command
}

/// Starts the helper once more, after the host has ended. It leaves a line as
/// well, some time after it was started, so with that line there the ones that
/// the host started have had their turn.
fn start_the_last(folder: &Folder) {
    let mut last = Command::new(helper());
    last.env("ALLMEDIA_DATA_DIR", folder.path())
        .env("HOST_TEST_PROGRAM", env::current_exe().unwrap())
        .env(PART, LAST)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    assert!(last.status().unwrap().success());
}

#[track_caller]
fn assert_says(answer: &Value, words: &str) {
    assert!(
        answer["message"].as_str().unwrap().contains(words),
        "{answer}"
    );
}

fn ping(id: i64) -> Value {
    json!({"v": 1, "id": id, "type": "ping"})
}

fn pong(id: i64, running: bool) -> Value {
    json!({"id": id, "ok": true, "running": running, "version": env!("CARGO_PKG_VERSION")})
}

/// Accepts all requests and hands them to the test.
fn accept_all(mut listener: Listener) -> mpsc::UnboundedReceiver<Request> {
    let (sender, requests) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = listener.next().await {
            if let Event::Request { request, answer } = event {
                let _ = sender.send(request);
                answer.accept();
            }
        }
    });
    requests
}

/// What the extension writes, letter for letter, for a link of each kind. Its
/// own code writes the file (`bun run messages` in `extensions/browser`), and
/// one of its tests fails when the file is behind. The app's tests take the
/// same links on, into its core.
const FROM_EXTENSION: &str = include_str!("from-extension.json");

/// The same for the login of a site.
const LOGIN_FROM_EXTENSION: &str = include_str!("cookies-from-extension.json");

#[tokio::test(flavor = "multi_thread")]
async fn what_the_extension_writes_arrives_as_it_is() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let mut chromium = Host::start(&folder);
    let mut firefox = Host::for_add_on(&folder, ADD_ON);
    let messages: Vec<Value> = serde_json::from_str(FROM_EXTENSION).unwrap();
    let mut kinds = Vec::new();
    for message in messages {
        let sent = &message["from"];
        // The add-on for Firefox does not say what it is.
        let (host, browser) = match sent["browser"].as_str() {
            Some(browser) => (&mut chromium, browser),
            None => (&mut firefox, "firefox"),
        };
        host.send(&message);
        let Some(Event::Heard(from)) = listener.next().await else {
            panic!("it does not say who sent it");
        };
        assert_eq!(browser, from.browser().name());
        assert_eq!(sent["version"], json!(from.version()));
        let Some(Event::Request {
            request: Request::Add { links },
            answer,
        }) = listener.next().await
        else {
            panic!("no links");
        };
        answer.accept();
        assert_eq!(host.answer(), json!({"id": message["id"], "ok": true}));
        let fields = |link: &Link| {
            let header = |h: &Header| json!({"name": h.name, "value": h.value});
            json!({
                "url": link.url,
                "kind": link.kind,
                "page_url": link.page_url,
                "page_title": link.page_title,
                "file_name": link.file_name,
                "headers": link.headers.iter().map(header).collect::<Vec<_>>(),
            })
        };
        let mut sent = message["links"].clone();
        for name in ["page_title", "file_name"] {
            // Left out, or `null`: the same is meant.
            let sent = sent[0].as_object_mut().unwrap();
            sent.entry(name).or_insert(Value::Null);
        }
        assert_eq!(json!(links.iter().map(fields).collect::<Vec<_>>()), sent);
        kinds.extend(links.iter().map(|link| link.kind.unwrap()));
    }
    for kind in [LinkKind::Caught, LinkKind::Chosen, LinkKind::Download] {
        assert!(kinds.contains(&kind), "none is {kind:?}");
    }
    assert_eq!(chromium.finish(), "");
    assert_eq!(firefox.finish(), "");
}

/// The app knows it by how this program was started, and by nothing else: for
/// the list of browsers in its settings, and to ask the user about a login.
#[tokio::test(flavor = "multi_thread")]
async fn the_add_on_for_firefox_is_known_without_saying_so() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let mut login: Value = serde_json::from_str(LOGIN_FROM_EXTENSION).unwrap();
    login.as_object_mut().unwrap().remove("from");
    let id = login["id"].clone();
    let firefox = Extension::without_version(Browser::Firefox);

    let mut host = Host::for_add_on(&folder, ADD_ON);
    assert_eq!(host.ask(&ping(1)), pong(1, true));
    assert!(matches!(listener.next().await, Some(Event::Heard(from)) if from == firefox));
    host.send(&login);
    assert!(matches!(listener.next().await, Some(Event::Heard(from)) if from == firefox));
    let Some(Event::Request {
        request: Request::Cookies { site, cookies },
        answer,
    }) = listener.next().await
    else {
        panic!("no cookies");
    };
    assert_eq!(site, "www.example.com");
    assert_eq!(serde_json::to_value(cookies).unwrap(), login["cookies"]);
    answer.accept();
    assert_eq!(host.answer(), json!({"id": id, "ok": true}));
    assert_eq!(host.finish(), "");

    // One that is not ours is refused, and so is one of another browser that
    // says it is Firefox.
    login["from"] = json!({"browser": "firefox", "version": "0.1.0"});
    let mut stranger = Host::for_add_on(&folder, "other@example.org");
    for message in [&login, &add(5), &ping(6)] {
        assert_failed(&stranger.ask(message), message["id"].clone(), "bad_request");
    }
    assert_eq!(stranger.finish().lines().count(), 3);
    let mut chromium = Host::start(&folder);
    assert_failed(&chromium.ask(&login), id, "bad_request");
    chromium.finish();

    // Nothing of these has come to the app: what it hears next is this.
    let mut host = Host::for_add_on(&folder, ADD_ON);
    assert_eq!(host.ask(&ping(7)), pong(7, true));
    assert!(matches!(listener.next().await, Some(Event::Heard(from)) if from == firefox));
    host.finish();
}

/// Messages as the first builds of the extension wrote them, and of ones that
/// say what this program does not know.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_not_said_or_not_understood_costs_nothing() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let mut host = Host::start(&folder);
    let long = format!(
        r#","from":{{"browser":"edge","version":"{}"}}"#,
        "1".repeat(33)
    );
    let edge = Extension::new(Browser::Edge, "0.1.0");
    for (kind, from, expected, sender) in [
        ("", "", None, None),
        (r#","kind":"dreamt""#, "", None, None),
        (r#","kind":["caught"]"#, r#","from":"edge""#, None, None),
        (r#","kind":null"#, r#","from":null"#, None, None),
        (
            r#","kind":"chosen""#,
            r#","from":{"browser":"mosaic","version":"1"}"#,
            Some(LinkKind::Chosen),
            None,
        ),
        (r#","kind":"caught""#, &long, Some(LinkKind::Caught), None),
        (
            r#","kind":7"#,
            r#","from":{"browser":"edge","version":"0.1.0","new":1}"#,
            None,
            edge,
        ),
    ] {
        host.send_text(&format!(
            r#"{{"v":1,"id":3,"type":"add","links":[{{"url":"https://a.example/f"{kind}}}]{from}}}"#
        ));
        let mut heard = None;
        let links = loop {
            match listener.next().await {
                Some(Event::Heard(from)) => heard = Some(from),
                Some(Event::Request {
                    request: Request::Add { links },
                    answer,
                }) => {
                    answer.accept();
                    break links;
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(host.answer(), json!({"id": 3, "ok": true}), "{kind}{from}");
        let mut link = Link::new("https://a.example/f");
        link.kind = expected;
        assert_eq!(links, [link], "{kind}");
        assert_eq!(heard, sender, "{from}");
        // The same goes for the messages without links.
        for (message, answer) in [
            (r#"{"v":1,"id":4,"type":"ping""#, pong(4, true)),
            (
                r#"{"v":1,"id":4,"type":"show""#,
                json!({"id": 4, "ok": true}),
            ),
        ] {
            host.send_text(&format!("{message}{from}}}"));
            let mut heard = None;
            while heard.is_none() && sender.is_some() || message.contains("show") {
                match listener.next().await {
                    Some(Event::Heard(from)) => heard = Some(from),
                    Some(Event::Request { answer, .. }) => {
                        answer.accept();
                        break;
                    }
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(heard, sender, "{message}{from}");
            assert_eq!(host.answer(), answer, "{message}{from}");
        }
    }
    assert_eq!(host.finish(), "");
}

/// The app has taken the others, so sending all of them again would add those
/// twice. The extension has to hear which one is missing.
#[tokio::test(flavor = "multi_thread")]
async fn the_links_that_were_left_out_are_in_the_answer() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let app = tokio::spawn(async move {
        let mut got = Vec::new();
        for refused in [vec![], vec![(0, "Magnet links can’t be downloaded yet.")]] {
            let Some(Event::Request {
                request: Request::Add { links },
                answer,
            }) = listener.next().await
            else {
                panic!("no links");
            };
            got.push(links.into_iter().map(|link| link.url).collect::<Vec<_>>());
            answer.accept_without(refused);
        }
        (listener, got)
    });
    let mut host = Host::start(&folder);
    let add = |id: i64, urls: [&str; 3]| {
        let links = urls.map(|url| json!({"url": url, "kind": "download"}));
        json!({"v": 1, "id": id, "type": "add", "links": links})
    };
    // One that never reaches the app, and one that the app does not take.
    let broken = "https://a.example/s3cr3t\n";
    let answer = host.ask(&add(
        1,
        ["https://a.example/1", broken, "https://a.example/3"],
    ));
    let left_out = json!([{"number": 2, "message": "a link is not valid"}]);
    assert_eq!(answer, json!({"id": 1, "ok": true, "left_out": left_out}));
    let magnet = "magnet:?xt=urn:btih:s3cr3t";
    let answer = host.ask(&add(2, [broken, magnet, "https://a.example/3"]));
    let left_out = json!([
        {"number": 1, "message": "a link is not valid"},
        {"number": 2, "message": "Magnet links can’t be downloaded yet."},
    ]);
    assert_eq!(answer, json!({"id": 2, "ok": true, "left_out": left_out}));
    let (listener, got) = app.await.unwrap();
    listener.close().await;
    assert_eq!(
        got,
        [
            ["https://a.example/1", "https://a.example/3"],
            [magnet, "https://a.example/3"]
        ]
    );
    // The log says how many, and nothing about them.
    assert_eq!(host.finish().lines().count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn cookies_arrive_as_they_were_sent_and_the_answer_is_the_apps() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let mut host = Host::start(&folder);
    let message: Value = serde_json::from_str(LOGIN_FROM_EXTENSION).unwrap();
    let id = &message["id"];
    for no in [
        None,
        Some("Finish the import that is open in the app first."),
    ] {
        host.send_text(LOGIN_FROM_EXTENSION);
        let Some(Event::Heard(from)) = listener.next().await else {
            panic!("it does not say who sent it");
        };
        assert_eq!(Some(from), Extension::new(Browser::Edge, "0.1.0"));
        let Some(Event::Request {
            request: Request::Cookies { site, cookies },
            answer,
        }) = listener.next().await
        else {
            panic!("no cookies");
        };
        assert_eq!(site, "www.example.com");
        assert_eq!(serde_json::to_value(cookies).unwrap(), message["cookies"]);
        match no {
            None => {
                answer.accept();
                assert_eq!(host.answer(), json!({"id": id, "ok": true}));
            }
            Some(why) => {
                answer.refuse_with(why);
                let expected = json!({"id": id, "ok": false, "error": "refused", "message": why});
                assert_eq!(host.answer(), expected);
            }
        }
    }
    host.finish();
}

/// They are for a user who has the app before them. Nothing is kept for later.
#[tokio::test(flavor = "multi_thread")]
async fn cookies_do_not_start_the_app() {
    let folder = Folder::new();
    let mut host = Host::run(with_helper(&folder, APP));
    assert_failed(&host.ask(&cookies(5, "")), 5, "not_running");
    assert_eq!(host.ask(&ping(6)), pong(6, false));
    assert_eq!(host.finish().lines().count(), 1);
    assert!(folder.lines("started").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_arrive_unchanged_and_answers_have_their_ids() {
    let folder = Folder::new();
    let mut requests = accept_all(folder.listen().await);
    // Started, if at all, where the helper is.
    let mut host = Host::run(with_helper(&folder, APP));
    assert_eq!(host.ask(&ping(7)), pong(7, true));
    let show = json!({"v": 1, "id": 8, "type": "show"});
    assert_eq!(host.ask(&show), json!({"id": 8, "ok": true}));
    assert_eq!(host.ask(&add(9)), json!({"id": 9, "ok": true}));

    let mut link =
        Link::new("https://user:s3cr3t@files.example/s3cr3t-path/f.zip?sig=s3cr3t-query");
    link.page_url = Some("https://page.example/s3cr3t-page?a=1".into());
    link.page_title = Some("A title: s3cr3t \u{1f600}\n\"quoted\"".into());
    link.file_name = Some("s3cr3t.zip".into());
    link.headers = vec![
        Header::new("Referer", "https://page.example/s3cr3t-page"),
        Header::new("Cookie", "session=s3cr3t; b=\"1\""),
    ];
    // The ping is answered by the listener itself.
    assert_eq!(requests.recv().await, Some(Request::Show));
    assert_eq!(
        requests.recv().await,
        Some(Request::Add { links: vec![link] })
    );
    assert_eq!(host.finish(), "");
    assert!(requests.try_recv().is_err());
    assert!(folder.lines("started").is_empty());
}

/// The parts of a link that only help may be broken in every way a browser or
/// a page can break them. Sent as text, because no JSON library writes this.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_arrives_whatever_is_wrong_with_the_rest() {
    const URL: &str = "https://files.example/s3cr3t-path/f.zip?sig=s3cr3t-query";
    let folder = Folder::new();
    let mut requests = accept_all(folder.listen().await);
    let mut host = Host::start(&folder);

    let link = |change: fn(&mut Link)| {
        let mut link = Link::new(URL);
        change(&mut link);
        link
    };
    let long_name = format!(r#""file_name":"s3cr3t{}.tar.gz""#, "a".repeat(100_000));
    let long_title = format!(r#""page_title":"s3cr3t{}""#, "a".repeat(100_000));
    let arrives = [
        (
            r#""page_title":"s3cr3t \ud83d""#,
            link(|l| l.page_title = Some("s3cr3t \u{fffd}".into())),
        ),
        (
            r#""page_title":"s3cr3t\u0000""#,
            link(|l| l.page_title = Some("s3cr3t\u{fffd}".into())),
        ),
        (r#""page_title":["s3cr3t"]"#, link(|_| {})),
        (
            r#""file_name":"\ude00s3cr3t.zip""#,
            link(|l| l.file_name = Some("\u{fffd}s3cr3t.zip".into())),
        ),
        (
            r#""file_name":"s3cr3t\u0000.zip""#,
            link(|l| l.file_name = Some("s3cr3t\u{fffd}.zip".into())),
        ),
        (r#""file_name":{"s3cr3t":1}"#, link(|_| {})),
        (
            &long_name,
            link(|l| {
                let stem = "a".repeat(MAX_FILE_NAME - "s3cr3t.tar.gz".len());
                l.file_name = Some(format!("s3cr3t{stem}.tar.gz"));
            }),
        ),
        (
            &long_title,
            link(|l| {
                let rest = "a".repeat(MAX_TITLE - "s3cr3t".len());
                l.page_title = Some(format!("s3cr3t{rest}"));
            }),
        ),
        (
            r#""headers":[{"name":"X-A","value":null},{"name":"X-B","binaryValue":[1]},
                {"name":"X-C","value":"s3cr3t\ud83d"},{"name":"Cookie","binaryValue":[1]},
                {"name":"Cookie","value":"a=s3cr3t"},{"name":"Referer","value":null},null]"#,
            link(|l| l.headers = vec![Header::new("Cookie", "a=s3cr3t")]),
        ),
        (r#""headers":"s3cr3t""#, link(|_| {})),
    ];
    for (field, link) in arrives {
        host.send_text(&format!(
            r#"{{"v":1,"id":1,"type":"add","links":[{{"url":"{URL}",{field}}}]}}"#
        ));
        assert_eq!(host.answer(), json!({"id": 1, "ok": true}), "{field}");
        let links = vec![link];
        assert_eq!(requests.recv().await, Some(Request::Add { links }));
    }

    let refused = [
        r#"{"url":"https://a.example/s3cr3t\ud83d"}"#,
        r#"{"url":"https://a.example/s3cr3t\u0000"}"#,
        r#"{"url":["https://a.example/s3cr3t"]}"#,
        r#"{"url":null,"page_title":"s3cr3t"}"#,
        r#"{"page_title":"s3cr3t"}"#,
        r#"{"url":"https://a.example/s3cr3t","page_url":"https://a.example/s3cr3t\ud83d"}"#,
        r#"{"url":"https://a.example/s3cr3t","page_url":"https://a.example/s3cr3t\u0000"}"#,
        r#"{"url":"a","headers":[{"name":"Cookie","value":"s3cr3t\u0000"}]}"#,
        r#""https://a.example/s3cr3t""#,
    ];
    for link in refused {
        host.send_text(&format!(
            r#"{{"v":1,"id":2,"type":"add","links":[{link}]}}"#
        ));
        // Nothing of the link is in it.
        assert_failed(&host.answer(), 2, "bad_request");
    }
    // Nor in the log, where each has a line.
    assert_eq!(host.finish().lines().count(), refused.len());
    assert!(requests.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_that_come_at_once_are_answered_in_order() {
    let folder = Folder::new();
    let mut requests = accept_all(folder.listen().await);
    let mut host = Host::start(&folder);
    for id in 0..20 {
        host.send(&add(id));
    }
    for id in 0..20 {
        assert_eq!(host.answer(), json!({"id": id, "ok": true}));
    }
    host.finish();
    let mut arrived = 0;
    while requests.try_recv().is_ok() {
        arrived += 1;
    }
    assert_eq!(arrived, 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_says_why() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let app = tokio::spawn(async move {
        for reason in ["The disk is full.", ""] {
            if let Some(Event::Request { answer, .. }) = listener.next().await {
                answer.refuse(reason);
            }
        }
        listener
    });
    let mut host = Host::start(&folder);
    let answer = host.ask(&add(1));
    assert_failed(&answer, 1, "refused");
    assert_eq!(answer["message"], json!("The disk is full."));
    assert_failed(&host.ask(&add(2)), 2, "refused");
    host.finish();
    app.await.unwrap().close().await;
}

#[test]
fn a_ping_starts_nothing() {
    let folder = Folder::new();
    let mut host = Host::run(with_helper(&folder, APP));
    assert_eq!(host.ask(&ping(1)), pong(1, false));
    host.finish();
    start_the_last(&folder);
    assert_eq!(folder.lines("started").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_is_not_running_is_started_and_gets_the_link_once() {
    let folder = Folder::new();
    let mut host = Host::run(with_helper(&folder, APP));
    assert_eq!(host.ask(&add(1)), json!({"id": 1, "ok": true}));
    // This returns although the app runs on: it has none of the pipes.
    assert_eq!(host.finish(), "");
    let client = Client::new(&folder.endpoint());
    assert_eq!(
        client.send(&Request::Ping, LIMIT).await.unwrap(),
        Reply::Accepted
    );
    assert_eq!(folder.lines("started").len(), 1);
    assert_eq!(
        folder.lines("got"),
        ["https://user:s3cr3t@files.example/s3cr3t-path/f.zip?sig=s3cr3t-query"]
    );
}

#[test]
fn show_starts_the_app_too() {
    let folder = Folder::new();
    let mut host = Host::run(with_helper(&folder, APP));
    let show = json!({"v": 1, "id": 1, "type": "show"});
    assert_eq!(host.ask(&show), json!({"id": 1, "ok": true}));
    assert_eq!(host.ask(&ping(2)), pong(2, true));
    host.finish();
    assert_eq!(folder.lines("started").len(), 1);
}

#[test]
fn two_hosts_that_start_the_app_at_once_both_get_their_link_through() {
    let folder = Folder::new();
    let mut hosts = [0, 1].map(|_| Host::run(with_helper(&folder, APP)));
    for (id, host) in hosts.iter_mut().enumerate() {
        let url = format!("https://a.example/{id}");
        host.send(&json!({"v": 1, "id": id, "type": "add", "links": [{"url": url}]}));
    }
    for (id, host) in hosts.into_iter().enumerate() {
        assert_eq!(host.answer(), json!({"id": id, "ok": true}));
        host.finish();
    }
    let mut got = folder.lines("got");
    got.sort();
    assert_eq!(got, ["https://a.example/0", "https://a.example/1"]);
}

/// What Firefox does on Unix when the extension disconnects.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_app_outlives_the_process_group_of_the_host() {
    use std::os::unix::process::CommandExt;

    let folder = Folder::new();
    let mut command = with_helper(&folder, APP);
    command.process_group(0);
    let mut host = Host::run(command);
    assert_eq!(host.ask(&add(1)), json!({"id": 1, "ok": true}));
    let group = format!("-{}", host.pid());
    let killed = Command::new("kill").args(["-TERM", "--", &group]).status();
    assert!(killed.unwrap().success());
    host.gone();
    let client = Client::new(&folder.endpoint());
    assert_eq!(
        client.send(&Request::Ping, LIMIT).await.unwrap(),
        Reply::Accepted
    );
}

#[test]
fn an_app_that_never_listens_is_started_once_and_not_waited_for_any_longer() {
    let folder = Folder::new();
    let mut command = with_helper(&folder, MUTE);
    command.env(HURRY.0, HURRY.1);
    let mut host = Host::run(command);
    let answer = host.ask(&add(1));
    assert_failed(&answer, 1, "not_running");
    assert_says(&answer, "was started but is not ready yet");
    let log = host.finish();
    assert_eq!(log.lines().count(), 1, "{log}");
    start_the_last(&folder);
    let hangs = Instant::now() + LIMIT;
    while folder.lines("started").len() < 2 {
        assert!(Instant::now() < hangs, "not started after 60 s: it hangs");
        sleep(Duration::from_millis(10));
    }
    assert_eq!(folder.lines("started").len(), 2);
}

/// The lock is taken and nobody listens: an app that hangs. A second one
/// would not help.
#[test]
fn an_app_that_hangs_is_not_started_again() {
    let folder = Folder::new();
    let ipc = folder.path().join("ipc");
    fs::create_dir(&ipc).unwrap();
    let lock = fs::File::create(ipc.join("lock")).unwrap();
    lock.lock().unwrap();
    let mut command = with_helper(&folder, APP);
    command.env(HURRY.0, HURRY.1);
    let mut host = Host::run(command);
    let answer = host.ask(&add(1));
    assert_failed(&answer, 1, "not_running");
    assert_says(&answer, "does not respond");
    host.finish();
    assert!(folder.lines("started").is_empty());
}

#[test]
fn an_app_that_cannot_be_started_is_said_to_be_so_at_once() {
    let folder = Folder::new();
    let mut host = Host::start(&folder);
    let answer = host.ask(&add(1));
    assert_failed(&answer, 1, "not_running");
    // Not that it is not ready yet, which is what a wait ends in.
    assert_says(&answer, "could not be started");
    assert_eq!(host.finish().lines().count(), 1);
}

/// Without `ALLMEDIA_APP`, as a user has it.
#[cfg(unix)]
#[test]
fn the_app_is_found_beside_the_host() {
    let (folder, installed) = (Folder::new(), Folder::new());
    let program = installed.path().join("allmedia-native-host");
    fs::hard_link(support::HOST, &program).unwrap();
    let run = || {
        let mut command = Command::new(&program);
        command
            .env("ALLMEDIA_DATA_DIR", folder.path())
            .env_remove("ALLMEDIA_APP")
            .env("HOST_TEST_PROGRAM", env::current_exe().unwrap())
            .env(PART, APP);
        Host::run(command)
    };
    let mut host = run();
    assert_failed(&host.ask(&add(1)), 1, "not_running");
    host.finish();

    std::os::unix::fs::symlink(helper(), installed.path().join("allmedia")).unwrap();
    let mut host = run();
    assert_eq!(host.ask(&add(2)), json!({"id": 2, "ok": true}));
    host.finish();
    assert_eq!(folder.lines("got").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_with_an_unknown_outcome_is_not_sent_again() {
    let folder = Folder::new();
    let mut listener = folder.listen().await;
    let mut host = Host::run(with_helper(&folder, APP));
    host.send(&add(1));
    let Some(Event::Request { answer, .. }) = listener.next().await else {
        panic!("no request came");
    };
    // The app is gone before it answers, and another one is there at once.
    drop(listener);
    let mut listener = folder.listen().await;
    assert_failed(&host.answer(), 1, "unknown_outcome");
    assert!(!answer.accept(), "nobody waits for this any more");
    host.finish();
    // Whatever the host has sent came before this.
    let client = Client::new(&folder.endpoint());
    let last = tokio::spawn(async move { client.send(&Request::Show, LIMIT).await });
    let Some(Event::Request { request, answer }) = listener.next().await else {
        panic!("nothing more came");
    };
    assert_eq!(request, Request::Show);
    assert!(answer.accept());
    assert_eq!(last.await.unwrap().unwrap(), Reply::Accepted);
    assert!(folder.lines("started").is_empty());
}

/// An app of another version, as far as it can be told now: the note and the
/// greeting keep their form.
#[cfg(unix)]
#[test]
fn an_app_of_another_version_is_told_apart() {
    use std::{
        io::Read,
        os::unix::{
            fs::DirBuilderExt,
            net::{UnixListener, UnixStream},
        },
        thread,
    };

    fn read_frame(stream: &mut UnixStream) -> Vec<u8> {
        let mut length = [0; 4];
        stream.read_exact(&mut length).unwrap();
        let mut body = vec![0; u32::from_le_bytes(length) as usize];
        stream.read_exact(&mut body).unwrap();
        body
    }

    let folder = Folder::new();
    let ipc = folder.path().join("ipc");
    fs::DirBuilder::new().mode(0o700).create(&ipc).unwrap();
    fs::write(ipc.join("app"), r#"{"token":"abc"}"#).unwrap();
    let listener = UnixListener::bind(ipc.join("socket")).unwrap();
    let app = thread::spawn(move || {
        for version in [0, 2, 2] {
            let (mut stream, _) = listener.accept().unwrap();
            read_frame(&mut stream);
            let hello =
                json!({"protocol": "allmedia-ipc", "version": version, "token": "abc"}).to_string();
            let length = u32::try_from(hello.len()).unwrap().to_le_bytes();
            stream.write_all(&length).unwrap();
            stream.write_all(hello.as_bytes()).unwrap();
            // It leaves without having been asked anything.
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        }
    });
    let mut host = Host::run(with_helper(&folder, APP));
    for (id, message, age) in [
        (1, add(1), "older"),
        (2, add(2), "newer"),
        (3, ping(3), "newer"),
    ] {
        let answer = host.ask(&message);
        assert_failed(&answer, id, "version");
        assert!(
            answer["message"].as_str().unwrap().contains(age),
            "{answer}"
        );
    }
    host.finish();
    app.join().unwrap();
    assert!(folder.lines("started").is_empty());
}
