//! Saved progress that cannot be read costs the progress, not the download,
//! and the log says so.
//!
//! In a file of its own: the test listens to the log of the whole process.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fmt::{Debug, Write as _},
    sync::{Arc, Mutex},
};

use allmedia_core::{AddRequest, Core, JobState};
use allmedia_store::{ProgressUpdate, Store};
use allmedia_testkit::{ServerConfig, serve};
use support::*;
use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};

/// Keeps every warning as one line of `field=value` pairs.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, "{field}={value:?} ");
    }
}

impl Subscriber for Warnings {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    fn event(&self, event: &Event<'_>) {
        let mut line = Line(String::new());
        event.record(&mut line);
        self.0.lock().unwrap().push(line.0);
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_resume_record_starts_the_download_over() {
    const SIZE: usize = 2048 * KIB;
    let warnings = Warnings::default();
    tracing::subscriber::set_global_default(warnings.clone()).unwrap();

    let server = serve(ServerConfig::new(SIZE)).await;
    hold_back(&server);
    let dir = temp_dir("damaged-resume");
    let database = dir.join("amd.sqlite3");
    let mut cfg = config(&dir);
    cfg.database = Some(database.clone());
    cfg.connections = 1;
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

    let told: Vec<String> = warnings
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("saved progress"))
        .cloned()
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(&format!("id={id}")), "{told:?}");
    assert!(told[0].contains("EOF"), "the reason is there: {told:?}");
    core.shutdown().await.unwrap();
}
