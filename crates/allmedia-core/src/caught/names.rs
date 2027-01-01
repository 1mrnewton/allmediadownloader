//! Names for what a page's player loads. Its link often ends in a word that
//! every stream has (`master.m3u8`), in a number or in a hash. The page has a
//! title, and that is what the user knows it by.

use std::{fmt, sync::Arc};

use allmedia_extract::{types::MediaInfo, util::name_from_url};
use allmedia_net::Url;

use super::HIDDEN;
use crate::naming::{name_from_path, name_from_title, stem_from_title};

/// Words that say what kind of thing a link leads to, and not what it is.
const WORDS: &[&str] = &[
    "audio",
    "chunk",
    "chunklist",
    "clip",
    "content",
    "dash",
    "default",
    "download",
    "file",
    "frag",
    "fragment",
    "full",
    "hd",
    "high",
    "hls",
    "index",
    "init",
    "level",
    "live",
    "low",
    "main",
    "manifest",
    "master",
    "media",
    "medium",
    "movie",
    "original",
    "out",
    "output",
    "play",
    "player",
    "playlist",
    "prog",
    "sd",
    "segment",
    "source",
    "src",
    "stream",
    "track",
    "transcode",
    "uhd",
    "variant",
    "vid",
    "video",
    "videoplayback",
    // Endings that stand in front of the real one (`video.mp4.m3u8`).
    "aac",
    "avc",
    "av1",
    "h264",
    "h265",
    "hevc",
    "ism",
    "m3u8",
    "m4a",
    "m4s",
    "m4v",
    "mov",
    "mp3",
    "mp4",
    "mpd",
    "ts",
    "urlset",
    "vp9",
    "webm",
];

/// From this length on, nothing but hexadecimal digits is a hash.
const HASH: usize = 12;
/// From this length on, one word of capitals, small letters and digits is a
/// key and no name.
const KEY: usize = 16;

/// The title of the page a link was caught on. Cheap to clone. Its `Debug`
/// output does not have it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PageTitle(Arc<str>);

impl fmt::Debug for PageTitle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PageTitle").field(&HIDDEN).finish()
    }
}

impl PageTitle {
    pub(super) fn new(title: &str) -> Self {
        Self(title.into())
    }

    /// The title as a filename without its ending. `None` if nothing in it
    /// can be in one.
    pub(super) fn stem(&self) -> Option<String> {
        Some(stem_from_title(&self.0)).filter(|stem| !stem.is_empty())
    }

    /// Calls `info`, which is what the caught link leads to, by this title if
    /// it has none of its own, or only a part of its address that says
    /// nothing. What its page or its site calls it stays, also a film called
    /// `1984`.
    ///
    /// One of several videos of a page has its number behind the title. Here
    /// it is the only one left, and the number says nothing either.
    pub(super) fn put_on(&self, info: &mut MediaInfo) {
        let own = info.title.trim();
        let is_none = |title: &str| {
            let is_host = info.webpage_url.host_str() == Some(title);
            title.is_empty() || is_host || (is_of_address(title, info) && says_nothing(title))
        };
        if is_none(own) || without_number(own).is_some_and(is_none) {
            info.title = (*self.0).to_owned();
        }
    }

    /// The name of a file that its server calls `name`, if that says nothing.
    pub(super) fn instead_of(&self, name: &str) -> Option<String> {
        if !says_nothing(name) {
            return None;
        }
        self.with_ending(split(name).1)
    }

    /// The title as a filename that ends in `ext`.
    fn with_ending(&self, ext: Option<&str>) -> Option<String> {
        match ext {
            Some(ext) => name_from_title(&self.0, ext),
            None => self.stem(),
        }
    }
}

