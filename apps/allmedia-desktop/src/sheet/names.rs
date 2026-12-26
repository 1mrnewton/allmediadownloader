//! The names of files, for the formats of which the page says nothing else.
//! They stand under each other in a narrow column (§5.10), so what tells one
//! from the next has to be in sight.

use std::{borrow::Cow, cell::OnceCell};

use allmedia_core::{Format, Protocol, Url};
use gpui::SharedString;

use super::offer::one_line;

/// Says whether a text fits.
type Fits<'a> = &'a dyn Fn(&str) -> bool;

/// Stands for what was left out of a name.
const LEFT_OUT: &str = "…";

/// The names that are shown in one column because their formats look alike.
#[derive(Debug)]
pub(crate) struct Names {
    whole: Vec<SharedString>,
    /// In the same order, as much of each as there is room for. The column
    /// has one width as long as the sheet is open.
    short: OnceCell<Vec<String>>,
}

impl PartialEq for Names {
    fn eq(&self, other: &Self) -> bool {
        self.whole == other.whole
    }
}

impl Names {
    /// Of the files at these links.
    pub(super) fn of(links: &[&Url]) -> Self {
        let names: Vec<Cow<str>> = (0..links.len()).map(|at| telling(links, at)).collect();
        Self::new(&names)
    }

    /// From the names as the links have them.
    fn new(raw: &[Cow<str>]) -> Self {
        let read: Vec<SharedString> = raw.iter().map(|raw| readable(raw)).collect();
        // Two links that differ only in how they write a name.
        let is_blurred = |at: usize| {
            let mut others = raw.iter().zip(&read);
            others.any(|(raw_other, other)| *raw_other != raw[at] && *other == read[at])
        };
        let whole = read.iter().enumerate().map(|(at, name)| {
            if is_blurred(at) {
                raw[at].clone().into_owned().into()
            } else {
                name.clone()
            }
        });
        Self {
            whole: whole.collect(),
            short: OnceCell::new(),
        }
    }

    pub(super) fn whole(&self) -> &[SharedString] {
        &self.whole
    }

    /// All of them, as they were drawn.
    #[cfg(test)]
    pub(super) fn drawn(&self) -> &[String] {
        self.short.get().map_or(&[], Vec::as_slice)
    }

    /// One of them, as it is shown.
    pub(super) fn short(&self, name: &str, fits: Fits) -> String {
        let short = self.short.get_or_init(|| short_names(&self.whole, fits));
        let at = self.whole.iter().position(|whole| whole == name);
        at.map_or_else(|| name.to_owned(), |at| short[at].clone())
    }
}

/// Whether the link ends in the name of a file. That of a stream's playlist
/// tells nothing.
pub(super) fn has_file_name(format: &Format) -> bool {
    format.protocol == Protocol::Http && end(path(&format.url), 1).contains('.')
}

/// The name of the file at one of these links, behind as many of its folders
/// as it takes to tell it from the others: "talk.mp4", or "hd/talk.mp4" beside
/// "sd/talk.mp4". Where another server has the same path, all of it behind the
/// server's name. What comes after a path is left out: it may be a key, and
/// not for everybody's eyes.
fn telling<'a>(links: &[&'a Url], at: usize) -> Cow<'a, str> {
    let (link, own) = (links[at], path(links[at]));
    let is_elsewhere = |other: &&Url| path(other) == own && other.host() != link.host();
    if links.iter().any(is_elsewhere) {
        return format!("{}/{own}", link.host_str().unwrap_or_default()).into();
    }
    let paths = links.iter().map(|link| path(link));
    let others: Vec<&str> = paths.filter(|path| *path != own).collect();
    let is_shared = |depth| {
        others
            .iter()
            .any(|other| end(other, depth) == end(own, depth))
    };
    let mut depth = 1;
    // Two paths that differ do so somewhere.
    while is_shared(depth) {
        depth += 1;
    }
    end(own, depth).into()
}

/// Without the `/` in front.
fn path(link: &Url) -> &str {
    let path = link.path();
    path.strip_prefix('/').unwrap_or(path)
}

/// The last parts of a path, as many as `depth`, or all there are.
fn end(path: &str, depth: usize) -> &str {
    let before = path.rmatch_indices('/').nth(depth - 1);
    before.map_or(path, |(at, _)| &path[at + 1..])
}

/// The name as people read it: "Talk one.mp4" for "Talk%20one.mp4". It stays
/// as the link has it when it is no text, or would not show all that is in it.
pub(super) fn readable(raw: &str) -> SharedString {
    let name = decoded(raw).and_then(|name| plain(&name));
    name.unwrap_or_else(|| raw.to_owned().into())
}

/// A text in one line. `None` when there is nothing in it, or something that
/// would not show.
pub(super) fn plain(text: &str) -> Option<SharedString> {
    let hides = |c: char| {
        c.is_control()
            || matches!(
                c,
                // They turn the text around, break the line or are not seen.
                // The joiners among them are part of several scripts.
                '\u{061C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{206F}' | '\u{FEFF}'
            )
    };
    (!text.contains(hides)).then(|| one_line(text)).flatten()
}

