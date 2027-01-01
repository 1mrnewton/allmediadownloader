//! What differs on Windows. A manifest can be anywhere there: the browser
//! finds it by a key of the registry, whose default value is its path.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    command::Problem,
    manifest::{self, Browser, Found, NAME},
};

/// What is needed of the registry. A key has its whole name, which begins
/// with `HKEY_CURRENT_USER\`.
pub(crate) trait Registry {
    /// The default value of `key`, if it has one.
    fn get(&self, key: &str) -> io::Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> io::Result<()>;
    fn remove(&self, key: &str) -> io::Result<()>;
}

/// The registry of the user who runs this program.
#[cfg(windows)]
pub(crate) struct User;

#[cfg(windows)]
impl User {
    /// `key` as the system wants it, which has the user's part open already.
    fn within(key: &str) -> &str {
        key.strip_prefix(r"HKEY_CURRENT_USER\").unwrap_or(key)
    }
}

#[cfg(windows)]
impl Registry for User {
    fn get(&self, key: &str) -> io::Result<Option<String>> {
        // ERROR_FILE_NOT_FOUND, for the key as well as for the value.
        const NOT_FOUND: u32 = 0x8007_0002;
        let key = windows_registry::CURRENT_USER.open(Self::within(key));
        match key.and_then(|key| key.get_string("")) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.code().0.cast_unsigned() == NOT_FOUND => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn set(&self, key: &str, value: &str) -> io::Result<()> {
        let key = windows_registry::CURRENT_USER.create(Self::within(key))?;
        Ok(key.set_string("", value)?)
    }

    fn remove(&self, key: &str) -> io::Result<()> {
        Ok(windows_registry::CURRENT_USER.remove_tree(Self::within(key))?)
    }
}

/// A folder in place of the registry, for `--root` and so for the tests. A
/// key is a file in it, and what the file says is the default value.
pub(crate) struct Folder(pub(crate) PathBuf);

impl Folder {
    fn file(&self, key: &str) -> PathBuf {
        self.0.join(key.split('\\').collect::<PathBuf>())
    }
}

impl Registry for Folder {
    fn get(&self, key: &str) -> io::Result<Option<String>> {
        match fs::read_to_string(self.file(key)) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn set(&self, key: &str, value: &str) -> io::Result<()> {
        let file = self.file(key);
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(file, value)
    }

    fn remove(&self, key: &str) -> io::Result<()> {
        fs::remove_file(self.file(key))
    }
}

/// How many folders of a [`place`] are ours.
const OUR_FOLDERS: usize = 3;

/// Where the manifest for `browser` belongs. `local` is the user's local app
/// data and not the one that follows them to other computers, where this
/// program may be in another folder. Every browser has a file of its own,
/// because they don't agree on what is in it.
pub(crate) fn place(local: &Path, browser: Browser) -> PathBuf {
    let browser = match browser {
        Browser::Chrome => "Chrome",
        Browser::Edge => "Edge",
        Browser::Chromium => "Chromium",
        Browser::Firefox => "Firefox",
    };
    let folders: [&str; OUR_FOLDERS] = ["AllMediaDownloader", "NativeMessagingHosts", browser];
    local
        .join(folders.iter().collect::<PathBuf>())
        .join(format!("{NAME}.json"))
}

/// Writes the manifest `text` to `place`, which must be an absolute path, and
/// `place` to `key`. The text for stdout, or what went wrong. A key that leads
/// to another file is somebody else's and stays.
pub(crate) fn install(
    registry: &dyn Registry,
    key: &str,
    place: &Path,
    text: &str,
) -> Result<String, Problem> {
    let shown = place.display();
    let value = place
        .to_str()
        .ok_or_else(|| format!("{shown} is not valid Unicode"))?;
    let before = get(registry, key)?;
    if let Some(other) = before.as_deref().filter(|other| !is_same(other, value)) {
        return Err(not_ours(key, other));
    }
    if !manifest::install(place, text).map_err(|e| format!("couldn't write {shown}: {e}"))? {
        return Err(Problem::not_ours(place));
    }
    registry.set(key, value).map_err(|e| {
        if before.is_none() {
            // Nothing leads to it.
            let _ = remove(place);
        }
        format!("couldn't write {key}: {e}")
    })?;
    Ok(format!("Wrote {shown}\nWrote {key}\n"))
}

/// The id of the extension that `key` lets in by way of our manifest.
pub(crate) fn installed(
    registry: &dyn Registry,
    place: &Path,
    browser: Browser,
) -> Result<Option<String>, Problem> {
    let value = get(registry, &browser.registry_key())?;
    let leads_here = value
        .zip(place.to_str())
        .is_some_and(|(value, own)| is_same(&value, own));
    if !leads_here {
        return Ok(None);
    }
    let id = manifest::installed(place, browser);
    Ok(id.map_err(|e| format!("couldn't read {}: {e}", place.display()))?)
}

/// Takes back what [`install`] has done, and nothing else.
pub(crate) fn uninstall(
    registry: &dyn Registry,
    key: &str,
    place: &Path,
) -> Result<String, Problem> {
    let shown = place.display();
    let value = get(registry, key)?;
    // The file goes also when the key leads to another one by now.
    let mut done = match remove(place) {
        Ok(Found::Removed) => format!("Removed {shown}\n"),
        Ok(Found::Nothing) => String::new(),
        Ok(Found::Other) => return Err(Problem::not_ours(place)),
        Err(e) => return Err(format!("couldn't remove {shown}: {e}").into()),
    };
    match value {
        Some(value) if place.to_str().is_some_and(|own| is_same(&value, own)) => {
            registry
                .remove(key)
                .map_err(|e| format!("couldn't remove {key}: {e}"))?;
            done += &format!("Removed {key}\n");
        }
        Some(other) => return Err(not_ours(key, &other)),
        None if done.is_empty() => done = format!("There is no {key}\n"),
        None => {}
    }
    Ok(done)
}

/// Where `key` leads. An empty value leads nowhere and is nobody's, so it is
/// the same as none.
fn get(registry: &dyn Registry, key: &str) -> Result<Option<String>, String> {
    let value = registry
        .get(key)
        .map_err(|e| format!("couldn't read {key}: {e}"))?;
    Ok(value.filter(|value| !value.is_empty()))
}

fn not_ours(key: &str, value: &str) -> Problem {
    Problem::taken(
        format!("{key} leads to {value}, which is not of this program; left as it is"),
        value,
    )
}

/// The manifest, and those of our folders that have nothing else in them.
fn remove(place: &Path) -> io::Result<Found> {
    let found = manifest::uninstall(place)?;
    if found == Found::Removed {
        let folders = place.ancestors().skip(1).take(OUR_FOLDERS);
        for folder in folders {
            if fs::remove_dir(folder).is_err() {
                break;
            }
        }
    }
    Ok(found)
}

/// Whether both are the same path. The environment may write it with other
/// capitals today than yesterday.
fn is_same(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

/// `path` as every program understands it. Rust's own functions, such as
/// `canonicalize`, give paths that begin with `\\?\`, and a browser may hand
/// the path in a manifest to the command line. A path that is too long for
/// others stays as it is.
pub(crate) fn plain(path: &str) -> String {
    const LONGEST: usize = 259;
    let plain = match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => match path.strip_prefix(r"\\?\") {
            Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
            _ => return path.to_owned(),
        },
    };
    if plain.encode_utf16().count() > LONGEST {
        return path.to_owned();
    }
    plain
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        env, process,
        sync::atomic::{AtomicU32, Ordering},
    };

