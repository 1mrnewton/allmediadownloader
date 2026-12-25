//! Categories as plain data: which kinds of file and which sites go to which
//! folder. The first one that matches counts. "Other" is not in the list: it
//! takes what no category matches, so it is always last and has no rule.

use std::path::{Path, PathBuf};

use crate::{format, theme::FileKind};

/// The name of what is left over.
pub(super) const OTHER: &str = "Other";

/// One rule. A download is in the category if its file type is one of the
/// `types` or its site one of the `sites`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Category {
    pub(crate) name: String,
    /// Picks the glyph. One the user made has [`FileKind::Other`].
    pub(crate) kind: FileKind,
    /// Extensions in lower case, without the dot.
    pub(crate) types: Vec<String>,
    /// Hosts in lower case, without `www.`. Their subdomains count as well.
    pub(crate) sites: Vec<String>,
    /// `None` is the download folder, wherever that is.
    pub(crate) folder: Option<PathBuf>,
}

impl Category {
    /// One without a rule, which is what "Add category" begins with.
    pub(crate) fn new() -> Self {
        Self {
            name: String::new(),
            kind: FileKind::Other,
            types: Vec::new(),
            sites: Vec::new(),
            folder: None,
        }
    }

    /// Whether a file of this name, or anything from this host, belongs here.
    pub(crate) fn matches(&self, file_name: &str, host: Option<&str>) -> bool {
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

    /// Where its downloads go.
    pub(crate) fn folder<'a>(&'a self, downloads: &'a Path) -> &'a Path {
        self.folder.as_deref().unwrap_or(downloads)
    }

    /// What it matches, in the order the table shows it.
    pub(super) fn rules(&self) -> impl Iterator<Item = &str> {
        self.types.iter().chain(&self.sites).map(String::as_str)
    }
}

/// The category of a download. `None` is "Other".
pub(crate) fn category_of<'a>(
    categories: &'a [Category],
    file_name: &str,
    host: Option<&str>,
) -> Option<&'a Category> {
    categories.iter().find(|c| c.matches(file_name, host))
}

/// The categories a new install has.
pub(crate) fn standard(downloads: &Path) -> Vec<Category> {
    let one = |name: &str, kind, types: &str, own_folder: bool| Category {
        name: name.to_owned(),
        kind,
        types: types.split(' ').map(str::to_owned).collect(),
        sites: Vec::new(),
        folder: own_folder.then(|| downloads.join(name)),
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
pub(super) fn moved(categories: &[Category], from: usize, to: usize) -> Vec<Category> {
    let mut list = categories.to_vec();
    if from < list.len() {
        let one = list.remove(from);
        list.insert(to.min(list.len()), one);
    }
    list
}

// ---- what is typed ------------------------------------------------------------

/// Of a longer word, a message says only the beginning.
const QUOTED: usize = 24;

/// What was typed, for a message about it. It may be a whole link, pasted by
/// mistake.
fn quoted(typed: &str) -> String {
    match typed.char_indices().nth(QUOTED) {
        Some((end, _)) => format!("{}…", typed[..end].trim_end()),
        None => typed.to_owned(),
    }
}

/// The name as it is kept. `others` are the names that are taken.
pub(super) fn read_name<'a>(
    text: &str,
    mut others: impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    let name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let is_name = |other: &str| other.to_lowercase() == name.to_lowercase();
    if name.is_empty() {
        Err("Enter a name.".to_owned())
    } else if is_name(OTHER) || others.any(is_name) {
        let name = quoted(&name);
        Err(format!("There is already a category called {name}."))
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

/// Extensions: "mp4 mkv", and as well ".mp4, *.mkv".
pub(super) fn read_types(text: &str) -> Result<Vec<String>, String> {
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
            let word = quoted(word);
            Err(format!("“{word}” is not a file type. Write it like mp4."))
        }
    })
}

/// Hosts: "youtube.com", and as well a whole link to one.
pub(super) fn read_sites(text: &str) -> Result<Vec<String>, String> {
    words(text).try_fold(Vec::new(), |list, word| {
        let site = site(word);
        site.map(|site| add(list, site)).ok_or_else(|| {
            let word = quoted(word);
            format!("“{word}” is not a site. Write it like youtube.com.")
        })
    })
}

fn site(word: &str) -> Option<String> {
    let link = if word.contains("://") {
        word.to_owned()
    } else {
        format!("https://{}", word.strip_prefix("*.").unwrap_or(word))
    };
    let host = format::host(&link)?;
    let is_label = |label: &str| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_alphanumeric() || c == '-')
    };
    (host.contains('.') && host.split('.').all(is_label)).then_some(host)
}

/// The words of a "Matches" cell: as many as there is room for, then how many
/// more there are. `fits` says whether a line fits the cell.
pub(super) fn matches_line<'a>(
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
            ..Category::new()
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
        let name = "a".repeat(24);
        let taken = |name: &str| read_name(name, [name].into_iter()).unwrap_err();
        assert!(taken(&name).ends_with(&format!(" {name}.")));
        assert!(taken(&format!("{name}b")).ends_with(&format!(" {name}….")));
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
        ] {
            assert!(read_sites(typed).is_err(), "{typed}");
        }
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
        let list = standard(Path::new("/downloads"));
        for category in &list {
            for ext in &category.types {
                let file = format!("file.{ext}");
                assert_eq!(FileKind::from_name(&file), category.kind, "{ext}");
                assert_eq!(found(&list, &file, None), category.name, "{ext}");
            }
        }
        let folder = |name: &str| {
            let one = list.iter().find(|c| c.name == name).unwrap();
            one.folder(Path::new("/elsewhere")).to_owned()
        };
        assert_eq!(folder("Video"), Path::new("/downloads/Video"));
        // It goes along when the download folder changes.
        assert_eq!(folder("Archives"), Path::new("/elsewhere"));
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
            "There is already a category called other."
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
