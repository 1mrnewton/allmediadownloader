//! Saved progress that cannot be read costs the progress, not the download,
//! and the log says so.
//!
//! In a file of its own: the test listens to the log of the whole process.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Core, JobState};
use allmedia_store::{ProgressUpdate, Store};
use allmedia_testkit::{ServerConfig, serve};
use support::{warnings::Warnings, *};

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_resume_record_starts_the_download_over() {
    const SIZE: usize = 2048 * KIB;
    let warnings = Warnings::listen();

    let server = serve(ServerConfig::new(SIZE)).await;
    hold_back(&server);
    let dir = temp_dir("damaged-resume");
    let database = dir.join("amd.sqlite3");
    let mut cfg = config(&dir);
    cfg.database = Some(database.clone());
    cfg.connections = Some(1);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = core
        .add(AddRequest::new(server.url().as_str()))
        .await
        .unwrap();
    wait_for(&core, id, "saved progress", |j| j.downloaded > 0).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "pause", is(JobState::Paused)).await;
    core.shutdown().await.unwrap();
    drop(core);

    let store = Store::open(&database).unwrap();
    let damaged = ProgressUpdate {
        total: paused.total,
        downloaded: paused.downloaded,
        resume: Some(r#"{"total":2097152,"segm"#.into()),
    };
    store.save_progress(vec![(id, damaged)]).await.unwrap();
    drop(store);

    let_through(&server);
    let before = server.state.range_log.lock().unwrap().len();
    let core = Core::spawn(cfg).await.unwrap();
    core.resume(id).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    assert_eq!(
        ranges_since(&server, before),
        [format!("bytes=0-{}", SIZE - 1)],
        "the whole file was asked for again"
    );

    let told = warnings.with("saved progress");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(&format!("id={id}")), "{told:?}");
    assert!(told[0].contains("EOF"), "the reason is there: {told:?}");
    core.shutdown().await.unwrap();
}
