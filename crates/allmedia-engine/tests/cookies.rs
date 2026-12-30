//! Cookies that a server sets on the way to a file, seen by three servers.
//!
//! In a file of its own: it listens to every log line of its process.

#![allow(clippy::unwrap_used)]

use std::{
    fmt::{Debug, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_engine::{DownloadRequest, Engine, Outcome, SourceRequest, UrlSource};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_testkit::{Server, ServerConfig, serve};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};

const KIB: usize = 1024;

/// Keeps every log line there is, of every crate and level.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {field}={value:?}");
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
        span.record(&mut Fields(&mut self.0.lock().unwrap()));
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, values: &span::Record<'_>) {
        values.record(&mut Fields(&mut self.0.lock().unwrap()));
    }

    fn event(&self, event: &Event<'_>) {
        let mut log = self.0.lock().unwrap();
        let _ = write!(log, "\n{}", event.metadata().target());
        event.record(&mut Fields(&mut log));
    }

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

/// The cookies of each request to `path`.
fn cookies(server: &Server, path: &str) -> Vec<Option<String>> {
    let log = server.state.requests_to(path);
    let cookies = log.iter().map(|asked| asked.header("cookie"));
    cookies.map(|cookies| cookies.map(str::to_owned)).collect()
}

#[tokio::test]
async fn a_cookie_set_on_the_way_goes_back_to_its_own_server_only() {
    let log = Log::default();
    tracing::subscriber::set_global_default(log.clone()).unwrap();

    let first = serve(ServerConfig::new(1)).await;
    let second = serve(ServerConfig::new(1)).await;
    let last = serve(ServerConfig::new(1024 * KIB)).await;
    let to = |server: &Server, path: &str| server.url_for(path).to_string();
    // The first sets one and wants it at its next link. The other two are on
    // the same host and are other servers all the same.
    let link = first.redirect("/get", "/next");
    first.set_header("/get", "Set-Cookie", "one=hunter-1; Path=/; HttpOnly");
    first.redirect("/next", &to(&second, "/hop"));
    second.redirect("/hop", &to(&last, "/ticket"));
    second.set_header("/hop", "Set-Cookie", "two=hunter-2; Path=/");
    last.redirect("/ticket", "/file.bin");
    last.set_header("/ticket", "Set-Cookie", "three=hunter-3; Path=/");
    last.set_header("/ticket", "Set-Cookie", "far=hunter-4; Path=/elsewhere");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("way-cookies");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    });
    let engine = Engine::new(net.unwrap());
    let request = |link: &Url, resume| {
        let source = SourceRequest::new(link.clone()).header("Cookie", "own=1");
        let mut request = DownloadRequest::new(Arc::new(UrlSource(source)), folder.join("f.bin"));
        request.options.connections = 4;
        request.options.min_split = 64 * KIB as u64;
        request.resume = resume;
        request
    };

    // Paused on the way, so that a second run finds the way by itself.
    let gate = last.hold("/file.bin", 32 * KIB as u64);
    let handle = engine.start(request(&link, None));
    tokio::time::timeout(Duration::from_secs(60), gate.holds(4))
        .await
        .unwrap();
    handle.control().pause();
    let paused = handle.wait().await.unwrap();
    let Outcome::Paused(state) = paused else {
        panic!("not paused: {paused:?}");
    };
    assert!(state.is_some());
    assert!(!format!("{state:?}").contains("hunter"));
    gate.open();
    let asked = last.state.requests_to("/file.bin").len();
    let outcome = engine.start(request(&link, state)).wait().await.unwrap();
    assert!(matches!(outcome, Outcome::Completed { .. }), "{outcome:?}");
    assert!(std::fs::read(folder.join("f.bin")).unwrap() == *last.body);

    for got in cookies(&first, "/get") {
        assert_eq!(got.as_deref(), Some("own=1"));
    }
    for got in cookies(&first, "/next") {
        assert_eq!(got.as_deref(), Some("own=1; one=hunter-1"));
    }
    assert_eq!(cookies(&second, "/hop"), [None, None]);
    assert_eq!(cookies(&last, "/ticket"), [None, None]);
    // The probe, and every part that went there directly.
    let parts = cookies(&last, "/file.bin");
    assert!(asked >= 5 && parts.len() > asked, "{asked} {}", parts.len());
    for got in parts {
        assert_eq!(got.as_deref(), Some("three=hunter-3"));
    }

    let log = log.0.lock().unwrap();
    assert!(log.contains("connection open"), "nothing was listened to");
    let line = log.lines().find(|line| line.contains("hunter"));
    assert_eq!(line, None);
    let _ = std::fs::remove_dir_all(&folder);
}
