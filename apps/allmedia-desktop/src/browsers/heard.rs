//! The browsers that the extension was heard from, for the settings to say
//! which of them are connected (§5.13).
//!
//! Each has the version of the extension in it, if that is known, and the time
//! it was last heard. They are kept in memory, and in a small file in the data folder that
//! only its user can read, so that a browser is still known after a restart.
//! One line is one browser:
//!
//! ```text
//! edge 0.1.0 1798618800
//! firefox - 1798618800
//! ```
//!
//! What can't be read of the file counts as not there: the next message of the
//! extension brings it back.
//!
//! Only a message says that a browser is connected. That the native host has a
//! manifest there says nothing: the extension may never have been loaded.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use allmedia_ipc::{Browser, Extension};
use tokio::sync::watch;
use tracing::warn;

const FILE: &str = "browsers";
/// In the place of the version, where the extension does not say it.
const NO_VERSION: &str = "-";
/// Far more than the lines of all browsers have.
const MAX_FILE: u64 = 4096;
/// For how long after its last message a browser counts as connected. The
/// extension sends one with each start of the browser.
const FRESH: Duration = Duration::from_secs(30 * 24 * 60 * 60);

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
        let browser = self.from.browser().name();
        let version = self.from.version().unwrap_or(NO_VERSION);
        format!("{browser} {version} {}\n", seconds(self.at))
    }

    fn read(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let browser = Browser::named(words.next()?)?;
        let from = match words.next()? {
            NO_VERSION => Extension::without_version(browser),
            version => Extension::new(browser, version)?,
        };
        let at = after_epoch(words.next()?.parse().ok()?)?;
        words.next().is_none().then_some(Self { from, at })
    }
}

/// What is known of a browser's extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// It was never heard.
    NotSetUp,
    Connected,
    /// It was heard then, and not for a long time since.
    Silent(SystemTime),
}

/// All that were heard. A copy of it knows the same ones.
#[derive(Debug, Clone)]
pub(crate) struct Browsers(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    known: Mutex<Vec<Heard>>,
    /// Held while it is written.
    file: Mutex<PathBuf>,
    /// Told of each change.
    news: watch::Sender<()>,
}

impl Browsers {
    /// Those that were heard with this data folder before.
    pub(crate) fn of(data: &Path) -> Self {
        let path = data.join(FILE);
        let known = Mutex::new(read(&path).unwrap_or_default());
        let file = Mutex::new(path);
        let (news, _) = watch::channel(());
        Self(Arc::new(Shared { known, file, news }))
    }

    /// Changes whenever a browser was heard or forgotten.
    pub(crate) fn news(&self) -> watch::Receiver<()> {
        self.0.news.subscribe()
    }

    /// Each browser that was ever heard, at most once, in a fixed order.
    pub(crate) fn known(&self) -> Vec<Heard> {
        let known = locked(&self.0.known);
        let of = |browser| known.iter().find(move |one| one.from.browser() == browser);
        let known = Browser::ALL.into_iter().filter_map(of);
        known.cloned().collect()
    }

    /// Whether this browser is connected, at the time `now`.
    pub(crate) fn standing(&self, browser: Browser, now: SystemTime) -> Standing {
        let known = self.known().into_iter();
        let mut of = known.filter(|one| one.from.browser() == browser);
        let Some(Heard { at, .. }) = of.next() else {
            return Standing::NotSetUp;
        };
        // The clock may have been set back since.
        let between = now.duration_since(at).unwrap_or_else(|e| e.duration());
        if between <= FRESH {
            Standing::Connected
        } else {
            Standing::Silent(at)
        }
    }

    /// The extension has just been heard. [`Browsers::save`] writes it down.
    pub(crate) fn heard(&self, from: Extension) {
        let now = after_epoch(seconds(SystemTime::now()));
        let at = now.unwrap_or(UNIX_EPOCH);
        {
            let mut known = locked(&self.0.known);
            known.retain(|one| one.from.browser() != from.browser());
            known.push(Heard { from, at });
        }
        self.0.news.send_replace(());
    }

    /// The user has disconnected this browser. It is known again as soon as
    /// it is heard. [`Browsers::save`] writes it down.
    pub(crate) fn forget(&self, browser: Browser) {
        locked(&self.0.known).retain(|one| one.from.browser() != browser);
        self.0.news.send_replace(());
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
            .map(|one| (one.from.browser(), one.from.version().unwrap().to_owned()))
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

    /// As it is for Firefox.
    #[test]
    fn a_browser_is_known_without_a_version_too() {
        let folders = Folders::new("browsers-no-version");
        let browsers = Browsers::of(&folders.0.data);
        let firefox = Extension::without_version(Browser::Firefox);
        for from in [extension(Browser::Firefox, "0.1.0"), firefox.clone()] {
            browsers.heard(from);
        }
        browsers.save();
        let later = Browsers::of(&folders.0.data);
        assert_eq!(later.known(), browsers.known());
        assert_eq!(later.known()[0].from, firefox);
        let standing = later.standing(Browser::Firefox, SystemTime::now());
        assert_eq!(standing, Standing::Connected);
    }

    #[test]
    fn a_browser_is_connected_for_thirty_days_after_its_last_message() {
        let folders = Folders::new("browsers-days");
        let path = folders.0.data.join(FILE);
        fs::write(&path, "chrome 0.1.0 1798618800\n").unwrap();
        let browsers = Browsers::of(&folders.0.data);
        let at = after_epoch(1_798_618_800).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let second = Duration::from_secs(1);
        let last = Standing::Silent(at);
        for (now, standing) in [
            (at, Standing::Connected),
            (at + 30 * day, Standing::Connected),
            (at + 30 * day + second, last),
            (at + 400 * day, last),
            // The clock was set back, a little or by a lot.
            (at - day, Standing::Connected),
            (UNIX_EPOCH, last),
        ] {
            assert_eq!(browsers.standing(Browser::Chrome, now), standing);
            assert_eq!(browsers.standing(Browser::Edge, now), Standing::NotSetUp);
        }
    }

    #[test]
    fn who_waits_for_news_hears_of_each_change() {
        let folders = Folders::new("browsers-news");
        let browsers = Browsers::of(&folders.0.data);
        let mut news = browsers.news();
        assert!(!news.has_changed().unwrap());
        browsers.heard(extension(Browser::Edge, "1"));
        assert!(news.has_changed().unwrap());
        news.mark_unchanged();
        browsers.clone().forget(Browser::Edge);
        assert!(news.has_changed().unwrap());
        browsers.save();
        assert_eq!(Browsers::of(&folders.0.data).known(), []);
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
            "edge -",
            "mosaic - 1798618800",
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
