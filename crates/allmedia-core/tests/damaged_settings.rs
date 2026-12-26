//! Settings that can't be read cost what they were, not the app, and the log
//! says so once.
//!
//! In a file of its own: the test listens to the log of the whole process.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Change, Core, JobState, Settings};
use allmedia_store::Store;
use allmedia_testkit::{ServerConfig, serve};
use support::{warnings::Warnings, *};

#[tokio::test(flavor = "multi_thread")]
async fn damaged_settings_give_defaults_a_line_in_the_log_and_a_working_core() {
    let warnings = Warnings::listen();
    let server = serve(ServerConfig::new(100 * KIB)).await;
    let dir = temp_dir("damaged-settings");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));

    // Cut off in the middle, and one setting that is wrong among others.
    let cut = r#"{"version":1,"downloads_at_once":5,"conn"#;
    let wrong = r#"{"version":1,"downloads_at_once":5,"then_run":7,"ffmpeg":"private/ffmpeg"}"#;
    for (at, (saved, lines, at_once)) in [(cut, 1, 3), (wrong, 2, 5)].into_iter().enumerate() {
        let store = Store::open(cfg.database.as_deref().unwrap()).unwrap();
        store.set_setting("settings", saved).await.unwrap();
        store.close().await;
        let before = warnings.with("setting").len();

        let core = Core::spawn(cfg.clone()).await.unwrap();
        let mut expected = Settings::default();
        let change = Change::DownloadsAtOnce(at_once);
        expected.apply(change).unwrap();
        for _ in 0..3 {
            assert_eq!(*core.settings().await.unwrap(), expected);
        }
        let id = core.add(AddRequest::new(server.url())).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await;
        let told = warnings.with("setting").split_off(before);
        assert_eq!(told.len(), lines, "{told:?}");
        assert!(
            !told.iter().any(|line| line.contains("private")),
            "a setting can be private: {told:?}"
        );

        // A change makes them whole again.
        let connections = 9 + u32::try_from(at).unwrap();
        let change = Change::Connections(connections);
        core.change_setting(change.clone()).await.unwrap();
        expected.apply(change).unwrap();
        core.shutdown().await.unwrap();
        let core = Core::spawn(cfg.clone()).await.unwrap();
        assert_eq!(*core.settings().await.unwrap(), expected);
        assert_eq!(warnings.with("setting").len(), before + lines);
        core.shutdown().await.unwrap();
    }
}
