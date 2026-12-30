//! What a list calls the links of which it knows nothing else (§5.10.2). In a
//! shared folder they are all alike but for a part in the middle or in the
//! query, so each shows what tells it from the others.

use std::{borrow::Cow, collections::HashMap};

use allmedia_core::Url;
use gpui::SharedString;

use super::{
    names::{decoded, plain, readable},
    query,
};
use crate::format;

/// What some sites put behind the part that says which file it is:
/// ".../talk.mp4/file".
const SAYS_NOTHING: [&str; 3] = ["file", "view", "download"];

/// What may be shown of a link: not its login, nor what comes after its `?` or
/// `#`. They may be a key, and not for everybody's eyes.
pub(super) fn bare(link: &Url) -> String {
    let mut link = link.clone();
    // These fail for a link that can't have a login.
    let _ = link.set_username("");
    let _ = link.set_password(None);
    link.set_query(None);
    link.set_fragment(None);
    let parts = without_logins(link.as_str());
    let parts = parts.split('/').map(|part| match decoded(part) {
        // Another link, encoded with all it has.
        Some(inner) if inner.contains("://") => {
            bare_text(&inner).map_or(Cow::Borrowed("…"), |inner| inner.to_string().into())
        }
        _ => Cow::Borrowed(part),
    });
    parts.collect::<Vec<_>>().join("/")
}

/// The same for a text that may be a link: any other is shown as it is, and a
/// `#` or an `@` in it is no more than that. `None` when nothing is left of it
/// that can be read.
pub(super) fn bare_text(text: &str) -> Option<SharedString> {
    let Some(link) = as_link(text) else {
        return plain(text);
    };
    let end = link.find(['?', '#']).unwrap_or(link.len());
    plain(&without_logins(&link[..end]))
}

/// The text if it is a link, also one that was encoded once more on its way
/// into another.
fn as_link(text: &str) -> Option<Cow<'_, str>> {
    const DEEPEST: usize = 3;
    let mut text = Cow::Borrowed(text);
    for _ in 0..DEEPEST {
        if is_link(&text) {
            return Some(text);
        }
        text = Cow::Owned(decoded(&text).filter(|inner| *inner != text)?);
    }
    None
}

/// Whether this is a link, with its scheme or without, or has what only a link
/// has and nobody is to see: a login, or a query of its own.
fn is_link(text: &str) -> bool {
    let has_login = |word: &str| {
        let login = word.split_once('@').map(|(login, _)| login);
        login.is_some_and(|login| login.contains(':'))
    };
    let has_query = |word: &str| {
        let query = word.split_once('?').map(|(_, query)| query);
        query.is_some_and(|query| query.contains('='))
    };
    let mut words = text.split_whitespace();
    text.contains("://")
        || text.starts_with('/')
        || words.any(|word| has_login(word) || has_query(word))
}

/// A link without the login of another one in its path:
/// ".../2026/https://ama:secret@a.example/talk".
fn without_logins(link: &str) -> String {
    let mut is_host = true;
    let parts = link.split('/').map(|part| {
        let shown = if is_host {
            part.rsplit('@').next().unwrap_or(part)
        } else {
            part
        };
        // Between a scheme and its host there is nothing but slashes.
        if !part.is_empty() {
            is_host = part.ends_with(':');
        }
        shown
    });
    parts.collect::<Vec<_>>().join("/")
}

pub(super) struct Title {
    pub(super) short: SharedString,
    /// The link without its scheme, for the tooltip. Its login is not even in
    /// here, nor is its query, but for what tells it from the others: they may
    /// be a key.
    pub(super) whole: SharedString,
}

/// The titles of these links, in their order. Two are the same only when the
/// links differ in nothing that may be shown.
pub(super) fn titles(links: &[&Url]) -> Vec<Title> {
    /// Of two that look the same up to here, the whole links are shown.
    const DEEPEST: usize = 8;
    let links = read(links);
    let mut short: Vec<String> = links.iter().map(|link| link.short(1)).collect();
    for depth in 2..=DEEPEST {
        for at in alike(&links, &short) {
            short[at] = links[at].short(depth);
        }
    }
    for at in alike(&links, &short) {
        short[at].clone_from(&links[at].whole);
    }
    let both = short.into_iter().zip(links);
    let titles = both.map(|(short, link)| Title {
        short: short.into(),
        whole: link.whole.into(),
    });
    titles.collect()
}

