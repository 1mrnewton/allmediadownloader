//! ffmpeg, for the tests that need streams from real encoders.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// Where `ffmpeg` or `ffprobe` is: what `FFMPEG` or `FFPROBE` says, then
/// `/opt/homebrew/bin`, then the `PATH`.
pub(crate) fn program(name: &str) -> PathBuf {
    if let Some(set) = std::env::var_os(name.to_uppercase()) {
        return PathBuf::from(set);
    }
    let brewed = Path::new("/opt/homebrew/bin").join(name);
    if brewed.exists() {
        brewed
    } else {
        PathBuf::from(name)
    }
}

/// Runs ffmpeg on test sources to make a file.
pub(crate) fn made(arguments: &str, to: &Path) {
    let output = Command::new(program("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-y"])
        .args(arguments.split_whitespace())
        .arg(to)
        .output()
        .expect("run ffmpeg");
    assert!(
        output.status.success(),
        "{arguments}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
