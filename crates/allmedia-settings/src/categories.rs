//! Categories: which kinds of file and which sites go to which folder. The
//! first one that matches counts. "Other" is not in the list: it takes what no
//! category matches, so it is always last and has no rule.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;

use crate::check::shortened;

/// The name of what is left over. No category can have it.
pub const OTHER: &str = "Other";

/// What is in a category, for the glyph beside its name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs)] // The names say it.
pub enum FileKind {
    Video,
    Audio,
    Image,
    Archive,
    Document,
    App,
    /// Anything, as in a category the user made.
    #[default]
    Other,
}

/// One rule. A download is in the category if its file type is one of the
/// `types` or its site one of the `sites`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    /// As [`read_name`] returns it. No two have the same.
    pub name: String,
    /// Picks the glyph. In saved settings, a kind that this version does not
    /// know is [`FileKind::Other`]: it is no reason to lose the rules.
    #[serde(default, deserialize_with = "known_kind")]
    pub kind: FileKind,
    /// Extensions in lower case, without the dot, as [`read_types`] returns
    /// them.
    #[serde(default)]
    pub types: Vec<String>,
    /// Hosts in lower case, without `www.`, as [`read_sites`] returns them.
    /// Their subdomains count as well.
    #[serde(default)]
    pub sites: Vec<String>,
    /// A whole path, or one inside of the download folder. `None` is the
    /// download folder itself. [`Category::folder`] puts them together.
    pub folder: Option<PathBuf>,
}

/// Reads a kind, whatever stands there.
fn known_kind<'de, D: Deserializer<'de>>(from: D) -> Result<FileKind, D::Error> {
    // Raw, because not every number in JSON is one that Rust can hold.
    let kind = Box::<RawValue>::deserialize(from)?;
    Ok(serde_json::from_str(kind.get()).unwrap_or_default())
}

impl Category {
    /// Whether a file of this name, or anything from this host, belongs here.
    pub fn matches(&self, file_name: &str, host: Option<&str>) -> bool {
        let name = file_name.to_lowercase();
        let is_type = |ext: &String| {
            // A name that is nothing but an extension has none.
            name.strip_suffix(ext.as_str())
                .and_then(|rest| rest.strip_suffix('.'))
                .is_some_and(|rest| !rest.is_empty())
        };
        let is_site = |host: &str| {
            let host = host.to_lowercase();
            self.sites.iter().any(|site| {
                host.strip_suffix(site.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
            })
        };
        self.types.iter().any(is_type) || host.is_some_and(is_site)
    }

    /// Where its downloads go. A folder that is inside of the download folder
    /// goes along when that is changed.
    pub fn folder(&self, downloads: &Path) -> PathBuf {
        match &self.folder {
            // A whole path takes the place of the one it is joined to.
            Some(folder) => downloads.join(folder),
            None => downloads.to_owned(),
        }
    }

    /// What it matches, in the order the table shows it.
    pub fn rules(&self) -> impl Iterator<Item = &str> {
        self.types.iter().chain(&self.sites).map(String::as_str)
    }
}

/// The category of a download. `None` is "Other".
///
/// The host is compared as people write it: `bücher.example`, not the
/// `xn--bcher-kva.example` that a link holds. The caller turns it back.
pub fn category_of<'a>(
    categories: &'a [Category],
    file_name: &str,
    host: Option<&str>,
) -> Option<&'a Category> {
    categories.iter().find(|c| c.matches(file_name, host))
}

/// The categories a new install has. Those that have a folder of their own
/// have it inside of the download folder.
pub fn standard() -> Vec<Category> {
    let one = |name: &str, kind, types: &str, own_folder: bool| Category {
        name: name.to_owned(),
        kind,
        types: types.split(' ').map(str::to_owned).collect(),
        sites: Vec::new(),
        folder: own_folder.then(|| name.into()),
    };
    use FileKind::{App, Archive, Audio, Document, Image, Video};
    vec![
        one("Video", Video, "mp4 mkv webm mov avi m4v ts flv", true),
        one("Audio", Audio, "mp3 m4a aac opus ogg flac wav", true),
        one("Images", Image, "jpg jpeg png gif webp heic avif svg", true),
        one(
            "Archives",
            Archive,
            "zip rar 7z tar gz xz bz2 zst tgz",
            false,
        ),
        one(
            "Documents",
            Document,
            "pdf doc docx txt epub xls xlsx ppt pptx md",
            true,
        ),
        one(
            "Programs",
            App,
            "dmg pkg exe msi deb rpm appimage apk iso",
            true,
        ),
    ]
}

