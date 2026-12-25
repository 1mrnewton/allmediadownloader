//! Every job through every backend.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    thread,
};

use allmedia_media_ffmpeg::{Discovery, Status};
use allmedia_media_parity::{jobs, suite};

/// A folder of this test's own, under the build's temporary folder.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("allmedia-media-parity")
            .join(name);
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("clear the folder");
        }
        fs::create_dir_all(&folder).expect("make the folder");
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("the files are in {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
            let _ = self.0.parent().map(fs::remove_dir);
        }
    }
}

#[test]
fn both_backends_make_the_same_of_the_same_inputs() {
    let folder = Folder::new("parity");
    let parity = suite::run(Discovery::new().run(), &jobs::all(), &folder.0).expect("prepared");
    println!("{parity}");
    let problems = parity.problems();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}
