use std::{collections::BTreeMap, fmt};

use allmedia_net::{Url, shown};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _, IgnoredAny, MapAccess, Visitor},
};
use serde_json::Value;

use crate::{OsVersion, Sha256, System, Version, link::is_this_machine};

/// The longest address, in bytes.
const MAX_LINK: usize = 2048;
/// The largest file, in bytes. A size beyond it is a slip of the pen, and
/// would fill the disk of everybody.
const MAX_SIZE: u64 = 4 << 30;

/// The fields of a manifest and of an entry for a system.
const FIELDS: [&str; 5] = ["version", "date", "notes", "direct_from", "files"];
const FILE_FIELDS: [&str; 4] = ["url", "size", "sha256", "min_os"];

/// What the newest version is, and where its files are: the payload of a
/// signed file of the kind `update`.
///
/// ```
/// use allmedia_update::{Manifest, System};
///
/// let manifest = Manifest::parse(br#"{
///     "version": "0.2.0",
///     "date": "2026-12-25",
///     "notes": "https://files.example/0.2.0.html",
///     "files": {"macos-aarch64": {
///         "url": "https://files.example/app.dmg",
///         "size": 3,
///         "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
///     }}
/// }"#).unwrap();
/// assert!(manifest.version > "0.1.9".parse().unwrap());
/// assert_eq!(manifest.files[&System::MacosAarch64].size, 3);
/// ```
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Manifest {
    pub version: Version,
    /// When it came out, as `2026-12-25`.
    pub date: String,
    /// A page for people that says what is new. Always `https`.
    pub notes: Url,
    /// The oldest version that can go to this one directly.
    pub direct_from: Option<Version>,
    pub files: BTreeMap<System, Package>,
}

/// The file for one system.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Package {
    /// `https`, or `http` to a loopback address, which only tests can use.
    pub url: Url,
    pub size: u64,
    pub sha256: Sha256,
    /// The lowest version of the system that it runs on.
    pub min_os: Option<OsVersion>,
}

impl Package {
    /// Whether both are one file at one address. What else is said of it can
    /// be another thing.
    pub(crate) fn is_same_file(&self, other: &Self) -> bool {
        let file = |package: &Self| (package.url.clone(), package.size, package.sha256);
        file(self) == file(other)
    }

    /// Whether both have one address and are not the same file. Then at least
    /// one of them can't be there.
    fn clashes_with(&self, other: &Self) -> bool {
        let address = |url: &Url| {
            let mut url = url.clone();
            url.set_fragment(None);
            url
        };
        let content = |package: &Self| (package.size, package.sha256);
        address(&self.url) == address(&other.url) && content(self) != content(other)
    }
}

impl Manifest {
    /// Reads the JSON of a manifest, as the app does.
    ///
    /// What the app relies on has to be right, for every system it knows. A
    /// field or a system it does not know is left out, so that a later
    /// manifest can say more and old versions still find their update.
    pub fn parse(json: &[u8]) -> Result<Self, BadManifest> {
        let raw: Raw = serde_json::from_slice(json).map_err(|e| BadManifest(e.to_string()))?;
        raw.check()
    }

    /// Like [`Manifest::parse`], but also refuses what that leaves out, and a
    /// `min_os` that no app could compare. For whoever makes a manifest: there,
    /// an unknown name is a misspelled one.
    pub fn parse_strict(json: &[u8]) -> Result<Self, BadManifest> {
        let manifest = Self::parse(json)?;
        let value: Value = serde_json::from_slice(json).map_err(|e| BadManifest(e.to_string()))?;
        let only = |value: &Value, known: &[&str]| {
            let names = value.as_object().into_iter().flat_map(|o| o.keys());
            match names
                .into_iter()
                .find(|name| !known.contains(&name.as_str()))
            {
                Some(name) => Err(BadManifest(format!("there is no field {name:?}"))),
                None => Ok(()),
            }
        };
        only(&value, &FIELDS)?;
        let files = &value["files"];
        only(files, &System::ALL.map(System::name))?;
        for file in files.as_object().into_iter().flat_map(|o| o.values()) {
            only(file, &FILE_FIELDS)?;
        }
        for (system, package) in &manifest.files {
            if package.min_os.is_some() && !system.tells_version() {
                return bad(format_args!(
                    "`min_os` is there for {system}, whose version the app can't tell: \
                     it would offer the file to nobody"
                ));
            }
        }
        Ok(manifest)
    }
}

// By hand, because `Url` prints its query and login.
impl fmt::Debug for Manifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manifest")
            .field("version", &self.version)
            .field("date", &self.date)
            .field("notes", &shown(&self.notes))
            .field("direct_from", &self.direct_from)
            .field("files", &self.files)
            .finish()
    }
}

