//! What `shutdown` answers when the last save does not work out.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Core, CoreError};
use allmedia_testkit::{ServerConfig, serve};
use support::*;

/// A database that takes new jobs and refuses every change to one, as on a
/// disk that has run full: the first version of the schema, and
///
/// ```sql
/// CREATE TRIGGER refuse BEFORE UPDATE ON jobs
/// BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;
/// ```
const REFUSES_UPDATES: &[u8] = include_bytes!("fixtures/refuses-updates.sqlite3");

#[tokio::test(flavor = "multi_thread")]
async fn a_last_save_that_fails_is_an_error_and_the_core_stops() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("shutdown-unsaved");
    let mut cfg = config(&dir);
    cfg.connections = 1;
    let database = dir.join("amd.sqlite3");
    std::fs::write(&database, REFUSES_UPDATES).unwrap();
    cfg.database = Some(database);

    // Nothing to save, nothing lost.
    let core = Core::spawn(cfg.clone()).await.unwrap();
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    let answer = core.shutdown().await;
    let Err(CoreError::NotSaved(why)) = &answer else {
        panic!("{answer:?}");
    };
    assert!(why.contains("disk is full"), "{why}");
    let words = answer.unwrap_err().to_string();
    assert!(words.contains("without saving everything"), "{words}");

    assert!(matches!(core.list().await, Err(CoreError::Shutdown)));
    assert!(matches!(core.shutdown().await, Err(CoreError::Shutdown)));
}
