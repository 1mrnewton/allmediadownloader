//! A database whose files can't be closed to others is still opened, and the
//! log says so once.
//!
//! In a file of its own: it listens to the log, which is for a whole process.
//! Only on macOS, which has a way to make a file refuse new rights without
//! being another user.

#![cfg(target_os = "macos")]
#![allow(clippy::unwrap_used)]

use std::{
    fmt::{Debug, Write as _},
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

use allmedia_store::{JobRecord, Store};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span,
};

/// Keeps every line of the log.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, "{field}={value:?} ");
    }
}

impl Subscriber for Lines {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn event(&self, event: &Event<'_>) {
        let mut line = Line(format!("{} ", event.metadata().level()));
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

/// A file that takes no new rights, until this is dropped.
struct Stubborn(PathBuf);

impl Stubborn {
    fn new(path: PathBuf) -> Self {
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        flag(&path, "uchg");
        Self(path)
    }
}

impl Drop for Stubborn {
    fn drop(&mut self) {
        flag(&self.0, "nouchg");
    }
}

fn flag(path: &Path, flag: &str) {
    let mut chflags = Command::new("/usr/bin/chflags");
    assert!(chflags.arg(flag).arg(path).status().unwrap().success());
}

#[tokio::test]
async fn files_that_cannot_be_closed_are_a_line_in_the_log() {
    let lines = Lines::default();
    tracing::subscriber::set_global_default(lines.clone()).unwrap();
    let said = || {
        let lines = lines.0.lock().unwrap();
        let ours = lines.iter().filter(|line| line.contains("other users"));
        ours.cloned().collect::<Vec<_>>()
    };

    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("store-no-rights-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("amd.sqlite3");
    let store = Store::open(&path).unwrap();
    let job = JobRecord::new("https://a.test/f?token=1", "/dl");
    store.insert_job(job.clone()).await.unwrap();
    store.close().await;
    assert_eq!(said(), Vec::<String>::new());

    // What a crash can leave. SQLite looks at an empty one and goes on.
    let journal = Stubborn::new(dir.join("amd.sqlite3-journal"));
    // And the database is one of an older version of the app.
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(store.list_jobs().await.unwrap(), [job]);
    let said = said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("WARN ") && said[0].contains("amd.sqlite3"));
    // The others are closed all the same.
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&path), mode(&journal.0)), (0o600, 0o644));
    store.close().await;
    drop(journal);
    fs::remove_dir_all(&dir).unwrap();
}
