//! `manifest`, `install` and `uninstall`, always with a home folder of the
//! test's own.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use support::{Folder, HOST};

const FILE: &str = "app.allmedia.host.json";

fn run(command: &str, root: &Path, more: &[&str]) -> Output {
    Command::new(HOST)
        .arg(command)
        .args(more)
        .arg("--root")
        .arg(root)
        .output()
        .unwrap()
}

/// The folder that the browser's own page names.
fn folder_of(browser: &str, home: &Path) -> PathBuf {
    let folder = match (browser, cfg!(target_os = "macos")) {
        ("chrome", true) => "Library/Application Support/Google/Chrome/NativeMessagingHosts",
        ("edge", true) => "Library/Application Support/Microsoft Edge/NativeMessagingHosts",
        ("chromium", true) => "Library/Application Support/Chromium/NativeMessagingHosts",
        ("firefox", true) => "Library/Application Support/Mozilla/NativeMessagingHosts",
        ("chrome", false) => ".config/google-chrome/NativeMessagingHosts",
        ("edge", false) => ".config/microsoft-edge/NativeMessagingHosts",
        ("chromium", false) => ".config/chromium/NativeMessagingHosts",
        ("firefox", false) => ".mozilla/native-messaging-hosts",
        _ => panic!("{browser}"),
    };
    home.join(folder)
}

#[cfg(unix)]
#[test]
fn a_manifest_is_installed_and_removed() {
    for (browser, id, key, listed) in [
        (
            "chrome",
            "abc",
            "allowed_origins",
            "chrome-extension://abc/",
        ),
        ("edge", "abc", "allowed_origins", "chrome-extension://abc/"),
        (
            "chromium",
            "abc",
            "allowed_origins",
            "chrome-extension://abc/",
        ),
        (
            "firefox",
            "amd@example.org",
            "allowed_extensions",
            "amd@example.org",
        ),
    ] {
        let home = Folder::new();
        let folder = folder_of(browser, home.path());
        fs::create_dir_all(&folder).unwrap();
        let other = folder.join("com.example.other.json");
        fs::write(&other, r#"{"name":"com.example.other"}"#).unwrap();

        let options = ["--browser", browser, "--id", id];
        // Twice: an update writes it again.
        for _ in 0..2 {
            let output = run("install", home.path(), &options);
            assert!(output.status.success(), "{output:?}");
        }
        let text = fs::read(folder.join(FILE)).unwrap();
        let manifest: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(manifest["name"], json!("app.allmedia.host"));
        assert_eq!(manifest["type"], json!("stdio"));
        assert_eq!(manifest[key], json!([listed]));
        let path = Path::new(manifest["path"].as_str().unwrap());
        assert!(path.is_absolute());
        assert_eq!(
            path.canonicalize().unwrap(),
            Path::new(HOST).canonicalize().unwrap()
        );
        // Nothing half-written stays behind.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);

        // The second time there is nothing to do.
        for _ in 0..2 {
            let output = run("uninstall", home.path(), &options);
            assert!(output.status.success(), "{output:?}");
            assert!(!folder.join(FILE).exists());
        }
        assert!(other.exists());
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_names_another_host_is_not_removed() {
    let home = Folder::new();
    let folder = folder_of("chrome", home.path());
    fs::create_dir_all(&folder).unwrap();
    for text in [r#"{"name":"com.example.other"}"#, "not a manifest"] {
        fs::write(folder.join(FILE), text).unwrap();
        let output = run("uninstall", home.path(), &["--browser", "chrome"]);
        assert!(!output.status.success());
        assert_eq!(fs::read_to_string(folder.join(FILE)).unwrap(), text);
    }
}

#[test]
fn a_manifest_is_printed_and_nothing_written() {
    let home = Folder::new();
    let options = ["--browser", "chrome", "--id", "abc", "--host-path", "a/b"];
    let output = run("manifest", home.path(), &options);
    assert!(output.status.success(), "{output:?}");
    let manifest: Value = serde_json::from_slice(&output.stdout).unwrap();
    let path = Path::new(manifest["path"].as_str().unwrap());
    assert!(path.is_absolute() && path.ends_with("a/b"));
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn a_command_that_can_not_work_is_an_error_and_writes_nothing() {
    let home = Folder::new();
    for (command, options) in [
        ("install", &[][..]),
        ("install", &["--browser", "chrome"]),
        ("install", &["--id", "abc"]),
        ("install", &["--browser", "opera", "--id", "abc"]),
        ("install", &["--browser", "chrome", "--id", "*"]),
        ("install", &["--browser", "chrome", "--id"]),
        ("install", &["--browser", "chrome", "--id", "abc", "--all"]),
        (
            "install",
            &[
                "--browser",
                "chrome",
                "--id",
                "abc",
                "--host-path",
                "/no/such/host",
            ],
        ),
        ("manifest", &["--browser", "chrome"]),
        ("uninstall", &["--id", "abc"]),
    ] {
        let output = run(command, home.path(), options);
        assert!(!output.status.success(), "{command} {options:?}");
        assert!(output.stdout.is_empty() && !output.stderr.is_empty());
    }
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn windows_is_told_the_registry_key() {
    let home = Folder::new();
    let _ = folder_of("chrome", home.path());
    let output = run(
        "install",
        home.path(),
        &["--browser", "chrome", "--id", "abc"],
    );
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains(r"Google\Chrome\NativeMessagingHosts\app.allmedia.host"));
}