/// A title as one line of text. `None` if it is empty.
pub(super) fn in_one_line(title: &str) -> Option<String> {
    let words = title.split(|c: char| c.is_whitespace() || c.is_control());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The name for what a link leads to that ends in `end`, on a page with this
/// `title`.
pub(super) fn likely(title: Option<&PageTitle>, end: Option<&str>) -> Option<String> {
    let (stem, ext) = end.map_or(("", None), split);
    let is_stream = ext.is_some_and(|ext| {
        let playlists = ["m3u8", "mpd"];
        playlists.iter().any(|one| ext.eq_ignore_ascii_case(one))
    });
    let ext = if is_stream { Some("mp4") } else { ext };
    let titles = title.filter(|_| end.is_none_or(says_nothing));
    let own = || match ext {
        _ if stem.is_empty() => None,
        Some(ext) => Some(format!("{stem}.{ext}")),
        None => Some(stem.to_owned()),
    };
    titles.and_then(|title| title.with_ending(ext)).or_else(own)
}

/// Whether the end of `link` says nothing about what it leads to.
pub(super) fn says_nothing_of(link: &Url) -> bool {
    name_from_path(link).is_none_or(|name| says_nothing(&name))
}

/// Whether the title of `info` is the end of its address, which is what it is
/// called by if nothing names it. A file that its link only led to is known by
/// the end of its own address.
fn is_of_address(title: &str, info: &MediaInfo) -> bool {
    title == info.id || title == name_from_url(&info.webpage_url)
}

/// What is before the number of `8 (2)`, if there is one.
fn without_number(title: &str) -> Option<&str> {
    let (before, number) = title.strip_suffix(')')?.rsplit_once(" (")?;
    let is_number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    is_number.then(|| before.trim_end())
}

/// Whether nobody would know a file by this name: it is made of words that
/// any stream has, of numbers, or is a hash.
pub(crate) fn says_nothing(name: &str) -> bool {
    let (stem, _) = split(name);
    if is_hash(stem) {
        return true;
    }
    let mut words = stem.split(|c: char| !c.is_alphanumeric());
    words.all(|word| word.is_empty() || is_number(word) || is_general(word) || is_key(word))
}

/// The name without its ending, and that. Not every dot begins one.
fn split(name: &str) -> (&str, Option<&str>) {
    let is_ending = |ext: &str| {
        let is_plain = ext.bytes().all(|b| b.is_ascii_alphanumeric());
        (1..=5).contains(&ext.len()) && is_plain && !is_number(ext)
    };
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && is_ending(ext) => (stem, Some(ext)),
        _ => (name, None),
    }
}

/// `7`, `1080p`, `1280x720`, `2500k`, or one letter and a number (`v2`,
/// `w1804289383`).
fn is_number(word: &str) -> bool {
    let digits = word.strip_prefix(|c: char| c.is_ascii_alphabetic());
    let digits = digits.unwrap_or(word);
    let digits = digits.trim_end_matches(['p', 'P', 'k', 'K', 'i']);
    let has_digit = digits.bytes().any(|b| b.is_ascii_digit());
    has_digit && digits.bytes().all(|b| b.is_ascii_digit() || b == b'x')
}

/// One of [`WORDS`], also with a number behind it (`stream2`).
fn is_general(word: &str) -> bool {
    let word = word.to_ascii_lowercase();
    let bare = word.trim_end_matches(|c: char| c.is_ascii_digit());
    WORDS.contains(&word.as_str()) || WORDS.contains(&bare)
}

/// Hexadecimal digits, also with the dashes of a UUID.
fn is_hash(stem: &str) -> bool {
    let digits = || stem.bytes().filter(|b| !matches!(b, b'-' | b'_'));
    is_hex(digits()) && digits().count() >= HASH
}

fn is_hex(mut bytes: impl Iterator<Item = u8>) -> bool {
    bytes.all(|b| b.is_ascii_hexdigit())
}

/// A word in which capitals, small letters and digits are mixed, or a long
/// one of hexadecimal digits.
fn is_key(word: &str) -> bool {
    let has = |what: fn(&u8) -> bool| word.bytes().any(|b| what(&b));
    let is_mixed = word.is_ascii()
        && word.len() >= KEY
        && has(u8::is_ascii_uppercase)
        && has(u8::is_ascii_lowercase)
        && has(u8::is_ascii_digit);
    is_mixed || (word.len() >= HASH && is_hex(word.bytes()))
}

#[cfg(test)]
mod tests {
    use allmedia_extract::util::new_media;

    use super::*;

    #[test]
    fn names_that_say_nothing() {
        for name in [
            "master.m3u8",
            "Master.M3U8",
            "playlist",
            "index-v1-a1.m3u8",
            "index_720p.m3u8",
            "chunklist_w1804289383.m3u8",
            "manifest.mpd",
            "videoplayback",
            "videoplayback.mp4",
            "video.mp4",
            "video.mp4.m3u8",
            "stream2.mp4",
            "1280x720.mp4",
            "1080.mp4",
            "184467.mp4",
            "download",
            "d41d8cd98f00b204e9800998ecf8427e.mp4",
            "3f2504e0-4f89-11d3-9a0c-0305e82c3301.mp4",
            "3f2504e04f8911d39a0c_720p.mp4",
            "aB3dE5fG7hJ9kL1mN.mp4",
            "...",
            "",
        ] {
            assert!(says_nothing(name), "{name}");
        }
    }

    #[test]
    fn names_that_say_something() {
        for name in [
            "Big_Buck_Bunny.m3u8",
            "big-buck-bunny-1080p.mp4",
            "talk.mp4",
            "video of the talk.mp4",
            "accede.mp4",
            "Übung.mp4",
            "講演.mp4",
            "report 2026.pdf",
            "file.bin of mine",
        ] {
            assert!(!says_nothing(name), "{name}");
        }
    }