    use super::*;

    const ALL: [Browser; 4] = [
        Browser::Chrome,
        Browser::Edge,
        Browser::Chromium,
        Browser::Firefox,
    ];

    /// A user's own places, which are gone when the test ends.
    struct Home {
        path: PathBuf,
        registry: Folder,
    }

    impl Home {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("amd-host-registry-{}-{number}", process::id());
            let path = env::temp_dir().join(name);
            fs::create_dir_all(path.join("local")).unwrap();
            let registry = Folder(path.join("registry"));
            Self { path, registry }
        }

        fn local(&self) -> PathBuf {
            self.path.join("local")
        }

        fn place(&self, browser: Browser) -> PathBuf {
            place(&self.local(), browser)
        }

        fn install(&self, browser: Browser) -> Result<String, Problem> {
            let text = manifest::text(browser, "abc", Path::new("/opt/amd/host")).unwrap();
            let (key, place) = (browser.registry_key(), self.place(browser));
            install(&self.registry, &key, &place, &text)
        }

        fn uninstall(&self, browser: Browser) -> Result<String, Problem> {
            let (key, place) = (browser.registry_key(), self.place(browser));
            uninstall(&self.registry, &key, &place)
        }

        fn installed(&self, browser: Browser) -> Option<String> {
            installed(&self.registry, &self.place(browser), browser).unwrap()
        }