impl fmt::Debug for Package {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Package")
            .field("url", &shown(&self.url))
            .field("size", &self.size)
            .field("sha256", &self.sha256)
            .field("min_os", &self.min_os)
            .finish()
    }
}

/// Why the JSON of a manifest can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadManifest(String);

impl fmt::Display for BadManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a usable update manifest: {}", self.0)
    }
}

impl std::error::Error for BadManifest {}

#[derive(Deserialize)]
struct Raw {
    version: String,
    date: String,
    notes: String,
    #[serde(default, deserialize_with = "present")]
    direct_from: Option<String>,
    files: Files,
}

#[derive(Deserialize)]
struct RawPackage {
    url: String,
    size: u64,
    sha256: String,
    #[serde(default, deserialize_with = "present")]
    min_os: Option<String>,
}

impl Raw {
    fn check(self) -> Result<Manifest, BadManifest> {
        let version = version("version", &self.version)?;
        let direct_from = match self.direct_from {
            Some(from) => Some(self::version("direct_from", &from)?),
            None => None,
        };
        if direct_from.as_ref().is_some_and(|from| *from > version) {
            return Err(BadManifest("`direct_from` is above `version`".into()));
        }
        if !is_date(&self.date) {
            return bad(format_args!("`date` is not a day such as 2026-12-25"));
        }
        let notes = link("notes", &self.notes)?;
        if notes.scheme() != "https" {
            return bad(format_args!("`notes` is not an https address"));
        }
        let mut files: BTreeMap<System, Package> = BTreeMap::new();
        for (system, raw) in self.files.0 {
            let url = link(system.name(), &raw.url)?;
            if url.scheme() != "https" && !is_this_machine(&url) {
                return bad(format_args!(
                    "the file for {system} is not at an https address"
                ));
            }
            if !(1..=MAX_SIZE).contains(&raw.size) {
                return bad(format_args!(
                    "the size for {system} is not from 1 to {MAX_SIZE} bytes"
                ));
            }
            let Ok(sha256) = raw.sha256.parse() else {
                return bad(format_args!(
                    "`sha256` for {system} is not 64 hexadecimal digits"
                ));
            };
            let min_os = match raw.min_os.map(|text| text.parse()) {
                None => None,
                Some(Ok(version)) => Some(version),
                Some(Err(e)) => return bad(format_args!("`min_os` for {system} is {e}")),
            };
            let package = Package {
                url,
                size: raw.size,
                sha256,
                min_os,
            };
            // Packages built in a folder for each system often have one name.
            if let Some((other, _)) = files.iter().find(|(_, other)| other.clashes_with(&package)) {
                return bad(format_args!(
                    "{other} and {system} have one address for two different files"
                ));
            }
            files.insert(system, package);
        }
        Ok(Manifest {
            version,
            date: self.date,
            notes,
            direct_from,
            files,
        })
    }
}

fn bad<T>(what: fmt::Arguments<'_>) -> Result<T, BadManifest> {
    Err(BadManifest(what.to_string()))
}

fn version(field: &str, text: &str) -> Result<Version, BadManifest> {
    let version = text.parse();
    version.map_err(|e| BadManifest(format!("`{field}` is {e}")))
}

fn link(what: &str, text: &str) -> Result<Url, BadManifest> {
    if text.len() > MAX_LINK {
        return bad(format_args!(
            "the address of {what} is longer than {MAX_LINK} bytes"
        ));
    }
    let Ok(url) = Url::parse(text) else {
        return bad(format_args!("the address of {what} can't be read"));
    };
    if !url.username().is_empty() || url.password().is_some() {
        return bad(format_args!("the address of {what} has a login in it"));
    }
    Ok(url)
}

/// Whether it is a day that exists, as `2026-12-25`.
fn is_date(text: &str) -> bool {
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = text.get(range)?;
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|_| digits)
    };
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// For a field that may be left out. `null` is not the same: a condition that
/// a script left empty would be gone without a word.
fn present<'de, T: DeserializeOwned, D: Deserializer<'de>>(from: D) -> Result<Option<T>, D::Error> {
    T::deserialize(from).map(Some)
}

/// The entries for the systems that are known here, none of them twice.
struct Files(Vec<(System, RawPackage)>);

impl<'de> Deserialize<'de> for Files {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct FilesVisitor;

