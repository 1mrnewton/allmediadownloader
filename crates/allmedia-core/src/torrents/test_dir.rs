//! A folder for a test.

#![allow(clippy::unwrap_used)]

use std::{
    fs,
    ops::Deref,
    path::{Path, PathBuf},
};

/// Deleted when it goes out of scope, also if the test fails.
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    /// Beside the program of the tests, in the folder of the build.
    pub(crate) fn new(name: &str) -> Self {
        let name = format!("core-{name}-{}", std::process::id());
        let dir = std::env::current_exe().unwrap().with_file_name(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
