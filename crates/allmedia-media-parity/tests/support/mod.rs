//! Shared by the integration tests: a folder to work in, and the ffmpeg to
//! work with.

#![allow(dead_code)] // each test file uses its own part

use std::{env, ffi::OsString, fs, path::PathBuf, thread};

use allmedia_media_ffmpeg::{Discovery, FfmpegBackend};

/// When this is set in the environment, the tests take it that this machine
/// has no ffmpeg.
pub(crate) const WITHOUT: &str = "ALLMEDIA_PARITY_WITHOUT_FFMPEG";

/// The ffmpeg of this machine, unless it is to be left alone.
pub(crate) fn ffmpeg() -> FfmpegBackend {
    if env::var_os(WITHOUT).is_some() {
        no_ffmpeg()
    } else {
        Discovery::new().run()
    }
}

/// What the backend is on a machine without one: an empty `PATH`, and none of
/// the folders that are looked in besides.
pub(crate) fn no_ffmpeg() -> FfmpegBackend {
    Discovery::new()
        .with_search_path(Some(OsString::new()))
        .with_folders(vec![])
        .run()
}

/// A folder of one test's own, under the build's temporary folder. It goes
/// when the test is over, and stays to be looked at when the test failed. The
/// next run clears what is left of the last one.
pub(crate) struct Folder(pub(crate) PathBuf);

impl Folder {
    pub(crate) fn new(name: &str) -> Self {
        let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("allmedia-media-parity-{name}"));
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
            fs::remove_dir_all(&self.0).expect("clean up");
        }
    }
}