/// The list with the one at `from` moved to `to`, both counted before the
/// move. A place past the end is the end.
pub fn moved(categories: &[Category], from: usize, to: usize) -> Vec<Category> {
    let mut list = categories.to_vec();
    if from < list.len() {
        let one = list.remove(from);
        list.insert(to.min(list.len()), one);
    }
    list
}

// ---- what is typed ------------------------------------------------------------

/// Of a longer word, a message says only the beginning.
/// It may be a whole link, pasted by mistake.
const QUOTED: usize = 24;

/// The name of a category as it is kept. `others` are the names that are
/// taken. The error is a message for the user.
pub fn read_name<'a>(
    text: &str,
    mut others: impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_name = |other: &str| other.to_lowercase() == name.to_lowercase();
    if name.is_empty() {
        Err("Enter a name.".to_owned())
    } else if is_name(OTHER) || others.any(is_name) {
        Err("There is already a category with this name.".to_owned())
    } else {
        Ok(name)
    }
}

/// The words of a list that was typed or pasted: spaces divide them, and
/// what else people put between them.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .filter(|word| !word.is_empty())
}

/// Adds one word to a list that has none twice.
fn add(mut list: Vec<String>, word: String) -> Vec<String> {
    if !list.contains(&word) {
        list.push(word);
    }
    list
}

/// Reads typed extensions: "mp4 mkv", and as well ".mp4, *.mkv". The error is
/// a message for the user.
pub fn read_types(text: &str) -> Result<Vec<String>, String> {
    words(text).try_fold(Vec::new(), |list, word| {
        let ext = word.strip_prefix('*').unwrap_or(word);
        let ext = ext.strip_prefix('.').unwrap_or(ext).to_lowercase();
        // Of two parts: tar.gz.
        let is_one = ext
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'));
        if is_one {
            Ok(add(list, ext))
        } else {
            let word = shortened(word, QUOTED);
            Err(format!("“{word}” is not a file type. Write it like mp4."))
        }
    })
}

/// Reads typed hosts: "youtube.com", and as well a whole link to one. The error
/// is a message for the user.
pub fn read_sites(text: &str) -> Result<Vec<String>, String> {
    words(text).try_fold(Vec::new(), |list, word| {
        let site = site(word);
        site.map(|site| add(list, site)).ok_or_else(|| {
            let word = shortened(word, QUOTED);
            format!("“{word}” is not a site. Write it like youtube.com.")
        })
    })
}

/// The host in a word: a host, or a link to something on it.
fn site(word: &str) -> Option<String> {
    let is_scheme = |text: &str| {
        let is_part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
        !text.is_empty() && text.chars().all(is_part)
    };
    let rest = match word.split_once("://") {
        Some((scheme, rest)) if is_scheme(scheme) => rest,
        _ => word.strip_prefix("*.").unwrap_or(word),
    };
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    // A name and a password may stand before the host, and a port after it.
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.to_lowercase();
    let mut host = host.as_str();
    // Not of www.com, which is a site itself.
    while let Some(rest) = host.strip_prefix("www.").filter(|rest| rest.contains('.')) {
        host = rest;
    }
    let is_label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    let is_host = host.contains('.') && host.split('.').all(is_label);
    is_host.then(|| host.to_owned())
}

