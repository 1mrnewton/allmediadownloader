//! Installing the log for the process. One test, because that works once.

use std::{env, fs, process};

use allmedia_log::{Config, InitError, init};

#[test]
fn the_log_is_installed_once() {
    let folder = env::temp_dir().join(format!("allmedia-log-init-{}", process::id()));
    fs::create_dir_all(&folder).unwrap();

    // Below a regular file nothing can be made. That installs nothing, so
    // the next call still can.
    let blocker = folder.join("file");
    fs::write(&blocker, "").unwrap();
    let error = init(Config::new(blocker.join("app.log"))).unwrap_err();
    assert!(matches!(error, InitError::File { .. }), "{error}");
    assert!(error.to_string().contains("app.log"), "{error}");

    let file = folder.join("app.log");
    let log = init(Config::new(&file)).unwrap();
    assert_eq!(log.path(), file);
    tracing::warn!(target: "allmedia_test", "heard");

    let error = init(Config::new(folder.join("second.log"))).unwrap_err();
    assert!(matches!(error, InitError::AlreadyInstalled), "{error}");
    tracing::warn!(target: "allmedia_test", "still heard");

    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("WARN  allmedia_test heard\n"), "{text}");
    assert!(text.contains("WARN  allmedia_test still heard\n"), "{text}");
    fs::remove_dir_all(&folder).unwrap();
}
