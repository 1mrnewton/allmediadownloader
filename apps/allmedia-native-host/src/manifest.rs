//! The file by which a browser finds this program and knows which extensions
//! may start it. The README names the browsers' own pages about it.

use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

/// What the extension calls this program.
pub(crate) const NAME: &str = "app.allmedia.host";
/// What stands before the id of an extension in all browsers but Firefox.
const ORIGIN: &str = "chrome-extension://";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Browser {
    Chrome,
    Edge,
    Chromium,
    Firefox,
}

impl Browser {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "chrome" => Self::Chrome,
            "edge" => Self::Edge,
            "chromium" => Self::Chromium,
            "firefox" => Self::Firefox,
            _ => return None,
        })
    }

    /// Where the manifest of the user `home` belongs. On Windows that is up to
    /// `windows::place`.
    #[cfg(not(windows))]
    pub(crate) fn place(self, home: &Path) -> std::path::PathBuf {
        let folder = if cfg!(target_os = "macos") {
            match self {
                Self::Chrome => "Library/Application Support/Google/Chrome/NativeMessagingHosts",
                Self::Edge => "Library/Application Support/Microsoft Edge/NativeMessagingHosts",
                Self::Chromium => "Library/Application Support/Chromium/NativeMessagingHosts",
                Self::Firefox => "Library/Application Support/Mozilla/NativeMessagingHosts",
            }
        } else {
            match self {
                Self::Chrome => ".config/google-chrome/NativeMessagingHosts",
                Self::Edge => ".config/microsoft-edge/NativeMessagingHosts",
                Self::Chromium => ".config/chromium/NativeMessagingHosts",
                Self::Firefox => ".mozilla/native-messaging-hosts",
            }
        };
        home.join(folder).join(format!("{NAME}.json"))
    }

    /// The key of the Windows registry whose default value is the path of the
    /// manifest.
    #[cfg(any(windows, test))]
    pub(crate) fn registry_key(self) -> String {
        let vendor = match self {
            Self::Chrome => r"Google\Chrome",
            Self::Edge => r"Microsoft\Edge",
            Self::Chromium => "Chromium",
            Self::Firefox => "Mozilla",
        };
        format!(r"HKEY_CURRENT_USER\SOFTWARE\{vendor}\NativeMessagingHosts\{NAME}")
    }

    /// Whether `id` can be the id of an extension. A browser says nothing
    /// about a manifest it does not like, so a slip is better found here.
    pub(crate) fn takes(self, id: &str) -> bool {
        match self {
            // Like `extension@example.org`, or a GUID in braces.
            Self::Firefox => {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._@{}".contains(&b))
            }
            // A hash, written with the letters a to p.
            _ => !id.is_empty() && id.bytes().all(|b| matches!(b, b'a'..=b'p')),
        }
    }
}

#[derive(Serialize)]
struct Manifest<'a> {
    name: &'a str,
    description: &'a str,
    path: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed_origins: Option<[String; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed_extensions: Option<[&'a str; 1]>,
}

/// The manifest that lets the extension `id` start `host`, which must be an
/// absolute path.
pub(crate) fn text(browser: Browser, id: &str, host: &Path) -> io::Result<String> {
    let path = host
        .to_str()
        .ok_or_else(|| io::Error::other("the path of the host is not valid Unicode"))?;
    let firefox = browser == Browser::Firefox;
    let manifest = Manifest {
        name: NAME,
        description: "Hands links from the browser to All Media Downloader",
        path,
        kind: "stdio",
        allowed_origins: (!firefox).then(|| [format!("{ORIGIN}{id}/")]),
        allowed_extensions: firefox.then_some([id]),
    };
    Ok(serde_json::to_string_pretty(&manifest)? + "\n")
}

/// Whose file is at the place of a manifest.
#[derive(Debug, PartialEq, Eq)]
enum Owner {
    Nobody,
    Us,
    /// It names another host, or can't be read as a manifest.
    Other,
}

fn owner(place: &Path) -> io::Result<Owner> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }
    let text = match fs::read(place) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Owner::Nobody),
        Err(e) => return Err(e),
    };
    let named = serde_json::from_slice::<Named>(&text);
    Ok(match named.is_ok_and(|manifest| manifest.name == NAME) {
        true => Owner::Us,
        false => Owner::Other,
    })
}