    #[test]
    fn a_title_takes_the_place_of_a_name_that_says_nothing() {
        let title = PageTitle::new("A talk: part 1/2");
        let instead = |name| title.instead_of(name);
        let is = |name: &str| Some(name.to_owned());
        assert_eq!(instead("videoplayback.mp4"), is("A talk_ part 1_2.mp4"));
        assert_eq!(instead("videoplayback"), is("A talk_ part 1_2"));
        assert_eq!(instead("lecture.mp4"), None);
        assert_eq!(PageTitle::new("...").instead_of("video.mp4"), None);
        // One that has the ending already.
        let title = PageTitle::new("talk.MP4");
        assert_eq!(title.instead_of("video.mp4"), is("talk.mp4"));
    }

    #[test]
    fn a_title_takes_the_place_of_one_that_is_none() {
        for (link, id, own, gives_way) in [
            // Files, known by the end of their address.
            ("https://cdn.example/v/7.mp4", "7", "7", true),
            (
                "https://cdn.example/v/harbour.mp4",
                "harbour",
                "harbour",
                false,
            ),
            // What a link of another host led to.
            ("https://sho.rt/abc", "videoplayback", "videoplayback", true),
            ("https://sho.rt/abc", "harbour", "harbour", false),
            ("https://sho.rt/abc", "cdn.example", "sho.rt", true),
            // Pages without a title.
            ("https://site.example/", "/a.mp4", "site.example", true),
            ("https://site.example/watch/7", "/a.mp4", "7", true),
            ("https://site.example/watch/7", "/a.mp4", " ", true),
            // One of several videos there.
            ("https://site.example/w/8", "/a.mp4", "8 (2)", true),
            (
                "https://site.example/w/8/",
                "/a.mp4",
                "site.example (2)",
                true,
            ),
            (
                "https://site.example/w/",
                "/a.mp4",
                "site.example (12)",
                true,
            ),
            ("https://site.example/w/8", "/a.mp4", "(2)", false),
            ("https://site.example/w/8", "/a.mp4", "8 (two)", false),
            ("https://site.example/w/8", "/a.mp4", "8 ()", false),
            ("https://site.example/w/8", "/a.mp4", "1984 (2)", false),
            (
                "https://site.example/w/harbour",
                "/a.mp4",
                "harbour (2)",
                false,
            ),
            // A file with such a name of its own.
            ("https://cdn.example/v/7%20(2).mp4", "7 (2)", "7 (2)", true),
            // And with one that an address could have as well.
            ("https://site.example/watch/7", "/a.mp4", "1984", false),
            ("https://site.example/watch/7", "/a.mp4", "Live", false),
            (
                "https://site.example/watch/7",
                "/a.mp4",
                "other.example",
                false,
            ),
        ] {
            let url = Url::parse(link).expect("url");
            let mut info = new_media("generic", id, own, url, vec![]);
            PageTitle::new("A talk").put_on(&mut info);
            let want = if gives_way { "A talk" } else { own };
            assert_eq!(info.title, want, "{link} {own}");
        }
    }

    #[test]
    fn a_name_before_the_link_was_looked_at() {
        let title = PageTitle::new("A talk: part 1/2");
        for (end, with, without) in [
            (
                Some("master.m3u8"),
                "A talk_ part 1_2.mp4",
                Some("master.mp4"),
            ),
            (Some("Harbour.M3U8"), "Harbour.mp4", Some("Harbour.mp4")),
            (
                Some("manifest.mpd"),
                "A talk_ part 1_2.mp4",
                Some("manifest.mp4"),
            ),
            (Some("7.webm"), "A talk_ part 1_2.webm", Some("7.webm")),
            (Some("report.pdf"), "report.pdf", Some("report.pdf")),
            (
                Some("videoplayback"),
                "A talk_ part 1_2",
                Some("videoplayback"),
            ),
            (None, "A talk_ part 1_2", None),
        ] {
            assert_eq!(likely(Some(&title), end).as_deref(), Some(with), "{end:?}");
            assert_eq!(likely(None, end).as_deref(), without, "{end:?}");
        }
    }

    #[test]
    fn a_title_is_one_line() {
        let line = |title| in_one_line(title);
        assert_eq!(line(" A\ttalk\r\n(live) "), Some("A talk (live)".into()));
        assert_eq!(line("A\u{0}B"), Some("A B".into()));
        assert_eq!(line(" \n "), None);
    }

    #[test]
    fn links_without_an_end() {
        let of = |link: &str| says_nothing_of(&Url::parse(link).expect("url"));
        assert!(of("https://cdn.example/"));
        assert!(of("https://cdn.example/clips/master.m3u8?token=talk"));
        assert!(!of("https://cdn.example/clips/talk/"));
    }
}
