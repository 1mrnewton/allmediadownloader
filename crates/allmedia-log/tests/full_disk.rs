//! A disk that fills up while the log is written. A limit on the size of a
//! file, set by the shell for one process, does the same to it: a write that
//! goes over it lands in part, and the ones after it fail.

#![cfg(unix)]

use std::{env, fs, path::PathBuf, process::Command};

use allmedia_log::{Config, init};

const FOLDER: &str = "ALLMEDIA_LOG_TEST_FOLDER";
const LINES: usize = 200;

#[test]
fn a_full_disk_costs_lines_and_nothing_else() {
    let folder = env::temp_dir().join(format!("allmedia-log-full-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    // 4 blocks of 512 or 1024 bytes, by the shell. The signal that comes with
    // the limit would end the process; a full disk sends none.
    let run = Command::new("/bin/sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 4; exec \"$0\" \"$@\""])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "on_the_full_disk", "--ignored", "--nocapture"])
        .env(FOLDER, &folder)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{said}");
    assert!(said.contains("still running"), "{said}");

    let file = folder.join("app.log");
    let text = fs::read_to_string(&file).unwrap();
    assert!((2048..=4096).contains(&text.len()), "{}", text.len());
    assert!(!text.ends_with('\n'), "no line was cut: {text}");

    // There is room again: the next line is a whole one.
    init(Config::new(&file)).unwrap();
    tracing::info!(target: "allmedia_test", "room again");
    let text = fs::read_to_string(&file).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    assert!(
        lines
            .pop()
            .unwrap()
            .ends_with("INFO  allmedia_test room again")
    );
    lines.pop();
    assert!(!lines.is_empty());
    for (n, line) in lines.iter().enumerate() {
        assert!(
            line.ends_with(&format!("INFO  allmedia_test filling the disk n={n}")),
            "{line}"
        );
    }
    fs::remove_dir_all(&folder).unwrap();
}

/// Runs in the limited process.
#[test]
#[ignore = "started by the test above"]
fn on_the_full_disk() {
    let Some(folder) = env::var_os(FOLDER).map(PathBuf::from) else {
        return;
    };
    init(Config::new(folder.join("app.log"))).unwrap();
    for n in 0..LINES {
        tracing::info!(target: "allmedia_test", n, "filling the disk");
    }
    println!("still running");
}
