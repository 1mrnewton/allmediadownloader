//! The options of the program itself. No window opens: whatever is asked here
//! is answered before the app would start.
#![allow(clippy::unwrap_used)]

use std::{
    path::PathBuf,
    process::{self, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Long enough for anything that is going to happen: the system may look into
/// a program for seconds before it runs it for the first time.
const LIMIT: Duration = Duration::from_secs(60);

/// Runs the app with a data folder that does not exist, and that must not
/// exist afterwards either.
fn run(args: &[&str]) -> Output {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "amd-options-{}-{}",
        args.len(),
        process::id()
    ));
    assert!(!folder.exists());
    let mut app = Command::new(env!("CARGO_BIN_EXE_allmedia"))
        .args(args)
        .env("ALLMEDIA_DATA_DIR", folder.join("data"))
        .env("ALLMEDIA_DOWNLOAD_DIR", folder.join("downloads"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // One that goes wrong has opened a window, and would stay.
    let until = Instant::now() + LIMIT;
    while app.try_wait().unwrap().is_none() {
        if Instant::now() > until {
            let _ = app.kill();
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = app.wait_with_output().unwrap();
    assert!(!folder.exists(), "{args:?} left something behind");
    output
}

/// The exit code, and what went to the output and to the errors.
fn said(args: &[&str]) -> (i32, String, String) {
    let output = run(args);
    let text = |bytes| String::from_utf8(bytes).unwrap();
    let code = output.status.code().unwrap();
    (code, text(output.stdout), text(output.stderr))
}

#[test]
fn help_and_version_are_printed_and_nothing_is_touched() {
    let version = format!("allmedia {}\n", env!("CARGO_PKG_VERSION"));
    for option in ["--version", "-V"] {
        assert_eq!(said(&[option]), (0, version.clone(), String::new()));
    }
    let (code, help, errors) = said(&["--help"]);
    assert_eq!((code, errors.as_str()), (0, ""));
    assert!(help.starts_with("All Media Downloader, the desktop app\n\nUsage:\n"));
    for word in [
        "--help",
        "--version",
        "magnet:",
        ".torrent",
        "allmedia:add?url=",
    ] {
        assert!(help.contains(word), "{word} is not in {help}");
    }
    assert_eq!(said(&["-h"]), (0, help, String::new()));
}

#[test]
fn an_unknown_option_is_one_sentence_and_a_failure() {
    let sentence = "allmedia has no option --nonsense: see `allmedia --help`.\n";
    let link = "https://a.example/f.zip";
    let failed = (2, String::new(), sentence.to_owned());
    assert_eq!(said(&["--nonsense"]), failed);
    // Nothing is added, either.
    assert_eq!(said(&[link, "--nonsense"]).0, 2);
}
