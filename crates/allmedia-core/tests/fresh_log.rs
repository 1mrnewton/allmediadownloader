//! Nothing that opens a file for whoever has it is in the log: what is behind
//! the path of a link or a page, and the headers. Alone in its file, for it
//! hears everything that is written.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::Ordering;

use allmedia_core::{AddRequest, CaughtPage, Core, CoreHandle, FailureKind, JobState};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::serve_stream, warnings::Warnings, *};

/// In every link, page and cookie here, and in nothing else.
const SECRET: &str = "HUNTER2";
const LEN: usize = 1024 * KIB;

fn caught(server: &Server, path: &str) -> AddRequest {
    let page = CaughtPage {
        url: format!("https://files.example/get?token={SECRET}"),
        ..CaughtPage::default()
    };
    AddRequest {
        headers: vec![("Cookie".into(), format!("session={SECRET}"))],
        page: Some(page),
        ..AddRequest::new(server.url_for(path).to_string())
    }
}

async fn goes_on(core: &CoreHandle, server: &Server, old: &str, held: &str, new: &str) {
    let gate = server.hold(held, 300 * KIB as u64);
    let id = core.add(caught(server, old)).await.unwrap();
    wait_for(core, id, "progress", |j| j.downloaded > 0).await;
    server.expire(old);
    server.expire(held);
    gate.open();
    wait_for_failure(core, id).await;
    core.wait_for_fresh_link(id).await.unwrap();
    let other = server.url_for(&format!("/other?sig={SECRET}"));
    core.use_link(id, other.as_str()).await.unwrap_err();
    let added = core.add_or_go_on(caught(server, new)).await.unwrap();
    assert!(added.goes_on);
    wait_for(core, id, "completion", is(JobState::Completed)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_link_and_no_cookie_is_in_the_log() {
    let log = Warnings::everything();
    let dir = temp_dir("fresh-log");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let server = serve(ServerConfig::new(16)).await;
    server.state.expired_status.store(410, Ordering::SeqCst);

    let [old, new] = [1, 2].map(|n| format!("/a.bin?sig={SECRET}{n}"));
    server.add_file(&old, LEN, "\"a\"");
    server.add_file(&new, LEN, "\"a\"");
    server.add_file(&format!("/other?sig={SECRET}"), LEN + 1, "\"a\"");
    goes_on(&core, &server, &old, &old, &new).await;

    let [old, new] = [1, 2].map(|n| format!("?sig={SECRET}{n}"));
    serve_stream(&server, "/hls/", &old);
    let held = format!("/hls/seg1.m4s{old}");
    // The piece is smaller than what `goes_on` lets through.
    let gate = server.hold(&held, 0);
    let stream = format!("/hls/index.m3u8{old}");
    let id = core.add(caught(&server, &stream)).await.unwrap();
    gate.holds(1).await;
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    for piece in ["index.m3u8", "seg1.m4s", "seg2.m4s"] {
        server.expire(&format!("/hls/{piece}{old}"));
    }
    gate.open();
    wait_for_failure(&core, id).await;
    core.wait_for_fresh_link(id).await.unwrap();
    serve_stream(&server, "/hls/", &new);
    let stream = format!("/hls/index.m3u8{new}");
    let added = core.add_or_go_on(caught(&server, &stream)).await.unwrap();
    assert!(added.goes_on);
    wait_for(&core, id, "completion", is(JobState::Completed)).await;

    // A page that leads nowhere.
    let gone = core.add(caught(&server, &format!("/gone?sig={SECRET}")));
    expect_failure(&core, gone.await.unwrap(), FailureKind::Server).await;
    core.shutdown().await.unwrap();
    assert!(!log.with("a fresh link").is_empty(), "it does listen");
    assert_eq!(log.with(SECRET), [""; 0]);
}