        impl<'de> Visitor<'de> for FilesVisitor {
            type Value = Files;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with a file for each system")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Files, A::Error> {
                let mut files: Vec<(System, RawPackage)> = Vec::new();
                while let Some(name) = map.next_key::<String>()? {
                    let Ok(system) = name.parse() else {
                        map.next_value::<IgnoredAny>()?;
                        continue;
                    };
                    if files.iter().any(|(known, _)| *known == system) {
                        return Err(A::Error::custom(format_args!("`{system}` is there twice")));
                    }
                    files.push((system, map.next_value()?));
                }
                Ok(Files(files))
            }
        }
        from.deserialize_map(FilesVisitor)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SUM: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn manifest() -> Value {
        let file = |name: &str| json!({"url": format!("https://files.example/{name}"), "size": 3, "sha256": SUM});
        json!({
            "version": "0.2.0-beta.1",
            "date": "2026-12-25",
            "notes": "https://files.example/notes?v=0.2.0",
            "direct_from": "0.1.0",
            "files": {"macos-aarch64": file("a.dmg"), "windows-x86_64": file("a.msi")},
        })
    }

    /// The manifest above with one value changed. `null` as text: taken out.
    fn with(place: &str, value: Value) -> Value {
        let mut manifest = manifest();
        let (parent, name) = place.rsplit_once('/').unwrap();
        let parent = manifest.pointer_mut(parent).unwrap().as_object_mut();
        match value.as_str() {
            Some("null") => parent.unwrap().remove(name),
            _ => parent.unwrap().insert(name.into(), value),
        };
        manifest
    }

    fn parse(json: &Value) -> Result<Manifest, BadManifest> {
        Manifest::parse(json.to_string().as_bytes())
    }

    #[test]
    fn everything_arrives() {
        let read = parse(&manifest()).unwrap();
        assert_eq!(read.version.to_string(), "0.2.0-beta.1");
        assert_eq!(read.date, "2026-12-25");
        assert_eq!(read.notes.as_str(), "https://files.example/notes?v=0.2.0");
        assert_eq!(read.direct_from, "0.1.0".parse().ok());
        let systems: Vec<_> = read.files.keys().copied().collect();
        assert_eq!(systems, [System::MacosAarch64, System::WindowsX86_64]);
        let file = &read.files[&System::WindowsX86_64];
        assert_eq!(file.url.as_str(), "https://files.example/a.msi");
        assert_eq!((file.size, file.sha256.to_string().as_str()), (3, SUM));
        let strict = Manifest::parse_strict(manifest().to_string().as_bytes());
        assert_eq!(strict, Ok(read));

        assert_eq!(
            parse(&with("/direct_from", json!("null")))
                .unwrap()
                .direct_from,
            None
        );
        assert!(parse(&with("/files", json!({}))).unwrap().files.is_empty());
    }

    #[test]
    fn what_the_app_relies_on_has_to_be_right() {
        let long = format!("https://files.example/{}", "x".repeat(MAX_LINK));
        for (place, values) in [
            (
                "/version",
                vec![json!("null"), json!(null), json!("0.2"), json!(2)],
            ),
            (
                "/date",
                vec![
                    json!("null"),
                    json!("2026-13-01"),
                    json!("2026-02-29"),
                    json!("2026-00-10"),
                    json!("2026-1-10"),
                    json!("+026-01-10"),
                    json!("2026-01-10T00:00"),
                    json!("é26-01-10"),
                    json!("25.12.2026"),
                ],
            ),
            (
                "/notes",
                vec![
                    json!("null"),
                    json!("notes.html"),
                    json!("http://files.example/"),
                    json!("http://127.0.0.1/"),
                    json!("javascript:alert(1)"),
                    json!("https://me:pw@files.example/"),
                ],
            ),
            ("/direct_from", vec![json!(null), json!(""), json!("0.2.0")]),
            ("/files", vec![json!("null"), json!(null), json!([])]),
            (
                "/files/macos-aarch64",
                vec![json!(null), json!({}), json!("x")],
            ),
            (
                "/files/macos-aarch64/url",
                vec![
                    json!("null"),
                    json!("a.dmg"),
                    json!("http://files.example/a.dmg"),
                    json!("http://localhost/a.dmg"),
                    json!("file:///a.dmg"),
                    json!("https://me@files.example/a.dmg"),
                    json!(long),
                ],
            ),
            (
                "/files/windows-x86_64/size",
                vec![
                    json!("null"),
                    json!(0),
                    json!(-1),
                    json!(1.5),
                    json!("3"),
                    json!(MAX_SIZE + 1),
                ],
            ),
            (
                "/files/windows-x86_64/sha256",
                vec![json!("null"), json!(""), json!(&SUM[1..])],
            ),
            (
                "/files/macos-aarch64/min_os",
                vec![
                    json!(null),
                    json!(""),
                    json!(13),
                    json!("13.x"),
                    json!("macOS 13"),
                ],
            ),
        ] {
            for value in values {
                let error = parse(&with(place, value.clone())).err();
                let error = error.unwrap_or_else(|| panic!("{place}: {value}"));
                assert!(!error.to_string().contains("pw"), "{error}");
            }
        }
        for json in ["", "[]", "null", "{}", &format!("{} {{}}", manifest())] {
            assert!(Manifest::parse(json.as_bytes()).is_err(), "{json}");
        }
        assert!(is_date("2028-02-29") && is_date("2000-02-29") && !is_date("2100-02-29"));
    }

    #[test]
    fn a_name_that_comes_twice_is_refused() {
        let text = manifest().to_string();
        for (once, twice) in [
            (r#""version":"#, r#""version":"0.1.0","version":"#),
            (
                r#""macos-aarch64":"#,
                r#""windows-x86_64":{"url":"https://a.example/","size":1,"sha256":""},"macos-aarch64":"#,
            ),
            (r#""size":"#, r#""size":4,"size":"#),
        ] {
            assert!(text.contains(once));
            let error = Manifest::parse(text.replacen(once, twice, 1).as_bytes()).unwrap_err();
            let error = error.to_string();
            assert!(
                error.contains("twice") || error.contains("duplicate"),
                "{error}"
            );
        }
    }

    #[test]
    fn two_files_at_one_address_are_refused() {
        let mac = "/files/macos-aarch64/url";
        // One file for both is fine: nothing says that it can't be.
        let same = json!("https://files.example/a.msi");
        assert!(parse(&with(mac, same)).is_ok());
        let sum = SUM.replace("ba", "ab");
        for link in [
            "https://files.example/a.msi",
            "https://FILES.example:443/a.msi#mac",
        ] {
            for (field, value) in [("sha256", json!(sum)), ("size", json!(4))] {
                let mut manifest = with(mac, json!(link));
                manifest["files"]["macos-aarch64"][field] = value;
                let error = parse(&manifest).unwrap_err().to_string();
                let both = error.contains("macos-aarch64") && error.contains("windows-x86_64");
                assert!(both && error.contains("one address"), "{error}");
            }
        }
        // Another query can be another file.
        let mut apart = with(mac, json!("https://files.example/a.msi?for=mac"));
        apart["files"]["macos-aarch64"]["sha256"] = json!(sum);
        assert!(parse(&apart).is_ok());
    }

    #[test]
    fn what_is_not_known_is_left_out_but_not_signed() {
        for (place, value) in [
            ("/title", json!("Winter")),
            ("/direct_form", json!("0.1.0")),
            ("/files/plan9-mips", json!(["another", "shape"])),
            ("/files/macos-aarch64/zstd", json!({"size": 2})),
        ] {
            let more = with(place, value);
            assert_eq!(parse(&more), parse(&manifest()), "{place}");
            let error = Manifest::parse_strict(more.to_string().as_bytes()).unwrap_err();
            let name = place.rsplit('/').next().unwrap();
            assert!(error.to_string().contains(name), "{error}");
        }
    }

    #[test]
    fn the_lowest_system_may_be_there() {
        let min_os = |json: &Value, system| parse(json).unwrap().files[&system].min_os;
        assert_eq!(min_os(&manifest(), System::MacosAarch64), None);
        let json = with("/files/macos-aarch64/min_os", json!("13.3"));
        assert_eq!(min_os(&json, System::MacosAarch64), "13.3".parse().ok());
        assert_eq!(min_os(&json, System::WindowsX86_64), None);
        let strict = |json: &Value| Manifest::parse_strict(json.to_string().as_bytes());
        assert_eq!(strict(&json), parse(&json));

        // A later version may be able to tell that of Windows, and this one
        // has to understand its manifest. But it is not signed here.
        let json = with("/files/windows-x86_64/min_os", json!("10.0.19045"));
        let expected = "10.0.19045".parse().ok();
        assert_eq!(min_os(&json, System::WindowsX86_64), expected);
        let error = strict(&json).unwrap_err().to_string();
        assert!(
            error.contains("min_os") && error.contains("windows"),
            "{error}"
        );
    }

    #[test]
    fn debug_output_shows_no_query() {
        let link = json!("https://files.example/a.dmg?token=hunter2");
        let text = format!(
            "{:?}",
            parse(&with("/files/macos-aarch64/url", link)).unwrap()
        );
        assert!(text.contains("https://files.example/a.dmg"), "{text}");
        assert!(
            !text.contains("hunter2") && !text.contains("v=0.2.0"),
            "{text}"
        );
    }
}