        fn value(&self, browser: Browser) -> Option<String> {
            self.registry.get(&browser.registry_key()).unwrap()
        }

        /// What is left in the user's data.
        fn left(&self) -> usize {
            fs::read_dir(self.local()).unwrap().count()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn each_browser_finds_its_manifest_until_it_is_removed() {
        let home = Home::new();
        for browser in ALL {
            assert_eq!(home.installed(browser), None);
            // Twice: an update writes it again.
            for _ in 0..2 {
                let said = home.install(browser).unwrap();
                assert!(said.contains(&browser.registry_key()), "{said}");
            }
        }
        for browser in ALL {
            let value = home.value(browser).unwrap();
            assert_eq!(Path::new(&value), home.place(browser));
            let text: serde_json::Value =
                serde_json::from_slice(&fs::read(&value).unwrap()).unwrap();
            assert_eq!(text["name"], NAME);
            let firefox = browser == Browser::Firefox;
            assert_eq!(text.get("allowed_extensions").is_some(), firefox);
            assert_eq!(home.installed(browser).as_deref(), Some("abc"));

            let said = home.uninstall(browser).unwrap();
            assert!(said.starts_with("Removed "), "{said}");
            assert_eq!(home.value(browser), None);
            assert!(!home.place(browser).exists());
            // The second time there is nothing to do.
            let said = home.uninstall(browser).unwrap();
            assert!(said.starts_with("There is no "), "{said}");
        }
        assert_eq!(home.left(), 0);
    }

    #[test]
    fn a_key_that_leads_elsewhere_is_kept_and_named() {
        let home = Home::new();
        let other = r"C:\Program Files\Other\app.allmedia.host.json";
        let key = Browser::Chrome.registry_key();
        home.registry.set(&key, other).unwrap();
        for result in [
            home.install(Browser::Chrome),
            home.uninstall(Browser::Chrome),
        ] {
            let Problem { text, taken_by } = result.unwrap_err();
            assert!(text.contains(&key) && text.contains(other), "{text}");
            assert_eq!(taken_by.as_deref(), Some(other));
            assert_eq!(home.value(Browser::Chrome).as_deref(), Some(other));
        }
        assert_eq!(home.left(), 0);

        // Somebody took the place after us: our file goes, the key stays.
        home.install(Browser::Edge).unwrap();
        let key = Browser::Edge.registry_key();
        home.registry.set(&key, other).unwrap();
        assert_eq!(home.installed(Browser::Edge), None);
        home.uninstall(Browser::Edge).unwrap_err();
        assert_eq!(home.value(Browser::Edge).as_deref(), Some(other));
        assert_eq!(home.left(), 0);
    }

    #[test]
    fn a_key_with_an_empty_value_is_nobodys() {
        let home = Home::new();
        let key = Browser::Chrome.registry_key();
        home.registry.set(&key, "").unwrap();
        let said = home.uninstall(Browser::Chrome).unwrap();
        assert!(said.starts_with("There is no "), "{said}");

        home.install(Browser::Chrome).unwrap();
        let value = home.value(Browser::Chrome).unwrap();
        assert_eq!(Path::new(&value), home.place(Browser::Chrome));
        home.uninstall(Browser::Chrome).unwrap();
        assert_eq!(home.value(Browser::Chrome), None);
        assert_eq!(home.left(), 0);
    }

    #[test]
    fn a_file_that_is_not_ours_is_kept_with_its_key() {
        let home = Home::new();
        home.install(Browser::Chrome).unwrap();
        let place = home.place(Browser::Chrome);
        let text = r#"{"name":"com.example.other"}"#;
        fs::write(&place, text).unwrap();
        for result in [
            home.install(Browser::Chrome),
            home.uninstall(Browser::Chrome),
        ] {
            let taken_by = result.unwrap_err().taken_by.unwrap();
            assert_eq!(Path::new(&taken_by), place);
            assert_eq!(fs::read_to_string(&place).unwrap(), text);
        }
        assert!(home.value(Browser::Chrome).is_some());
    }

    #[test]
    fn what_is_left_of_an_installation_is_removed() {
        let home = Home::new();
        // The key alone, written with other capitals.
        home.install(Browser::Chrome).unwrap();
        let place = home.place(Browser::Chrome);
        fs::remove_file(&place).unwrap();
        let key = Browser::Chrome.registry_key();
        let capitals = place.to_str().unwrap().to_ascii_uppercase();
        home.registry.set(&key, &capitals).unwrap();
        home.uninstall(Browser::Chrome).unwrap();
        assert_eq!(home.value(Browser::Chrome), None);

        // The file alone, beside a file of somebody else.
        home.install(Browser::Edge).unwrap();
        home.registry.remove(&Browser::Edge.registry_key()).unwrap();
        let place = home.place(Browser::Edge);
        let other = place.with_file_name("notes.txt");
        fs::write(&other, "").unwrap();
        home.uninstall(Browser::Edge).unwrap();
        assert!(!place.exists() && other.exists());
    }

    #[test]
    fn a_registry_that_takes_nothing_leaves_no_file() {
        struct Closed(Cell<bool>);
        impl Registry for Closed {
            fn get(&self, _: &str) -> io::Result<Option<String>> {
                match self.0.get() {
                    true => Ok(None),
                    false => Err(io::ErrorKind::InvalidData.into()),
                }
            }
            fn set(&self, _: &str, _: &str) -> io::Result<()> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
            fn remove(&self, _: &str) -> io::Result<()> {
                unreachable!()
            }
        }
        let home = Home::new();
        let place = home.place(Browser::Chrome);
        let text = manifest::text(Browser::Chrome, "abc", Path::new("/amd/host")).unwrap();
        for can_read in [true, false] {
            let registry = Closed(Cell::new(can_read));
            let problem = install(&registry, "KEY", &place, &text).unwrap_err();
            assert!(problem.text.contains("KEY"), "{problem:?}");
            assert!(problem.taken_by.is_none());
        }
        assert_eq!(home.left(), 0);
    }

    #[test]
    fn a_path_is_written_as_every_program_reads_it() {
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        for (path, plain) in [
            (r"C:\amd\host.exe", r"C:\amd\host.exe"),
            (r"\\?\C:\amd\host.exe", r"C:\amd\host.exe"),
            (r"\\?\UNC\nas\apps\host.exe", r"\\nas\apps\host.exe"),
            (r"\\nas\apps\host.exe", r"\\nas\apps\host.exe"),
            // A disk without a letter has no other name.
            (r"\\?\Volume{1}\host.exe", r"\\?\Volume{1}\host.exe"),
            (&long, &long),
        ] {
            assert_eq!(super::plain(path), plain);
        }
    }
}
