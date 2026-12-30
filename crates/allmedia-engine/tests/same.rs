//! Whether another link leads to the file that a partial download is of.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use allmedia_engine::{Engine, ResumeState, SameFile, Segment, UrlSource};
use allmedia_net::{Net, NetConfig, Url};
use allmedia_testkit::{ServerConfig, body, body_salted, serve};

const LEN: usize = 1024 * 1024;

/// A partial file of `body(LEN)` with two segments that have begun.
struct Partial {
    path: PathBuf,
    state: ResumeState,
}

impl Partial {
    fn new(name: &str) -> Self {
        let name = format!("allmedia-engine-same-{name}-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let segment = |start, end, downloaded| Segment {
            start,
            end,
            downloaded,
        };
        let segments = vec![
            segment(0, 499_999, 300_000),
            segment(500_000, LEN as u64 - 1, 1000),
        ];
        let mut file = vec![0; LEN];
        let whole = body(LEN);
        file[..300_000].copy_from_slice(&whole[..300_000]);
        file[500_000..501_000].copy_from_slice(&whole[500_000..501_000]);
        std::fs::write(&path, file).unwrap();
        let state = ResumeState {
            total: LEN as u64,
            segments,
            as_sent: true,
            ..ResumeState::default()
        };
        Self { path, state }
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn engine() -> Engine {
    Engine::new(Net::new(&NetConfig::default()).unwrap())
}

#[tokio::test]
async fn an_answer_is_judged_as_a_resume_would() {
    let server = serve(ServerConfig::new(16)).await;
    server.add_file("/tagged", LEN, "\"a\"");
    server.add_file("/bare", LEN, "");
    server.add_file("/other", LEN + 1, "\"a\"");
    let engine = engine();
    let of = |etag: Option<&str>, last_modified: Option<&str>| ResumeState {
        total: LEN as u64,
        etag: etag.map(str::to_owned),
        last_modified: last_modified.map(str::to_owned),
        as_sent: true,
        ..ResumeState::default()
    };
    let date = Some("Wed, 21 Oct 2015 07:28:00 GMT");
    for (path, state, same) in [
        ("/tagged", of(Some("\"a\""), None), SameFile::Yes),
        ("/tagged", of(Some("\"b\""), None), SameFile::No),
        ("/tagged", of(None, date), SameFile::Unsure),
        ("/bare", of(Some("\"a\""), None), SameFile::Unsure),
        ("/bare", of(None, None), SameFile::Unsure),
        ("/other", of(Some("\"a\""), None), SameFile::No),
    ] {
        let source = UrlSource::new(server.url_for(path));
        let info = engine.probe(&source).await.unwrap();
        assert_eq!(state.is_of(&info), same, "{path} {state:?}");
    }
}

#[tokio::test]
async fn the_bytes_tell_where_nothing_else_does() {
    let server = serve(ServerConfig::new(16)).await;
    let partial = Partial::new("bytes");
    server.add_body("/same", body(LEN), "");
    server.add_body("/other", body_salted(LEN, 7), "");
    // The first segment is the same, and the other is not.
    let mut half = body(LEN);
    half[500_900] ^= 1;
    server.add_body("/half", half, "");

    let engine = engine();
    let has = async |url: Url, state: &ResumeState| {
        let source = UrlSource::new(url);
        let info = engine.probe(&source).await.unwrap();
        let has = engine.has_the_bytes(&source, &info, state, &partial.path);
        has.await.unwrap()
    };
    assert!(has(server.url_for("/same"), &partial.state).await);
    assert!(!has(server.url_for("/other"), &partial.state).await);
    assert!(!has(server.url_for("/half"), &partial.state).await);
    let empty = ResumeState {
        segments: Vec::new(),
        ..partial.state.clone()
    };
    assert!(!has(server.url_for("/same"), &empty).await);

    // Only what is compared was asked for.
    let served = server.state.bytes_served_on("/same");
    assert!(served < 70_000, "{served}");
}