/// The links, each with as much of its query as tells it from the others to
/// the same page.
fn read(urls: &[&Url]) -> Vec<Link> {
    let mut links: Vec<Link> = urls.iter().map(|url| Link::of(url)).collect();
    let mut pages: HashMap<String, Vec<usize>> = HashMap::new();
    for (at, link) in links.iter().enumerate() {
        pages.entry(link.whole.clone()).or_default().push(at);
    }
    for places in pages.into_values().filter(|places| places.len() > 1) {
        let same: Vec<&Url> = places.iter().map(|at| urls[*at]).collect();
        for (at, told) in places.into_iter().zip(query::telling(&same)) {
            links[at].whole.push_str(&told);
            links[at].query = told;
        }
    }
    links
}

/// The places of those that read like another one and lead elsewhere. A list
/// can have thousands, so not each is compared with each.
fn alike(links: &[Link], short: &[String]) -> Vec<usize> {
    let mut seen: HashMap<&str, (&str, bool)> = HashMap::with_capacity(short.len());
    for (link, short) in links.iter().zip(short) {
        let (first, is_shared) = seen.entry(short).or_insert((&link.whole, false));
        *is_shared |= *first != link.whole;
    }
    let places = 0..short.len();
    places.filter(|at| seen[short[*at].as_str()].1).collect()
}

struct Link {
    host: String,
    /// The parts of its path, up to the one that says which file it is.
    parts: Vec<String>,
    /// Whether the last of them is the name of a file.
    is_named: bool,
    /// What is shown of its query: "?v=1", or nothing.
    query: String,
    whole: String,
}

impl Link {
    fn of(link: &Url) -> Self {
        let bare = bare(link);
        let whole = bare.split_once("://").map_or(&*bare, |(_, rest)| rest);
        let whole = whole.strip_prefix("www.").unwrap_or(whole);
        let whole = whole.trim_end_matches('/').to_owned();
        let mut parts = whole.split('/').filter(|part| !part.is_empty());
        let first = parts.next().unwrap_or_default();
        let host = format::host(&bare).unwrap_or_else(|| first.to_owned());
        let mut parts: Vec<String> = parts.map(str::to_owned).collect();
        if parts.len() > 1 && parts.last().is_some_and(|last| says_nothing(last)) {
            parts.pop();
        }
        Self {
            host,
            is_named: parts.last().is_some_and(|last| is_file_name(last)),
            parts,
            query: String::new(),
            whole,
        }
    }

    /// The last parts of its path, as many as `depth`, and its query. The name
    /// of a file says enough alone, and anything else stands behind its site.
    fn short(&self, depth: usize) -> String {
        let from = self.parts.len().saturating_sub(depth);
        let end = readable(&self.parts[from..].join("/"));
        let (host, query) = (&self.host, &self.query);
        if self.is_named && depth <= self.parts.len() {
            format!("{end}{query}")
        } else if end.is_empty() {
            format!("{host}{query}")
        } else if from == 0 {
            format!("{host}/{end}{query}")
        } else {
            format!("{host}/…/{end}{query}")
        }
    }
}

fn says_nothing(part: &str) -> bool {
    SAYS_NOTHING.contains(&part)
}

