//! The browsers that the extension was heard from, for the settings to say
//! which of them are connected (§5.13).
//!
//! Each has the version of the extension in it and the time it was last
//! heard. They are kept in memory, and in a small file in the data folder that
//! only its user can read, so that a browser is still known after a restart.
//! One line is one browser:
//!
//! ```text
//! edge 0.1.0 1798618800
//! ```
//!
//! What can't be read of the file counts as not there: the next message of the
//! extension brings it back.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_ipc::{Browser, Extension};
use tracing::warn;

const FILE: &str = "browsers";
/// Far more than the lines of all browsers have.
const MAX_FILE: u64 = 4096;

/// A browser with the extension in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Heard {
    /// The browser, and the version of the extension.
    pub(crate) from: Extension,
    /// When it was last heard, to the second.
    pub(crate) at: SystemTime,
}

impl Heard {
    fn line(&self) -> String {
        let (browser, version) = (self.from.browser().name(), self.from.version());
        format!("{browser} {version} {}\n", seconds(self.at))
    }

    fn read(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let browser = Browser::named(words.next()?)?;
        let from = Extension::new(browser, words.next()?)?;
        let at = after_epoch(words.next()?.parse().ok()?)?;
        words.next().is_none().then_some(Self { from, at })
    }
}

/// All that were heard. A copy of it knows the same ones.
#[derive(Debug, Clone)]
pub(crate) struct Browsers(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    known: Mutex<Vec<Heard>>,
    /// Held while it is written.
    file: Mutex<PathBuf>,
}

impl Browsers {
    /// Those that were heard with this data folder before.
    pub(crate) fn of(data: &Path) -> Self {
        let path = data.join(FILE);
        let known = Mutex::new(read(&path).unwrap_or_default());
        let file = Mutex::new(path);
        Self(Arc::new(Shared { known, file }))
    }

    /// Each browser that was ever heard, at most once, in a fixed order.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the settings window"))]
    pub(crate) fn known(&self) -> Vec<Heard> {
        let known = locked(&self.0.known);
        let of = |browser| known.iter().find(move |one| one.from.browser() == browser);
        let known = Browser::ALL.into_iter().filter_map(of);
        known.cloned().collect()
    }

    /// The extension has just been heard. [`Browsers::save`] writes it down.
    pub(crate) fn heard(&self, from: Extension) {
        let now = after_epoch(seconds(SystemTime::now()));
        let at = now.unwrap_or(UNIX_EPOCH);
        let mut known = locked(&self.0.known);
        known.retain(|one| one.from.browser() != from.browser());
        known.push(Heard { from, at });
    }

    /// Writes down what is known by now. Blocks for as long as the disk does.
    /// Without the file the app only forgets with its end what it has heard.
    pub(crate) fn save(&self) {
        let file = locked(&self.0.file);
        let lines: String = locked(&self.0.known).iter().map(Heard::line).collect();
        if let Err(error) = write(&file, &lines) {
            warn!(%error, "couldn't write down which browsers were heard");
        }
    }
}

fn read(path: &Path) -> io::Result<Vec<Heard>> {
    let mut lines = Vec::new();
    fs::File::open(path)?
        .take(MAX_FILE)
        .read_to_end(&mut lines)?;
    let lines = String::from_utf8_lossy(&lines);
    Ok(lines.lines().filter_map(Heard::read).collect())
}

/// Whole or not at all, and for the user alone.
fn write(path: &Path, lines: &str) -> io::Result<()> {
    let new = path.with_extension("new");
    // One that a crash left behind.
    let _ = fs::remove_file(&new);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&new)?.write_all(lines.as_bytes())?;
    fs::rename(&new, path)
}

fn seconds(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

fn after_epoch(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folders;

    fn extension(browser: Browser, version: &str) -> Extension {
        Extension::new(browser, version).unwrap()
    }

    fn versions(browsers: &Browsers) -> Vec<(Browser, String)> {
        let known = browsers.known().into_iter();
        known
            .map(|one| (one.from.browser(), one.from.version().to_owned()))
            .collect()
    }

    #[test]
    fn a_browser_is_known_once_with_its_newest_version() {
        let folders = Folders::new("browsers");
        let browsers = Browsers::of(&folders.0.data);
        assert_eq!(browsers.known(), []);
        for (browser, version) in [
            (Browser::Firefox, "0.1.0"),
            (Browser::Edge, "0.1.0"),
            (Browser::Firefox, "0.2.0"),
        ] {
            browsers.heard(extension(browser, version));
            browsers.save();
        }
        let expected = [
            (Browser::Edge, "0.1.0".to_owned()),
            (Browser::Firefox, "0.2.0".to_owned()),
        ];
        assert_eq!(versions(&browsers), expected);
        let later = Browsers::of(&folders.0.data);
        assert_eq!(later.known(), browsers.known());
    }

    #[test]
    fn a_file_that_is_damaged_costs_only_what_is_damaged() {
        let folders = Folders::new("browsers-bad");
        let path = folders.0.data.join(FILE);
        let good = "chrome 0.1.0 1798618800\n";
        let bad = [
            "mosaic 1 1798618800",
            "edge 1.0-beta 1798618800",
            "edge 1.0 soon",
            "edge 1.0 -1",
            "edge 1.0 18446744073709551616",
            "edge 1.0 1798618800 more",
            "edge 1.0",
            "",
            "\0\u{fffd}",
        ];
        fs::write(&path, format!("{}\n{good}", bad.join("\n"))).unwrap();
        let known = Browsers::of(&folders.0.data).known();
        assert_eq!(known.iter().map(Heard::line).collect::<String>(), good);
        for all_bad in [&b"\xff\xfe"[..], &[b'a'; 100_000]] {
            fs::write(&path, all_bad).unwrap();
            assert_eq!(Browsers::of(&folders.0.data).known(), []);
        }
    }

    #[test]
    fn a_folder_that_takes_no_file_costs_nothing_until_the_end() {
        let folders = Folders::new("browsers-none");
        let nowhere = folders.0.data.join("gone");
        let browsers = Browsers::of(&nowhere);
        browsers.heard(extension(Browser::Chrome, "1"));
        browsers.save();
        assert_eq!(versions(&browsers), [(Browser::Chrome, "1".to_owned())]);
        assert!(!nowhere.exists());
    }
}
