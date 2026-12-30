//! What the log says of a command after a download that goes wrong. It
//! listens to the log, so it is alone in its file.

#![allow(clippy::unwrap_used)]
#![cfg(unix)]

mod support;

use allmedia_core::{AddRequest, Change, Core, JobState};
use allmedia_testkit::{ServerConfig, serve};
use support::{warnings::Warnings, *};

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_fails_is_one_line_with_the_name_of_the_program() {
    let warnings = Warnings::listen();
    let dir = temp_dir("then-run-fails");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let mut cfg = config(&dir);
    cfg.timetable = true;
    let core = Core::spawn(cfg).await.unwrap();
    let missing = dir.join("private folder").join("no tool");
    for (typed, name) in [
        (format!("'{}' --token sesame", missing.display()), "no tool"),
        ("/bin/sh -c 'exit 3' sesame".into(), "sh"),
    ] {
        let before = warnings.with("").len();
        core.change_setting(Change::ThenRun(typed)).await.unwrap();
        let id = core.add(AddRequest::new(server.url())).await.unwrap();
        // The download is none the worse for it.
        wait_for(&core, id, "the end", is(JobState::Completed)).await;
        wait_until("a line in the log", || warnings.with("").len() > before).await;
        let lines = warnings.with("").split_off(before);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(&format!("program={name} ")), "{lines:?}");
        for private in ["sesame", "exit 3", "private folder", "file.bin"] {
            assert!(!lines[0].contains(private), "{private} in {lines:?}");
        }
    }
    core.shutdown().await.unwrap();
}
