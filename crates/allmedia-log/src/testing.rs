//! What the tests of this crate share.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
};

/// A folder of its own for one test, deleted at the end.
pub(crate) struct Folder(PathBuf);

impl Folder {
    pub(crate) fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("allmedia-log-{}-{name}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    /// The log file of the test. Its folder is not there yet.
    pub(crate) fn log(&self) -> PathBuf {
        self.0.join("logs").join("test.log")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