/// The text with each `%20` in it as the character it stands for.
pub(super) fn decoded(raw: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let [byte, after @ ..] = rest {
        let code = after.get(..2).filter(|_| *byte == b'%').and_then(|hex| {
            let is_hex = hex.iter().all(u8::is_ascii_hexdigit);
            u8::from_str_radix(str::from_utf8(hex).ok().filter(|_| is_hex)?, 16).ok()
        });
        bytes.push(code.unwrap_or(*byte));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8(bytes).ok()
}

/// The names, each as far as it `fits`. One that is too long loses its middle:
/// the end has the file type, and often the quality. That middle may be all
/// that tells it from another one. Then both begin where they differ, so two
/// different names never read the same.
fn short_names(names: &[SharedString], fits: Fits) -> Vec<String> {
    /// Names that differ in more places than this are numbered.
    const ROUNDS: usize = 8;
    let chars: Vec<Vec<char>> = names.iter().map(|name| name.chars().collect()).collect();
    let mut starts = vec![0; names.len()];
    let mut short: Vec<String> = chars.iter().map(|name| cut("", name, fits)).collect();
    for _ in 0..ROUNDS {
        // How much of its beginning each has in common with those that read
        // the same.
        let shared = |at: usize| {
            let alike = |other: &usize| short[at] == short[*other] && names[at] != names[*other];
            let others = (0..names.len()).filter(alike);
            others.map(|other| common(&chars[at], &chars[other])).min()
        };
        let shared: Vec<Option<usize>> = (0..names.len()).map(shared).collect();
        if shared.iter().all(Option::is_none) {
            return short;
        }
        for (at, shared) in shared.into_iter().enumerate() {
            let Some(shared) = shared else {
                continue;
            };
            // From the beginning of the word, unless that did not help.
            let word = word_start(&chars[at][..shared]);
            starts[at] = if word > starts[at] { word } else { shared };
            short[at] = cut(LEFT_OUT, &chars[at][starts[at]..], fits);
        }
    }
    let numbered = chars.iter().enumerate();
    numbered
        .map(|(at, name)| cut(&format!("{} · ", at + 1), name, fits))
        .collect()
}

fn common(one: &[char], other: &[char]) -> usize {
    one.iter().zip(other).take_while(|(a, b)| a == b).count()
}

/// Where the word begins that is not over at the end of `before`. The end
/// itself, if that is too far back.
fn word_start(before: &[char]) -> usize {
    const FAR: usize = 8;
    let word = before.iter().rev().take_while(|c| c.is_alphanumeric());
    let len = word.count();
    before.len() - if len <= FAR { len } else { 0 }
}

/// All of `name` behind `lead` when that `fits`, else as much of its beginning
/// and its end as does.
pub(super) fn cut(lead: &str, name: &[char], fits: Fits) -> String {
    let text = |part: &[char]| part.iter().collect::<String>();
    let whole = format!("{lead}{}", text(name));
    if fits(&whole) {
        return whole;
    }
    let with = |kept: usize| {
        // What was cut in front begins with what matters.
        let head = if lead.is_empty() {
            kept / 3
        } else {
            kept.div_ceil(2)
        };
        let (head, tail) = (&name[..head], &name[name.len() - (kept - head)..]);
        let (head, tail) = (text(head), text(tail));
        format!("{lead}{}{LEFT_OUT}{}", head.trim_end(), tail.trim_start())
    };
    // The most characters that fit, between those that do and those that
    // don't.
    let (mut fitting, mut too_many) = (0, name.len().max(1));
    while fitting + 1 < too_many {
        let half = fitting.midpoint(too_many);
        if fits(&with(half)) {
            fitting = half;
        } else {
            too_many = half;
        }
    }
    with(fitting)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As they are shown where so many characters fit.
    fn shown(names: &[&str], room: usize) -> Vec<String> {
        let names: Vec<SharedString> = names.iter().map(|name| readable(name)).collect();
        short_names(&names, &|line| line.chars().count() <= room)
    }

    #[test]
    fn a_name_reads_as_it_was_meant() {
        for (raw, name) in [
            ("talk.mp4", "talk.mp4"),
            ("Talk%20one.mp4", "Talk one.mp4"),
            ("%C6%90y%C9%9B%20Bm%20360p.mp4", "Ɛyɛ Bm 360p.mp4"),
            ("100%.mp4", "100%.mp4"),
            ("50%25%2f50.mp4", "50%/50.mp4"),
            // No text.
            ("%FF%FE.mp4", "%FF%FE.mp4"),
            // It would read "talk4pm.exe" the other way round.
            ("talk%E2%80%AEexe.mp4", "talk%E2%80%AEexe.mp4"),
            ("a%0Ab.mp4", "a%0Ab.mp4"),
            ("%", "%"),
            ("%+1.mp4", "%+1.mp4"),
        ] {
            assert_eq!(readable(raw), name, "{raw}");
        }
        // Two files, whatever a reader makes of their links.
        let names = Names::new(&["a%2Db.mp4", "a-b.mp4", "c%20d.mp4"].map(Cow::from));
        assert_eq!(names.whole(), ["a%2Db.mp4", "a-b.mp4", "c d.mp4"]);
    }

    #[test]
    fn files_of_one_name_are_told_apart_by_their_folders() {
        let named = |links: &[&str]| -> Vec<String> {
            let links: Vec<Url> = links.iter().map(|link| Url::parse(link).unwrap()).collect();
            let names = Names::of(&links.iter().collect::<Vec<_>>());
            names.whole().iter().map(ToString::to_string).collect()
        };
        for (links, names) in [
            // As many folders as it takes, and none where the name is enough.
            (
                [
                    "https://a.example/one/talk.mp4",
                    "https://a.example/two/talk.mp4",
                    "https://a.example/two/song.mp4",
                ],
                ["one/talk.mp4", "two/talk.mp4", "song.mp4"],
            ),
            (
                [
                    "https://a.example/hd/2026/talk.mp4",
                    "https://a.example/sd/2026/talk.mp4",
                    "https://a.example/talk.mp4",
                ],
                ["hd/2026/talk.mp4", "sd/2026/talk.mp4", "talk.mp4"],
            ),
            // Another server, and folders that read as they were meant.
            (
                [
                    "https://a.example/v/talk.mp4",
                    "https://b.example/v/talk.mp4",
                    "https://b.example/full%20size/talk.mp4",
                ],
                [
                    "a.example/v/talk.mp4",
                    "b.example/v/talk.mp4",
                    "full size/talk.mp4",
                ],
            ),
            // What may be a key is not shown, and one file is one file.
            (
                [
                    "https://a.example/v/talk.mp4?token=secret",
                    "https://a.example/v/talk.mp4?token=hidden",
                    "https://a.example/v/talk.mp4",
                ],
                ["talk.mp4"; 3],
            ),
        ] {
            assert_eq!(named(&links), names);
        }
        // In a narrow column the folder stays in sight.
        let folders = ["hd", "sd"].map(|folder| format!("{folder}/2026/a-talk-on-the-sea.mp4"));
        assert_eq!(
            shown(&folders.each_ref().map(String::as_str), 20),
            ["hd/202…n-the-sea.mp4", "sd/202…n-the-sea.mp4"]
        );
    }

    #[test]
    fn a_long_name_keeps_its_end() {
        assert_eq!(shown(&["talk.mp4"], 20), ["talk.mp4"]);
        assert_eq!(
            shown(&["the-talk-of-the-year-1080p.mp4"], 20),
            ["the-ta…ear-1080p.mp4"]
        );
        assert_eq!(
            shown(&["Ɛyɛ-asɛm-a-ɛyɛ-dɛ-paa-360p.mp4"], 20),
            ["Ɛyɛ-as…-paa-360p.mp4"]
        );
    }

    #[test]
    fn names_that_differ_in_the_middle_begin_there() {
        let talks = ["one", "two", "six"].map(|n| format!("talk-part-{n}-1080p-final.mp4"));
        let talks: Vec<&str> = talks.iter().map(String::as_str).collect();
        assert_eq!(
            shown(&talks, 20),
            [
                "…one-1080p-final.mp4",
                "…two-1080p-final.mp4",
                "…six-1080p-final.mp4"
            ]
        );
        assert_eq!(
            shown(&talks, 15),
            ["…one-108…al.mp4", "…two-108…al.mp4", "…six-108…al.mp4"]
        );
        // In two places: the first two differ in the second one alone.
        let names = [
            "a-long-talk-part-1-of-day-1-in-1080p-final.mp4",
            "a-long-talk-part-1-of-day-2-in-1080p-final.mp4",
            "a-long-talk-part-2-of-day-1-in-1080p-final.mp4",
        ];
        assert_eq!(
            shown(&names, 20),
            [
                "…1-in-1080…final.mp4",
                "…2-in-1080…final.mp4",
                "…2-of-day-…final.mp4"
            ]
        );
    }

    #[test]
    fn two_names_never_read_the_same() {
        let long = "x".repeat(60);
        let same = "talk in 1080p with a long name.mp4";
        let numbers: Vec<String> = (0..40)
            .map(|n| format!("lecture-{}-{}-recording-hd.mp4", n / 7, n % 7))
            .collect();
        let mut names: Vec<String> = vec![
            format!("{long}a{long}.mp4"),
            format!("{long}b{long}.mp4"),
            format!("{long}{long}.mp4"),
            format!("{long}a{long}.mp3"),
            "2 · talk.mp4".into(),
            "talk.mp4".into(),
            "…talk.mp4".into(),
            same.into(),
        ];
        names.extend(numbers);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for room in 0..80 {
            let shown = shown(&names, room);
            for (at, one) in shown.iter().enumerate() {
                assert!(!shown[..at].contains(one), "{one:?} twice in {room}");
                // Below that there is no room for a number and its signs.
                assert!(room < 8 || one.chars().count() <= room, "{one:?} in {room}");
            }
        }
        // The same name twice is two files that can't be told apart by it.
        let [one, two] = &shown(&[same, same], 20)[..] else {
            panic!("two names");
        };
        assert_eq!(one, two);
    }
}
