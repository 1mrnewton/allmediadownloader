//! `manifest`, `install`, `installed` and `uninstall`, always with a home folder
//! of the test's own.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::Value;
use support::{Folder, HOST};

#[cfg(unix)]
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
#[cfg(unix)]
fn folder_of(browser: &str, home: &Path) -> std::path::PathBuf {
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
        assert_eq!(manifest["name"], "app.allmedia.host");
        assert_eq!(manifest["type"], "stdio");
        assert_eq!(manifest[key], serde_json::json!([listed]));
        let path = Path::new(manifest["path"].as_str().unwrap());
        assert!(path.is_absolute());
        assert_eq!(
            path.canonicalize().unwrap(),
            Path::new(HOST).canonicalize().unwrap()
        );
        let output = run("installed", home.path(), &["--browser", browser]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, format!("{id}\n").as_bytes());
        // Nothing half-written stays behind.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);

        // The second time there is nothing to do.
        for _ in 0..2 {
            let output = run("uninstall", home.path(), &options);
            assert!(output.status.success(), "{output:?}");
            assert!(!folder.join(FILE).exists());
        }
        let output = run("installed", home.path(), &["--browser", browser]);
        assert!(output.status.success() && output.stdout.is_empty());
        assert!(other.exists());
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_names_another_host_is_kept_and_named() {
    let home = Folder::new();
    let folder = folder_of("chrome", home.path());
    fs::create_dir_all(&folder).unwrap();
    let place = folder.join(FILE);
    let options = ["--browser", "chrome", "--id", "abc"];
    for text in [r#"{"name":"com.example.other"}"#, "not a manifest", ""] {
        fs::write(&place, text).unwrap();
        for command in ["install", "uninstall"] {
            let output = run(command, home.path(), &options);
            assert_eq!(output.status.code(), Some(3), "{output:?}");
            assert_eq!(output.stdout, format!("{}\n", place.display()).as_bytes());
            assert!(!output.stderr.is_empty());
            assert_eq!(fs::read_to_string(&place).unwrap(), text);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        }
        // None of ours is there.
        let output = run("installed", home.path(), &options[..2]);
        assert!(output.status.success() && output.stdout.is_empty());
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
        ("installed", &["--id", "abc"]),
        ("uninstall", &["--id", "abc"]),
    ] {
        let output = run(command, home.path(), options);
        assert_eq!(output.status.code(), Some(1), "{command} {options:?}");
        assert!(output.stdout.is_empty() && !output.stderr.is_empty());
    }
    assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
}

/// With `--root` a file stands in for each key of the registry.
#[cfg(windows)]
#[test]
fn a_manifest_is_installed_and_removed_with_its_key() {
    for (browser, vendor, id) in [
        ("chrome", r"Google\Chrome", "abc"),
        ("edge", r"Microsoft\Edge", "abc"),
        ("chromium", "Chromium", "abc"),
        ("firefox", "Mozilla", "amd@example.org"),
    ] {
        let home = Folder::new();
        let key = home.path().join(format!(
            r"HKEY_CURRENT_USER\SOFTWARE\{vendor}\NativeMessagingHosts\app.allmedia.host"
        ));
        let options = ["--browser", browser, "--id", id];
        // Twice: an update writes it again.
        for _ in 0..2 {
            let output = run("install", home.path(), &options);
            assert!(output.status.success(), "{output:?}");
        }
        let output = run("installed", home.path(), &options[..2]);
        assert_eq!(output.stdout, format!("{id}\n").as_bytes());
        let place = fs::read_to_string(&key).unwrap();
        assert!(Path::new(&place).starts_with(home.path().join(r"AppData\Local")));
        let manifest: Value = serde_json::from_slice(&fs::read(&place).unwrap()).unwrap();
        assert_eq!(manifest["name"], "app.allmedia.host");
        let path = manifest["path"].as_str().unwrap();
        assert!(!path.starts_with(r"\\?\"), "{path}");
        assert_eq!(
            Path::new(path).canonicalize().unwrap(),
            Path::new(HOST).canonicalize().unwrap()
        );

        // The second time there is nothing to do.
        for _ in 0..2 {
            let output = run("uninstall", home.path(), &options);
            assert!(output.status.success(), "{output:?}");
            assert!(!key.exists() && !Path::new(&place).exists());
        }

        // The key of somebody else stays, and the error names it.
        let other = r"C:\Other\host.json";
        fs::write(&key, other).unwrap();
        for command in ["install", "uninstall"] {
            let output = run(command, home.path(), &options);
            assert_eq!(output.status.code(), Some(3), "{output:?}");
            assert_eq!(output.stdout, format!("{other}\n").as_bytes());
            let text = String::from_utf8(output.stderr).unwrap();
            assert!(text.contains(vendor) && text.contains(other), "{text}");
            assert_eq!(fs::read_to_string(&key).unwrap(), other);
        }
        assert_eq!(
            fs::read_dir(home.path().join(r"AppData\Local"))
                .unwrap()
                .count(),
            0
        );
    }
}
