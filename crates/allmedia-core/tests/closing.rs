//! No call hangs on a core that is stopping, or that has stopped.

#![allow(clippy::unwrap_used)]

mod support;

use std::{fmt::Debug, future::Future, pin::Pin, time::Duration};

use allmedia_core::{
    AddRequest, Change, Choice, Core, CoreError, CoreHandle, JobId, JobState, Quality,
};
use allmedia_testkit::{ServerConfig, serve};
use rusqlite::Connection;
use support::*;
use tokio::task::JoinSet;

/// What a caller is promised.
const PROMPT: Duration = Duration::from_secs(2);

type Call = Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send>>;

/// Every call there is, but the first `shutdown`.
fn every_call(core: &CoreHandle, id: JobId, link: &str) -> Vec<(&'static str, Call)> {
    fn call<T: Debug, F>(core: &CoreHandle, ask: impl FnOnce(CoreHandle) -> F) -> Call
    where
        F: Future<Output = Result<T, CoreError>> + Send + 'static,
    {
        let asked = ask(core.clone());
        Box::pin(async move { asked.await.map(|_| ()) })
    }
    let link = || link.to_owned();
    let (a, b, c) = (link(), link(), link());
    let choice = Choice::Selector("best".into());
    vec![
        (
            "add",
            call(
                core,
                |core| async move { core.add(AddRequest::new(a)).await },
            ),
        ),
        (
            "pause",
            call(core, move |core| async move { core.pause(id).await }),
        ),
        (
            "resume",
            call(core, move |core| async move { core.resume(id).await }),
        ),
        (
            "remove",
            call(core, move |core| async move { core.remove(id, true).await }),
        ),
        ("list", call(core, |core| async move { core.list().await })),
        (
            "inspect",
            call(core, |core| async move { core.inspect(&b).await }),
        ),
        (
            "inspect_with",
            call(core, |core| async move {
                core.inspect_with(&c, Vec::new()).await
            }),
        ),
        (
            "choices",
            call(core, move |core| async move { core.choices(id).await }),
        ),
        (
            "offers",
            call(core, move |core| async move {
                core.offers(id, vec![Quality::Best]).await
            }),
        ),
        (
            "choose",
            call(
                core,
                move |core| async move { core.choose(id, choice).await },
            ),
        ),
        (
            "add_many",
            call(core, move |core| async move {
                core.add_many(vec![AddRequest::new("https://site.example/a")])
                    .await
            }),
        ),
        (
            "set_folder",
            call(core, move |core| async move {
                core.set_folder(id, "/tmp/elsewhere").await
            }),
        ),
        (
            "settings",
            call(core, |core| async move { core.settings().await }),
        ),
        (
            "change_setting",
            call(core, |core| async move {
                core.change_setting(Change::Connections(2)).await
            }),
        ),
        (
            "set_speed_limit",
            call(core, |core| async move { core.set_speed_limit(1).await }),
        ),
        (
            "set_max_active",
            call(core, |core| async move { core.set_max_active(1).await }),
        ),
        (
            "pause_all",
            call(core, |core| async move { core.pause_all().await }),
        ),
        (
            "resume_all",
            call(core, |core| async move { core.resume_all().await }),
        ),
        (
            "shutdown",
            call(core, |core| async move { core.shutdown().await }),
        ),
    ]
}

/// Makes all of them at the same time. None may go through.
async fn all_end_at_once(core: &CoreHandle, id: JobId, link: &str, when: &str) {
    let mut calls = JoinSet::new();
    for (name, call) in every_call(core, id, link) {
        calls.spawn(async move { (name, tokio::time::timeout(PROMPT, call).await) });
    }
    while let Some(ended) = calls.join_next().await {
        let (name, answer) = ended.unwrap();
        assert!(
            matches!(answer, Ok(Err(CoreError::Shutdown))),
            "{name} {when} the shutdown: {answer:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_call_ends_during_and_after_a_shutdown() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("closing");
    let mut cfg = config(&dir);
    let database = dir.join("amd.sqlite3");
    cfg.database = Some(database.clone());
    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| {
        j.state == JobState::Downloading && j.downloaded > 0
    })
    .await;

    // The core waits for this lock when it saves, and hears nothing.
    let other = Connection::open(database).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let link = server.url().to_string();
    let (stopped, ()) = tokio::join!(core.shutdown(), async {
        all_end_at_once(&core, id, &link, "during").await;
        other.execute_batch("COMMIT").unwrap();
    });
    stopped.unwrap();
    all_end_at_once(&core, id, &link, "after").await;
}

/// A UI has a thread of its own, without a runtime.
#[test]
fn a_call_ends_on_a_thread_without_a_timer() {
    let dir = temp_dir("closing-plain");
    let core = Core::start(config(&dir)).unwrap();
    block_on(core.shutdown()).unwrap();
    let after = block_on(core.list());
    assert!(matches!(after, Err(CoreError::Shutdown)), "{after:?}");
}

/// Polls a future on this thread, with nothing around it.
fn block_on<T>(future: impl Future<Output = T>) -> T {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::sync::Arc::new(Unpark(std::thread::current())).into();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        std::thread::park();
    }
}