/// The rules of a category in one line: as many as there is room for, then how
/// many more there are. `fits` says whether a line fits the cell.
pub fn matches_line<'a>(
    rules: impl Iterator<Item = &'a str>,
    fits: impl Fn(&str) -> bool,
) -> String {
    let rules: Vec<_> = rules.collect();
    let line = |shown: usize| {
        let left = rules.len() - shown;
        let mut line = rules[..shown].join(" ");
        if left > 0 {
            if shown > 0 {
                line.push(' ');
            }
            line.push_str(&format!("+{left}"));
        }
        line
    };
    // With no room for one, the number alone.
    (0..=rules.len())
        .rev()
        .map(line)
        .find(|line| fits(line))
        .unwrap_or_else(|| line(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn category(name: &str, types: &str, sites: &str) -> Category {
        Category {
            name: name.to_owned(),
            types: read_types(types).expect("file types"),
            sites: read_sites(sites).expect("sites"),
            ..Category::default()
        }
    }

    fn found(list: &[Category], file: &str, host: Option<&str>) -> String {
        category_of(list, file, host).map_or(OTHER.to_owned(), |c| c.name.clone())
    }

    #[test]
    fn a_dot_before_an_extension_makes_no_difference() {
        let plain = read_types("mp4 mkv tar.gz").unwrap();
        assert_eq!(plain, ["mp4", "mkv", "tar.gz"]);
        assert_eq!(read_types(" .mp4,*.MKV ;.tar.gz").unwrap(), plain);
        assert_eq!(read_types("mp4 .MP4 mp4").unwrap(), ["mp4"]);
        assert_eq!(read_types("  ").unwrap(), [""; 0]);
    }

    #[test]
    fn what_is_no_extension_is_named() {
        for typed in ["mp4 a/b", "..", ".", "mp4..", "c:\\", "*"] {
            let wrong = read_types(typed).unwrap_err();
            assert!(wrong.ends_with("Write it like mp4."), "{wrong}");
        }
        assert!(read_types("mp4 a/b").unwrap_err().starts_with("“a/b”"));
    }

    #[test]
    fn a_message_quotes_the_beginning_of_a_long_word() {
        let link = format!("https://example.com/{}", "a".repeat(200));
        assert_eq!(
            read_types(&link).unwrap_err(),
            "“https://example.com/aaaa…” is not a file type. Write it like mp4."
        );
        assert_eq!(
            read_sites(&"é".repeat(30)).unwrap_err(),
            format!(
                "“{}…” is not a site. Write it like youtube.com.",
                "é".repeat(24)
            )
        );
    }

    #[test]
    fn a_site_is_its_host_however_it_was_written() {
        for typed in [
            "youtube.com",
            "www.YouTube.com",
            "*.youtube.com",
            "https://www.youtube.com/watch?v=1",
            "youtube.com/feed",
            "youtube.com, youtube.com",
            "www.www.youtube.com",
            "http://me:secret@youtube.com:8080/a@b",
            "youtube.com/redirect?to=https://example.com",
        ] {
            assert_eq!(read_sites(typed).unwrap(), ["youtube.com"], "{typed}");
        }
        for typed in [
            "youtube",
            "a b.com",
            ".com",
            "you_tube.com",
            "-a.com",
            "a..b",
            "[::1]",
            "://a.com",
            "magnet:?xt=urn:btih:abc",
        ] {
            assert!(read_sites(typed).is_err(), "{typed}");
        }
        assert_eq!(
            read_sites("www.com 10.0.0.1").unwrap(),
            ["www.com", "10.0.0.1"]
        );
        assert_eq!(read_sites("BÜCHER.example").unwrap(), ["bücher.example"]);
    }

    #[test]
    fn the_first_match_wins() {
        let clips = category("Clips", "", "youtube.com");
        let video = category("Video", "mp4 mkv", "");
        let list = [clips.clone(), video.clone()];
        assert_eq!(found(&list, "a.mp4", Some("youtube.com")), "Clips");
        assert_eq!(found(&list, "a.mp4", Some("example.com")), "Video");
        assert_eq!(found(&list, "a.mp4", None), "Video");
        let list = [video, clips];
        assert_eq!(found(&list, "a.mp4", Some("youtube.com")), "Video");
        assert_eq!(found(&list, "a.txt", Some("youtube.com")), "Clips");
    }

    #[test]
    fn what_nothing_matches_is_other() {
        let list = [category("Video", "mp4", "youtube.com")];
        assert_eq!(found(&list, "a.txt", None), OTHER);
        assert_eq!(found(&[], "a.mp4", None), OTHER);
        // An extension is the end of a name, not a part of it.
        assert_eq!(found(&list, "mp4", None), OTHER);
        assert_eq!(found(&list, ".mp4", None), OTHER);
        assert_eq!(found(&list, "a.xmp4", None), OTHER);
        assert_eq!(found(&list, "a.mp4.txt", None), OTHER);
        assert_eq!(found(&list, "A.MP4", None), "Video");
    }

    #[test]
    fn subdomains_belong_to_their_site() {
        let list = [category("Clips", "", "youtube.com")];
        for (host, name) in [
            ("m.youtube.com", "Clips"),
            ("YouTube.com", "Clips"),
            ("notyoutube.com", OTHER),
            ("youtube.com.example", OTHER),
        ] {
            assert_eq!(found(&list, "a", Some(host)), name, "{host}");
        }
    }

    #[test]
    fn the_standard_categories_agree_with_the_glyphs() {
        let list = standard();
        for category in &list {
            for ext in &category.types {
                let file = format!("file.{ext}");
                // No other one takes it first.
                assert_eq!(found(&list, &file, None), category.name, "{ext}");
            }
        }
        use FileKind::{App, Archive, Audio, Document, Image, Video};
        let kinds: Vec<_> = list.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [Video, Audio, Image, Archive, Document, App]);
    }

    #[test]
    fn a_folder_goes_along_when_the_download_folder_changes() {
        let mut list = standard();
        let folder = |list: &[Category], name: &str| {
            let one = list.iter().find(|c| c.name == name).unwrap();
            one.folder(Path::new("/downloads"))
        };
        assert_eq!(folder(&list, "Video"), Path::new("/downloads/Video"));
        assert_eq!(folder(&list, "Archives"), Path::new("/downloads"));
        // Not one that was chosen.
        list[0].folder = Some("/films".into());
        assert_eq!(folder(&list, "Video"), Path::new("/films"));
    }

    #[test]
    fn moving_keeps_every_category() {
        let list = ["A", "B", "C"].map(|name| category(name, "x", ""));
        let names = |list: Vec<Category>| {
            let names: Vec<_> = list.into_iter().map(|c| c.name).collect();
            names.concat()
        };
        assert_eq!(names(moved(&list, 0, 1)), "BAC");
        assert_eq!(names(moved(&list, 2, 0)), "CAB");
        assert_eq!(names(moved(&list, 0, 9)), "BCA");
        assert_eq!(names(moved(&list, 1, 1)), "ABC");
        assert_eq!(names(moved(&list, 9, 0)), "ABC");
    }

    #[test]
    fn a_name_is_there_and_is_not_taken() {
        let read = |text| read_name(text, ["Video", "Audio"].into_iter());
        assert_eq!(read("  My   clips ").unwrap(), "My clips");
        assert_eq!(read(" ").unwrap_err(), "Enter a name.");
        assert!(read("video").is_err());
        // Whatever is left over is always there.
        assert_eq!(
            read("other").unwrap_err(),
            "There is already a category with this name."
        );
    }

    #[test]
    fn a_cell_shows_what_fits_and_counts_the_rest() {
        let list = category("Video", "mp4 mkv webm", "youtube.com");
        let line = |room: usize| matches_line(list.rules(), |line| line.len() <= room);
        assert_eq!(line(99), "mp4 mkv webm youtube.com");
        assert_eq!(line(23), "mp4 mkv webm +1");
        assert_eq!(line(14), "mp4 mkv +2");
        assert_eq!(line(6), "mp4 +3");
        assert_eq!(line(3), "+4");
        assert_eq!(line(0), "+4");
        assert_eq!(matches_line([].into_iter(), |_| true), "");
    }
}
