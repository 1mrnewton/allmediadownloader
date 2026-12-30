//! What no browser sends. Nothing of it may bring the host down, and nothing
//! may reach the app.
#![allow(clippy::unwrap_used)]

mod support;

use std::{io::Write, process::Stdio};

use allmedia_ipc::MAX_FRAME;
use serde_json::{Value, json};
use support::{Folder, Host, assert_failed, cookies};

/// Sends `bytes` as they are and ends the input. The answers.
fn answers_to(bytes: &[u8]) -> (Vec<Value>, String) {
    let folder = Folder::new();
    let mut host = Host::start(&folder);
    host.send_bytes(bytes);
    // Something that has an answer, to know when the others have come.
    host.send_text(r#"{"v":1,"id":99,"type":"ping"}"#);
    let mut answers = Vec::new();
    loop {
        let answer = host.answer();
        if answer["id"] == json!(99) {
            assert_eq!(answer["running"], json!(false));
            return (answers, host.finish());
        }
        answers.push(answer);
    }
}

fn frame(body: &[u8]) -> Vec<u8> {
    let length = u32::try_from(body.len()).unwrap();
    [&length.to_ne_bytes(), body].concat()
}

/// A single bad message, after which the host goes on.
#[track_caller]
fn refused(body: &[u8], id: Option<i64>) {
    let (answers, log) = answers_to(&frame(body));
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_failed(&answers[0], id, "bad_request");
    assert_eq!(log.lines().count(), 1, "{log}");
}

#[test]
fn what_is_not_json_is_refused() {
    refused(b"", None);
    refused(b"s3cr3t", None);
    refused(
        b"{\"v\":1,\"id\":1,\"type\":\"add\",\"links\":[\"s3cr3t",
        None,
    );
    refused(b"\xff\xfe\x00s3cr3t", None);
}

#[test]
fn ten_thousand_nested_arrays_are_refused() {
    let (open, close) = ("[".repeat(10_000), "]".repeat(10_000));
    refused(open.as_bytes(), None);
    refused(format!("{open}{close}").as_bytes(), None);
    let links = format!(r#"{{"v":1,"id":5,"type":"add","links":{open}{close}}}"#);
    refused(links.as_bytes(), Some(5));
}

#[test]
fn unknown_types_and_versions_are_refused() {
    refused(br#"{"v":1,"id":5,"type":"s3cr3t"}"#, Some(5));
    refused(br#"{"v":2,"id":5,"type":"show"}"#, Some(5));
    refused(br#"{"v":1,"id":5,"type":"add","links":[]}"#, Some(5));
}

/// With the app's own limits, before it is started.
#[test]
fn links_that_break_a_limit_are_refused() {
    let add = |link: Value| {
        let message = json!({"v": 1, "id": 5, "type": "add", "links": [link]});
        refused(message.to_string().as_bytes(), Some(5));
    };
    add(json!({"url": ""}));
    add(json!({"url": "https://a.example/s3cr3t\nb"}));
    add(json!({"url": format!("https://a.example/s3cr3t{}", "a".repeat(16 * 1024))}));
    add(json!({"url": "a", "headers": [{"name": "Cookie", "value": "s3cr3t\r\nb: c"}]}));
    add(json!({"url": "a", "headers": vec![json!({"name": "Cookie", "value": "s3cr3t"}); 65]}));
}

#[test]
fn cookies_that_break_a_limit_are_refused() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut message = cookies(5, "");
        change(&mut message);
        refused(message.to_string().as_bytes(), Some(5));
    };
    refused(cookies(5, "\r\nX: s3cr3t").to_string().as_bytes(), Some(5));
    with(&|m| m["cookies"][0]["value"] = "s3cr3t".repeat(1000).into());
    with(&|m| m["cookies"][0]["path"] = "/s3cr3t\n".into());
    with(&|m| m["cookies"] = vec![m["cookies"][0].clone(); 401].into());
    with(&|m| m["cookies"] = json!([]));
    with(&|m| m["site"] = "https://a.example/s3cr3t".into());
    with(&|m| m["from"] = Value::Null);
}

#[test]
fn a_message_may_have_the_largest_size_and_no_more() {
    let mut body = br#"{"v":1,"id":5,"type":"ping"}"#.to_vec();
    body.resize(MAX_FRAME, b' ');
    let (answers, _) = answers_to(&frame(&body));
    assert_eq!(answers[0]["ok"], json!(true));

    // One byte more is passed over, and the next message is found.
    body.push(b' ');
    let (answers, log) = answers_to(&frame(&body));
    assert_eq!(answers.len(), 1);
    assert_failed(&answers[0], None::<i64>, "bad_request");
    assert_eq!(log.lines().count(), 1, "{log}");
}

/// The input ends where a message has not.
#[track_caller]
fn cut(bytes: &[u8], answers: usize) {
    let folder = Folder::new();
    let mut host = Host::start(&folder);
    host.send_bytes(bytes);
    for _ in 0..answers {
        assert_failed(&host.answer(), None::<i64>, "bad_request");
    }
    assert_eq!(host.finish().lines().count(), 1);
}

#[test]
fn a_length_of_four_gigabytes_is_refused() {
    cut(&[0xff; 4], 1);
    cut(&[&[0xff; 4], &b"s3cr3t"[..]].concat(), 1);
}

#[test]
fn a_cut_message_ends_the_host() {
    cut(&[1], 0);
    cut(&5u32.to_ne_bytes(), 0);
    cut(&[&100u32.to_ne_bytes(), &b"{\"s3cr3t"[..]].concat(), 0);
}

#[test]
fn an_input_that_ends_at_once_ends_the_host() {
    assert_eq!(Host::start(&Folder::new()).finish(), "");
}

#[test]
fn a_browser_that_no_longer_reads_is_no_error() {
    let folder = Folder::new();
    let mut child = Host::command(&folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    drop(child.stderr.take());
    let message = frame(b"no");
    child.stdin.take().unwrap().write_all(&message).unwrap();
    assert!(child.wait().unwrap().success());
}