/// Whether this ends as the names of files do: ".mp4" and ".7z", but not the
/// ".2" of a version.
fn is_file_name(part: &str) -> bool {
    part.rsplit_once('.').is_some_and(|(name, ext)| {
        !name.is_empty()
            && ext.len() <= 8
            && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && ext.bytes().any(|byte| byte.is_ascii_alphabetic())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// The titles and the tooltips.
    fn shown(links: &[&str]) -> Vec<(String, String)> {
        let links: Vec<Url> = links.iter().map(|link| Url::parse(link).unwrap()).collect();
        let titles = titles(&links.iter().collect::<Vec<_>>());
        let titles = titles.into_iter();
        titles
            .map(|title| (title.short.into(), title.whole.into()))
            .collect()
    }

    fn short(links: &[&str]) -> Vec<String> {
        shown(links).into_iter().map(|(short, _)| short).collect()
    }

    #[test]
    fn the_files_of_a_shared_folder_are_told_apart() {
        let ids = ["1SampleOneSampleOneSampleOne00001", "1SampleTwo00002"];
        let links = [
            format!(
                "https://drive.google.com/file/d/{}/view?usp=drive_web",
                ids[0]
            ),
            format!(
                "https://drive.google.com/file/d/{}/view?resourcekey=0-hunter2",
                ids[1]
            ),
        ];
        let titles = shown(&links.each_ref().map(String::as_str));
        for ((short, whole), id) in titles.iter().zip(ids) {
            assert_eq!(*short, format!("drive.google.com/…/{id}"));
            assert_eq!(*whole, format!("drive.google.com/file/d/{id}/view"));
        }

        // Here the link has the name of the file.
        let titles = shown(&[
            "https://www.mediafire.com/file/abcdef12345ghij/Notes_%26_drafts_%28final%29.tar.gz/file",
            "https://www.mediafire.com/file/bcdef12345fghij/locked.zip/file",
            "https://www.mediafire.com/file/cdef12345efghij/7.txt/file",
        ]);
        let short: Vec<_> = titles.iter().map(|(short, _)| short.as_str()).collect();
        assert_eq!(
            short,
            ["Notes_&_drafts_(final).tar.gz", "locked.zip", "7.txt"]
        );
        assert_eq!(
            titles[1].1,
            "mediafire.com/file/bcdef12345fghij/locked.zip/file"
        );
    }

    #[test]
    fn a_query_tells_apart_what_a_path_does_not() {
        // As OneDrive's own page links to the files of a shared folder.
        const DRIVE: &str = "0123456789ABCDEF";
        let ids = [
            "s00000000000000000000000000000002",
            "s00000000000000000000000000000003",
            "7",
        ];
        for key in [
            "redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFhYmM%3D",
            "authkey=hunter2",
        ] {
            let links = ids.map(|id| {
                format!("https://onedrive.live.com/?cid={DRIVE}&id={DRIVE}%21{id}&{key}")
            });
            let titles = shown(&links.each_ref().map(String::as_str));
            for ((short, whole), id) in titles.iter().zip(ids) {
                assert_eq!(*short, format!("onedrive.live.com?id={DRIVE}!{id}"));
                assert_eq!(whole, short);
            }
        }

        // A title in it is not cut as a link would be.
        let titles = ["Track%20%231", "Track%20%232", "Sun"];
        let links = titles.map(|title| format!("https://a.example/song?t={title}&sid=hunter2"));
        assert_eq!(
            short(&links.each_ref().map(String::as_str)),
            [
                "a.example/song?t=Track #1",
                "a.example/song?t=Track #2",
                "a.example/song?t=Sun"
            ]
        );

        // Only those that need it show it, and a file still has its name.
        assert_eq!(
            shown(&[
                "https://www.video.example/watch?v=one&t=5",
                "https://www.video.example/watch?v=two&t=5",
                "https://video.example/about?v=three",
                "https://a.example/hd/get.php?file=1",
                "https://a.example/hd/get.php?file=2",
                "https://a.example/sd/get.php?file=1",
            ]),
            [
                ("video.example/watch?v=one", "video.example/watch?v=one"),
                ("video.example/watch?v=two", "video.example/watch?v=two"),
                ("video.example/about", "video.example/about"),
                ("get.php?file=1", "a.example/hd/get.php?file=1"),
                ("get.php?file=2", "a.example/hd/get.php?file=2"),
                ("get.php", "a.example/sd/get.php"),
            ]
            .map(|(short, whole)| (short.to_owned(), whole.to_owned()))
        );
    }

    #[test]
    fn a_link_shows_as_much_as_it_takes() {
        for (links, titles) in [
            // A file by its name, a page behind its site.
            (
                [
                    "https://a.example/one/Talk%20one.mp4",
                    "https://www.b.example/watch/2",
                ],
                ["Talk one.mp4", "b.example/…/2"],
            ),
            (
                [
                    "https://player.vimeo.com/video/1",
                    "https://youtube.com/embed/jNQXAC9IVRw",
                ],
                ["player.vimeo.com/…/1", "youtube.com/…/jNQXAC9IVRw"],
            ),
            (
                ["https://a.example/", "https://a.example/2"],
                ["a.example", "a.example/2"],
            ),
            // As many folders as it takes.
            (
                [
                    "https://a.example/one/talk.mp4",
                    "https://a.example/two/talk.mp4",
                ],
                ["one/talk.mp4", "two/talk.mp4"],
            ),
            (
                ["https://a.example/v/1/clip", "https://a.example/v/2/clip"],
                ["a.example/…/1/clip", "a.example/…/2/clip"],
            ),
            (
                ["https://a.example/talk.mp4", "https://b.example/talk.mp4"],
                ["a.example/talk.mp4", "b.example/talk.mp4"],
            ),
            (
                [
                    "https://a.example/talk.mp4",
                    "https://a.example/hd/talk.mp4",
                ],
                ["a.example/talk.mp4", "hd/talk.mp4"],
            ),
            // What was left out, or reads the same, comes back.
            (
                ["https://a.example/7/view", "https://a.example/7/download"],
                ["a.example/7/view", "a.example/7/download"],
            ),
            (
                ["https://a.example/a%2Db.mp4", "https://a.example/a-b.mp4"],
                ["a.example/a%2Db.mp4", "a.example/a-b.mp4"],
            ),
            (
                [
                    "https://a.example:81/talk.mp4",
                    "https://a.example:82/talk.mp4",
                ],
                ["a.example:81/talk.mp4", "a.example:82/talk.mp4"],
            ),
            // Not a file, but a version.
            (
                [
                    "https://a.example/tags/v1.2",
                    "https://a.example/tags/.hidden",
                ],
                ["a.example/…/v1.2", "a.example/…/.hidden"],
            ),
        ] {
            assert_eq!(short(&links), titles);
        }
        let deep = |last: &str| format!("https://a.example/{last}/1/2/3/4/5/6/7/8/9/talk.mp4");
        let [one, two] = ["one", "two"].map(deep);
        assert_eq!(
            short(&[&one, &two]),
            [&one, &two].map(|link| link.trim_start_matches("https://"))
        );
    }

    #[test]
    fn a_port_and_an_at_are_no_login() {
        let titles = shown(&[
            "https://media.example:8443/@ann/one.mp4",
            "https://media.example:8443/@ann/two.mp4",
            "https://cdn.example/three.mp4?t=1:2&by=a@b",
            "https://cdn.example/four.mp4?t=1:2&by=a@b",
            "https://cdn.bsky.app/img/feed_fullsize/plain/did:plc:abc/bafkone@jpeg",
            "https://bob:hunter2@media.example:8443/@bob/",
        ]);
        assert_eq!(
            titles,
            [
                ("one.mp4", "media.example:8443/@ann/one.mp4"),
                ("two.mp4", "media.example:8443/@ann/two.mp4"),
                ("three.mp4", "cdn.example/three.mp4"),
                ("four.mp4", "cdn.example/four.mp4"),
                (
                    "cdn.bsky.app/…/bafkone@jpeg",
                    "cdn.bsky.app/img/feed_fullsize/plain/did:plc:abc/bafkone@jpeg"
                ),
                ("media.example/@bob", "media.example:8443/@bob"),
            ]
            .map(|(short, whole)| (short.to_owned(), whole.to_owned()))
        );
    }

    #[test]
    fn a_link_in_a_path_loses_its_login_too() {
        for (link, bare_link) in [
            (
                "https://a.example/2026/https://bob:hunter2@b.example/@ann/talk?key=hunter2",
                "https://a.example/2026/https://b.example/@ann/talk",
            ),
            (
                "https://a.example/https:/hunter2@b.example:81/talk",
                "https://a.example/https:/b.example:81/talk",
            ),
            (
                "https://a.example/get/https%3A%2F%2Fbob%3Ahunter2%40b.example%2Ftalk%3Fkey=hunter2/hd",
                "https://a.example/get/https://b.example/talk/hd",
            ),
            (
                "https://a.example/100%25/one%2Ftwo",
                "https://a.example/100%25/one%2Ftwo",
            ),
            ("https://bob:hunter2@[::1]:81/", "https://[::1]:81/"),
            ("magnet:?xt=urn:btih:hunter2", "magnet:"),
        ] {
            assert_eq!(bare(&Url::parse(link).unwrap()), bare_link);
        }
    }

    #[test]
    fn only_a_link_is_cut_as_one() {
        for (text, shown) in [
            ("Track #1", "Track #1"),
            ("Who? Me", "Who? Me"),
            ("ama@home", "ama@home"),
            ("1:2", "1:2"),
            ("100%", "100%"),
            ("100%25", "100%25"),
            // With a scheme, without one, and a path on the same site.
            (
                "https://bob:hunter2@a.example/1?key=hunter2",
                "https://a.example/1",
            ),
            ("//bob:hunter2@a.example/1#hunter2", "//a.example/1"),
            ("/watch?key=hunter2", "/watch"),
            // Of no scheme, and with what only a link has.
            ("bob:hunter2@a.example/1", "a.example/1"),
            ("play.php?key=hunter2", "play.php"),
            // Encoded as often as it was handed on.
            (
                "https%3A%2F%2Fbob%3Ahunter2%40a.example%2F1%3Fkey%3Dhunter2",
                "https://a.example/1",
            ),
            (
                "https%253A%252F%252Fa.example%252F1%253Fkey%253Dhunter2",
                "https://a.example/1",
            ),
        ] {
            assert_eq!(bare_text(text), Some(shown.into()), "{text}");
        }
    }

    #[test]
    fn what_may_be_a_key_is_in_neither() {
        let titles = shown(&[
            "https://bob:hunter2@cdn.example/f/one.mp4?token=hunter2",
            "https://bob:hunter2@cdn.example/f/two.mp4#hunter2",
            // They differ in nothing that may be shown.
            "https://a.example/talk?authkey=hunter2",
            "https://a.example/talk?authkey=hunter3",
        ]);
        assert_eq!(
            titles,
            [
                ("one.mp4", "cdn.example/f/one.mp4"),
                ("two.mp4", "cdn.example/f/two.mp4"),
                ("a.example/talk", "a.example/talk"),
                ("a.example/talk", "a.example/talk"),
            ]
            .map(|(short, whole)| (short.to_owned(), whole.to_owned()))
        );
    }

    #[test]
    fn no_two_of_a_long_list_are_the_same() {
        // All of one name, in folders of one name, on two sites.
        let links = (0..10_000).map(|n| {
            let (site, folder) = (n % 2, n / 2);
            format!("https://{site}.example/{folder}/disc/audio/track.flac")
        });
        let links: Vec<String> = links.collect();
        let titles = short(&links.iter().map(String::as_str).collect::<Vec<_>>());
        let apart: HashSet<&String> = titles.iter().collect();
        assert_eq!(apart.len(), links.len());
        assert_eq!(titles[3], "1.example/1/disc/audio/track.flac");

        // All on one page.
        let links = (0..10_000).map(|n| format!("https://a.example/watch?list=7&v={n}&n={n}"));
        let links: Vec<String> = links.collect();
        let titles = short(&links.iter().map(String::as_str).collect::<Vec<_>>());
        let apart: HashSet<&String> = titles.iter().collect();
        assert_eq!(apart.len(), links.len());
        assert_eq!(titles[3], "a.example/watch?v=3");
    }
}
