//! Whether macOS knows of the guard, read from its own list.
#![cfg(target_os = "macos")]

use std::{
    env,
    process::{self, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use allmedia_notify::{App, Awake};

const APP: App = App {
    name: "Test",
    id: "invalid.test",
};
const WHY: &str = "A test of allmedia-notify";

/// Only ends a test that hangs.
const LIMIT: Duration = Duration::from_secs(60);

/// Set for the process that [`the_end_of_the_process_releases_it`] starts.
const HOLD: &str = "ALLMEDIA_NOTIFY_TEST_HOLD";

/// The line about `process` in the system's list, which this only reads.
fn listed(process: u32) -> Option<String> {
    let list = Command::new("/usr/bin/pmset")
        .args(["-g", "assertions"])
        .output()
        .expect("pmset runs");
    assert!(list.status.success(), "{list:?}");
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    let of_process = format!("pid {process}(");
    list.lines()
        .find(|line| line.contains(&of_process) && line.contains(WHY))
        .map(str::to_owned)
}

/// The guard's thread and the system take a moment.
fn wait_until_listed(process: u32, expected: bool) -> Option<String> {
    let start = Instant::now();
    loop {
        let line = listed(process);
        if line.is_some() == expected {
            return line;
        }
        assert!(start.elapsed() < LIMIT, "listed: {line:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn listed_while_the_guard_lives() {
    let awake = Awake::new(APP);
    assert_eq!(listed(process::id()), None);

    let guard = awake.hold(WHY);
    let line = wait_until_listed(process::id(), true).expect("a line");
    println!("{line}");
    // The computer stays awake, and the display may turn off.
    assert!(line.contains("PreventUserIdleSystemSleep"), "{line}");
    assert!(!line.contains("Display"), "{line}");

    drop(guard);
    wait_until_listed(process::id(), false);
}

#[test]
fn the_end_of_the_process_releases_it() {
    // This test again, as a process that holds a guard until it is killed.
    if env::var_os(HOLD).is_some() {
        let _guard = Awake::new(APP).hold(WHY);
        thread::sleep(LIMIT);
        return;
    }
    let mut holder = Command::new(env::current_exe().expect("the test's own path"))
        .args(["--exact", "the_end_of_the_process_releases_it"])
        .env(HOLD, "1")
        .stdout(Stdio::null())
        .spawn()
        .expect("the test starts again");
    let process = holder.id();
    wait_until_listed(process, true);

    holder.kill().expect("the process is killed");
    holder.wait().expect("the process ends");
    wait_until_listed(process, false);
}
