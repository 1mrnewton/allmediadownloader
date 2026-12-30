//! Where the CLI keeps its data, by the same rules as the desktop app
//! (`apps/allmedia-desktop/src/paths.rs`), so both use one folder.

use std::{
    env,
    net::IpAddr,
    path::{Path, PathBuf},
};

#[cfg_attr(test, expect(dead_code, reason = "tests have a folder of their own"))]
const APP_DIR: &str = "AllMediaDownloader";

/// The folder for app state: `ALLMEDIA_DATA_DIR`, else the OS default.
#[cfg(not(test))]
pub(crate) fn data() -> PathBuf {
    var("ALLMEDIA_DATA_DIR").unwrap_or_else(|| data_dir(&home()).join(APP_DIR))
}

/// Unit tests get one in the build's output, whatever is set: some of the
/// code writes a file to see whether it can, and must not do that in the
/// folder of whoever runs the tests.
#[cfg(test)]
pub(crate) fn data() -> PathBuf {
    let exe = env::current_exe().expect("the path of the test");
    exe.with_file_name("amd-unit-test-data")
}

/// The folder in it for the records of unfinished downloads.
pub(crate) fn records() -> PathBuf {
    data().join("cli")
}

/// The download folder the user set with `ALLMEDIA_DOWNLOAD_DIR`, if any.
pub(crate) fn downloads() -> Option<PathBuf> {
    var("ALLMEDIA_DOWNLOAD_DIR")
}

/// The folder the user set with `ALLMEDIA_FFMPEG_DIR`, if any: the only one to
/// look for ffmpeg in.
pub(crate) fn ffmpeg() -> Option<Vec<PathBuf>> {
    let folder = var("ALLMEDIA_FFMPEG_DIR")?;
    Some(vec![std::path::absolute(&folder).unwrap_or(folder)])
}

/// The address the user set with `ALLMEDIA_TORRENT_IP`, if any: the only one at
/// which others can reach a torrent. One that can't be read is an error, as it
/// may have been set to keep a torrent off all others.
pub(crate) fn torrent_ip() -> Result<Option<IpAddr>, String> {
    let Some(set) = var("ALLMEDIA_TORRENT_IP") else {
        return Ok(None);
    };
    let ip = set.to_str().and_then(|text| text.trim().parse().ok());
    let wrong = || "ALLMEDIA_TORRENT_IP must be an IP address, such as 192.168.1.5";
    ip.map(Some).ok_or_else(|| wrong().to_owned())
}

fn var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg_attr(test, expect(dead_code, reason = "tests have a folder of their own"))]
fn home() -> PathBuf {
    let found = if cfg!(windows) {
        var("USERPROFILE")
    } else {
        var("HOME")
    };
    found.unwrap_or_else(|| PathBuf::from("."))
}

#[cfg_attr(test, expect(dead_code, reason = "tests have a folder of their own"))]
fn data_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        var("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"))
    } else {
        var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"))
    }
}