/// The id of the extension that the manifest at `place` lets in. `None` if it
/// is not of this program, or lets in nobody that [`Browser::takes`].
pub(crate) fn installed(place: &Path, browser: Browser) -> io::Result<Option<String>> {
    if owner(place)? != Owner::Us {
        return Ok(None);
    }
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(place)?)?;
    let id = if browser == Browser::Firefox {
        manifest["allowed_extensions"][0].as_str()
    } else {
        let origin = manifest["allowed_origins"][0].as_str();
        origin.and_then(|it| it.strip_prefix(ORIGIN)?.strip_suffix('/'))
    };
    Ok(id.filter(|id| browser.takes(id)).map(str::to_owned))
}

/// Puts `text` at `place`, whole or not at all. `false` if a file that is not
/// of this program is there: that one is left alone.
pub(crate) fn install(place: &Path, text: &str) -> io::Result<bool> {
    if owner(place)? == Owner::Other {
        return Ok(false);
    }
    if let Some(folder) = place.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = place.with_extension(format!("{}.new", std::process::id()));
    fs::write(&new, text)
        .and_then(|()| fs::rename(&new, place))
        .inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })?;
    Ok(true)
}

/// What [`uninstall`] found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Found {
    Removed,
    Nothing,
    /// Not a manifest of this program. It was left alone.
    Other,
}

pub(crate) fn uninstall(place: &Path) -> io::Result<Found> {
    match owner(place)? {
        Owner::Nobody => Ok(Found::Nothing),
        Owner::Us => fs::remove_file(place).map(|()| Found::Removed),
        Owner::Other => Ok(Found::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_family_of_browsers_gets_its_own_list() {
        let host = Path::new("/opt/amd \"1\"/host");
        for browser in [Browser::Chrome, Browser::Edge, Browser::Chromium] {
            let text = text(browser, "abc", host).unwrap();
            let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(
                manifest,
                serde_json::json!({
                    "name": "app.allmedia.host",
                    "description": "Hands links from the browser to All Media Downloader",
                    "path": "/opt/amd \"1\"/host",
                    "type": "stdio",
                    "allowed_origins": ["chrome-extension://abc/"],
                })
            );
        }
        let text = text(Browser::Firefox, "amd@example.org", host).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            manifest["allowed_extensions"],
            serde_json::json!(["amd@example.org"])
        );
        assert!(manifest.get("allowed_origins").is_none());
    }

    #[test]
    fn an_id_is_of_the_kind_the_browser_gives() {
        for (browser, id, takes) in [
            (Browser::Chrome, "knldjmfmopnpolahpmmgbagdohdnhkik", true),
            (Browser::Edge, "abc", true),
            (Browser::Chrome, "", false),
            (Browser::Chrome, "*", false),
            (Browser::Chromium, "chrome-extension://abc/", false),
            (Browser::Chrome, "amd@example.org", false),
            (Browser::Firefox, "amd@example.org", true),
            (
                Browser::Firefox,
                "{daf44bf7-a45e-4450-979c-91cf07434c3d}",
                true,
            ),
            (Browser::Firefox, "", false),
            (Browser::Firefox, "a b", false),
        ] {
            assert_eq!(browser.takes(id), takes, "{browser:?} {id}");
        }
    }

    #[test]
    fn windows_has_a_key_for_each_browser() {
        for (browser, key) in [
            (
                Browser::Chrome,
                r"HKEY_CURRENT_USER\SOFTWARE\Google\Chrome\NativeMessagingHosts\app.allmedia.host",
            ),
            (
                Browser::Edge,
                r"HKEY_CURRENT_USER\SOFTWARE\Microsoft\Edge\NativeMessagingHosts\app.allmedia.host",
            ),
            (
                Browser::Chromium,
                r"HKEY_CURRENT_USER\SOFTWARE\Chromium\NativeMessagingHosts\app.allmedia.host",
            ),
            (
                Browser::Firefox,
                r"HKEY_CURRENT_USER\SOFTWARE\Mozilla\NativeMessagingHosts\app.allmedia.host",
            ),
        ] {
            assert_eq!(browser.registry_key(), key);
        }
    }
}
