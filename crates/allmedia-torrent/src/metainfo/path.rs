//! File names from a torrent are input from a stranger. This module decides
//! which are refused and how the rest become names that are safe on disk.

use std::collections::HashMap;

use super::error::PathProblem;

/// One name read from a torrent: the torrent's own, or one part of the path
/// of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Name {
    /// The name for showing to people, and what [`check_part`] looks at.
    pub(crate) shown: String,
    /// The name to hand to [`safe_part`] instead of `shown`, if the bytes
    /// were not UTF-8.
    pub(crate) escaped: Option<String>,
}

impl Name {
    /// Reads a name from the bytes a torrent holds.
    ///
    /// Bytes that are UTF-8, as BEP 3 asks, are the name. Others come from a
    /// torrent made in an older encoding, which this crate has no tables to
    /// read, and become two names.
    ///
    /// The one to show has U+FFFD for every byte that is not UTF-8, and for
    /// every `\` as well: 0x5C is the second byte of many characters in
    /// Shift-JIS, GBK and Big5, so next to undecodable bytes it is taken for
    /// half a character and never for a separator. (`/` is not a byte of any
    /// character in those encodings and stays what it is.)
    ///
    /// The one for the disk must not lose anything, or two files whose names
    /// differ only in such bytes would become one. It keeps what is plain
    /// and writes every other byte as `%XX`: the bytes that are not UTF-8,
    /// `%` itself, and all that [`safe_part`] would drop or turn into a `_`
    /// that might already be there (the characters that set the direction of
    /// text, those a disk cannot hold, dots and spaces at the end, the first
    /// letter of a device name). Different bytes always give different names,
    /// and `safe_part` leaves them as they are.
    pub(crate) fn read(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self {
                shown: text.to_owned(),
                escaped: None,
            },
            Err(_) => Self {
                shown: String::from_utf8_lossy(bytes).replace('\\', "\u{fffd}"),
                escaped: Some(escape(bytes)),
            },
        }
    }
}

/// The disk form of a name that is not UTF-8: see [`Name::read`].
fn escape(bytes: &[u8]) -> String {
    /// Adds every byte of `text` to `name` as `%XX`.
    fn push(name: &mut String, text: &[u8]) {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        for byte in text {
            name.push('%');
            name.push(char::from(HEX[usize::from(byte >> 4)]));
            name.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
    }

    let mut name = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            if character == '%' || is_unsafe(character) || sets_direction(character) {
                push(&mut name, character.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                name.push(character);
            }
        }
        push(&mut name, chunk.invalid());
    }

    let end = name.split_off(name.trim_end_matches(['.', ' ']).len());
    push(&mut name, end.as_bytes());
    if is_device_name(&name) {
        let mut characters = name.chars();
        let mut escaped = String::with_capacity(name.len() + 2);
        if let Some(first) = characters.next() {
            push(&mut escaped, first.encode_utf8(&mut [0; 4]).as_bytes());
        }
        escaped.push_str(characters.as_str());
        name = escaped;
    }
    name
}

/// Checks one part of a path (a folder or file name) as the torrent gives it.
///
/// `first` and `last` say where the part stands in its path; they only pick
/// the better error for an absolute path.
///
/// Refused outright, because no honest torrent has them and each is a way to
/// leave the download folder or to name something that is not a file: an
/// empty part, `.`, `..`, a `/` or `\` inside a part (a `\` is an ordinary
/// character on Unix but a separator on Windows, and a torrent must mean the
/// same on both), a drive (`C:`), and a NUL byte.
///
/// The part is the shown form of a [`Name`], in which a `\` that stood next
/// to bytes that are not UTF-8 is no longer there.
pub(crate) fn check_part(part: &str, first: bool, last: bool) -> Result<(), PathProblem> {
    if part.is_empty() {
        // What "/etc/passwd" looks like once split at its separators.
        return Err(if first && !last {
            PathProblem::Absolute
        } else {
            PathProblem::Empty
        });
    }
    if part == "." {
        return Err(PathProblem::CurrentDir);
    }
    if part == ".." {
        return Err(PathProblem::ParentDir);
    }
    let bytes = part.as_bytes();
    let is_separator = |byte: &u8| matches!(byte, b'/' | b'\\');
    if is_separator(&bytes[0]) {
        return Err(PathProblem::Absolute);
    }
    // "C:" alone or "C:\Windows": a drive on Windows. A longer name that
    // merely starts like one ("C:file", "V: the film") is let through here
    // and loses its colon when it is made safe for the disk.
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_none_or(is_separator)
    {
        return Err(PathProblem::Absolute);
    }
    if bytes.iter().any(is_separator) {
        return Err(PathProblem::Separator);
    }
    if bytes.contains(&0) {
        return Err(PathProblem::Nul);
    }
    Ok(())
}

/// Turns a part that passed [`check_part`] into a name that is a plain file
/// or folder name on every system, Windows included, so that a torrent lands
/// on the same paths wherever it is downloaded.
///
/// Changed, each to `_`: control characters and `< > : " / \ | ? *`, and
/// dots and spaces at the end of the name (Windows drops those, which would
/// turn `name.` into `name` and `.. ` into `..`). A name Windows reserves for
/// a device (`CON`, `NUL`, `COM1`, `nul.txt`, ...) gets a `_` in front.
///
/// Dropped: the characters that only set the direction of text. They are not
/// seen, and they can show a name in another order than it has: a program as
/// `photoexe.jpg`. They go first, so that nothing hides behind them, neither
/// a dot at the end nor the name of a device. A name of nothing else becomes
/// `_`.
///
/// Nothing but `part` decides the result, so a download that is resumed finds
/// its files. Two names of one folder can become the same, and
/// [`PathTree::add_file`] is there to notice.
pub(crate) fn safe_part(part: &str) -> String {
    let mut name: String = part
        .chars()
        .filter(|character| !sets_direction(*character))
        .map(|character| if is_unsafe(character) { '_' } else { character })
        .collect();
    if name.is_empty() {
        name.push('_');
    }
    let kept = name.trim_end_matches(['.', ' ']).len();
    let dropped = name.len() - kept;
    name.truncate(kept);
    name.extend(std::iter::repeat_n('_', dropped));
    if is_device_name(&name) {
        name.insert(0, '_');
    }
    name
}

fn is_unsafe(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
        )
}

/// The invisible characters that change the direction of the text around them:
/// marks, embeddings, overrides and isolates. The joiners next to them in
/// Unicode are not among them: emoji and several scripts are written with
/// those.
///
/// `sets_direction` in `allmedia-engine` (`probe.rs`) has the same list, for
/// the names of all other downloads. This crate does without the engine, so a
/// change there has to be made here as well.
fn sets_direction(character: char) -> bool {
    matches!(
        character,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// True for the names Windows gives to devices, with or without an extension
/// and in any letter case.
///
/// `is_device_name` in `allmedia-engine` (`probe.rs`) has the same rule, for
/// the names of all other downloads. This crate does without the engine, so a
/// change here has to be made there as well, and in the list of names that the
/// tests of both have.
fn is_device_name(name: &str) -> bool {
    const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if DEVICES
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return true;
    }
    // COM and LPT with one digit, which may be a superscript.
    let Some((port, number)) = stem.split_at_checked(3) else {
        return false;
    };
    let mut number = number.chars();
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && matches!(
            (number.next(), number.next()),
            (Some(digit), None) if digit.is_ascii_digit() || matches!(digit, '¹' | '²' | '³')
        )
}

/// The files of one torrent as a tree of names, to find two files that
/// would land on the same path and a file that stands where another file
/// needs a folder.
///
/// Every part of every path is stored once, so the memory used follows the
/// size of the torrent and not the depth of its paths.
#[derive(Debug)]
pub(crate) struct PathTree {
    /// Node 0 is the root folder.
    nodes: Vec<Node>,
}

#[derive(Debug, Default)]
struct Node {
    is_file: bool,
    /// Name to node, for a folder.
    children: HashMap<String, usize>,
}

impl PathTree {
    pub(crate) fn new() -> Self {
        Self {
            nodes: vec![Node::default()],
        }
    }

    /// Adds a file. False if its path is taken: by another file, by a folder,
    /// or because one of its folders is already a file. An empty path is
    /// never free.
    pub(crate) fn add_file(&mut self, parts: &[String]) -> bool {
        let Some((file, folders)) = parts.split_last() else {
            return false;
        };
        let mut node = 0;
        for folder in folders {
            node = match self.nodes[node].children.get(folder.as_str()) {
                Some(&existing) if self.nodes[existing].is_file => return false,
                Some(&existing) => existing,
                None => self.insert(node, folder, false),
            };
        }
        if self.nodes[node].children.contains_key(file.as_str()) {
            return false;
        }
        self.insert(node, file, true);
        true
    }

    fn insert(&mut self, parent: usize, name: &str, is_file: bool) -> usize {
        let node = self.nodes.len();
        self.nodes.push(Node {
            is_file,
            children: HashMap::new(),
        });
        self.nodes[parent].children.insert(name.to_owned(), node);
        node
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn middle(part: &str) -> Result<(), PathProblem> {
        check_part(part, false, false)
    }

    #[test]
    fn ordinary_names_pass() {
        for part in [
            "file.txt",
            "a",
            "...",
            ".hidden",
            "..hidden",
            "dots..inside",
            "trailing.",
            " spaced out ",
            "Ünïcödé 文件",
            "a:b",
            "~",
            "-rf",
        ] {
            assert_eq!(check_part(part, true, true), Ok(()), "{part:?}");
            assert_eq!(middle(part), Ok(()), "{part:?}");
        }
    }

    #[test]
    fn empty_parts_are_refused() {
        assert_eq!(middle(""), Err(PathProblem::Empty));
        assert_eq!(check_part("", true, true), Err(PathProblem::Empty));
        assert_eq!(check_part("", false, true), Err(PathProblem::Empty));
    }

    #[test]
    fn dot_and_dot_dot_are_refused() {
        assert_eq!(middle("."), Err(PathProblem::CurrentDir));
        assert_eq!(middle(".."), Err(PathProblem::ParentDir));
        assert_eq!(check_part("..", true, true), Err(PathProblem::ParentDir));
    }

    #[test]
    fn separators_inside_a_part_are_refused() {
        assert_eq!(middle("a/b"), Err(PathProblem::Separator));
        assert_eq!(middle("a\\b"), Err(PathProblem::Separator));
        assert_eq!(middle("../x"), Err(PathProblem::Separator));
        assert_eq!(middle("..\\x"), Err(PathProblem::Separator));
        assert_eq!(middle("x/"), Err(PathProblem::Separator));
        assert_eq!(middle("x/.."), Err(PathProblem::Separator));
    }

    #[test]
    fn absolute_paths_are_refused() {
        // A leading empty part is what a split "/etc/passwd" starts with.
        assert_eq!(check_part("", true, false), Err(PathProblem::Absolute));
        assert_eq!(middle("/etc/passwd"), Err(PathProblem::Absolute));
        assert_eq!(middle("/"), Err(PathProblem::Absolute));
        assert_eq!(middle("\\\\server\\share"), Err(PathProblem::Absolute));
        assert_eq!(middle("C:"), Err(PathProblem::Absolute));
        assert_eq!(middle("c:"), Err(PathProblem::Absolute));
        assert_eq!(middle("C:\\Windows"), Err(PathProblem::Absolute));
        assert_eq!(middle("C:/Windows"), Err(PathProblem::Absolute));
        // A longer name that starts like a drive is only an odd name.
        assert_eq!(check_part("C:file", true, false), Ok(()));
        assert_eq!(check_part("V: the film", true, true), Ok(()));
    }

    #[test]
    fn nul_bytes_are_refused() {
        assert_eq!(middle("a\0b"), Err(PathProblem::Nul));
        assert_eq!(middle("\0"), Err(PathProblem::Nul));
    }

    #[test]
    fn a_utf8_name_is_read_as_it_is() {
        for text in ["file.txt", "", "Ünïcödé 文件", "100%", "a\\b", "a:b"] {
            let name = Name::read(text.as_bytes());
            assert_eq!(name.shown, text);
            assert_eq!(name.escaped, None);
        }
    }

    #[test]
    fn bytes_that_are_not_utf8_are_shown_as_replacement_characters() {
        assert_eq!(Name::read(b"caf\xe9.txt").shown, "caf\u{fffd}.txt");
        assert_eq!(Name::read(b"\xff\xfe").shown, "\u{fffd}\u{fffd}");
        // A sequence cut short is one character lost.
        assert_eq!(Name::read(b"a\xe6\x96").shown, "a\u{fffd}");
    }

    #[test]
    fn bytes_that_are_not_utf8_are_escaped_for_the_disk() {
        let escaped = |bytes: &[u8]| Name::read(bytes).escaped.unwrap();
        assert_eq!(escaped(b"caf\xe9.txt"), "caf%E9.txt");
        assert_eq!(escaped(b"\xff\xfe"), "%FF%FE");
        assert_eq!(escaped(b"\x00\x0a\xff"), "%00%0A%FF");
        // What is UTF-8 around them stays readable.
        assert_eq!(escaped(b"\xe6\x96\x87 \xe9 b"), "文 %E9 b");
        // A sequence cut short is escaped byte by byte.
        assert_eq!(escaped(b"a\xe6\x96"), "a%E6%96");
    }

    #[test]
    fn a_name_that_is_not_utf8_keeps_nothing_a_disk_cannot_hold() {
        let escaped = |bytes: &[u8]| Name::read(bytes).escaped.unwrap();
        // The percent sign too, so that no two byte strings share a name.
        assert_eq!(escaped(b"100%\xff"), "100%25%FF");
        assert_eq!(escaped(b"%FF\xff"), "%25FF%FF");
        assert_eq!(escaped(b"a:b*c?\xff"), "a%3Ab%2Ac%3F%FF");
        assert_eq!(escaped(b"<\">|/\\\xff"), "%3C%22%3E%7C%2F%5C%FF");
        assert_eq!(escaped(b"\xc2\x85\x7f\xff"), "%C2%85%7F%FF");
        // Dots and spaces at the end, and the names of devices.
        assert_eq!(escaped(b"\xff."), "%FF%2E");
        assert_eq!(escaped(b"\xff. ."), "%FF%2E%20%2E");
        assert_eq!(escaped(b"a.b \xff c"), "a.b %FF c");
        assert_eq!(escaped(b"nul.\xff"), "%6Eul.%FF");
        assert_eq!(escaped(b"COM1 .\xff"), "%43OM1 .%FF");
        assert_eq!(escaped(b"null.\xff"), "null.%FF");
        // Nothing is left for the last step to change.
        for bytes in [
            &b"a:b\xff"[..],
            b"\xff|\\",
            b"tab\t\xff",
            b"\xff.",
            b"\xff ",
            b"nul.\xff",
            b"lpt\xc2\xb9.\xff. ",
        ] {
            let name = escaped(bytes);
            assert_eq!(safe_part(&name), name);
        }
    }

    #[test]
    fn a_backslash_next_to_bytes_that_are_not_utf8_is_half_a_character() {
        // "表紙.jpg" in Shift-JIS: the second byte of the first character
        // is 0x5C.
        let name = Name::read(b"\x95\x5c\x8e\x86.jpg");
        assert_eq!(name.shown, "\u{fffd}\u{fffd}\u{fffd}\u{fffd}.jpg");
        assert_eq!(name.escaped.as_deref(), Some("%95%5C%8E%86.jpg"));
        assert_eq!(check_part(&name.shown, true, true), Ok(()));
        // No way around the rules: there is no separator left to climb with.
        let name = Name::read(b"..\\..\\x\xff");
        assert_eq!(name.shown, "..\u{fffd}..\u{fffd}x\u{fffd}");
        assert_eq!(name.escaped.as_deref(), Some("..%5C..%5Cx%FF"));
        // A slash is no part of a character in those encodings.
        let name = Name::read(b"../x\xff");
        assert_eq!(
            check_part(&name.shown, false, false),
            Err(PathProblem::Separator)
        );
        assert_eq!(
            check_part(&Name::read(b"/etc/\xff").shown, false, false),
            Err(PathProblem::Absolute)
        );
        assert_eq!(
            check_part(&Name::read(b"a\0\xff").shown, false, false),
            Err(PathProblem::Nul)
        );
    }

    #[test]
    fn different_bytes_never_escape_to_the_same_name() {
        // Every pair of bytes after a byte that is not UTF-8.
        let mut seen = std::collections::HashSet::new();
        for first in 0..=255u8 {
            for second in 0..=255u8 {
                let name = Name::read(&[0xff, first, second]).escaped.unwrap();
                // Nor to one that changes on its way to the disk.
                assert_eq!(safe_part(&name), name);
                assert!(seen.insert(name), "{first:#x} {second:#x}");
            }
        }
        // A device name and the name it would be given on disk.
        let on_disk = |bytes: &[u8]| safe_part(&Name::read(bytes).escaped.unwrap());
        assert_ne!(on_disk(b"nul.\xff"), on_disk(b"_nul.\xff"));
        assert_ne!(on_disk(b"\xff."), on_disk(b"\xff_"));
        // Names that are the same once shown stay apart on disk.
        let (one, two) = (Name::read(b"\xcf\xe5.mp3"), Name::read(b"\xd1\xeb.mp3"));
        assert_eq!(one.shown, two.shown);
        assert_ne!(one.escaped, two.escaped);
    }

    #[test]
    fn ordinary_names_are_kept_as_they_are() {
        for part in [
            "file.txt",
            ".hidden",
            "a b",
            "Ünïcödé 文件",
            "~",
            "-rf",
            "x.tar.gz",
            "con2",
            "COM10",
        ] {
            assert_eq!(safe_part(part), part);
        }
    }

    #[test]
    fn characters_some_systems_refuse_become_underscores() {
        assert_eq!(safe_part("a:b"), "a_b");
        assert_eq!(safe_part("C:file"), "C_file");
        assert_eq!(safe_part("what?*.txt"), "what__.txt");
        assert_eq!(safe_part("<in>|\"out\""), "_in___out_");
        assert_eq!(safe_part("tab\there"), "tab_here");
        assert_eq!(safe_part("line\r\nbreak"), "line__break");
        assert_eq!(safe_part("del\u{7f}"), "del_");
        // check_part refuses these, but the safe name never relies on that.
        assert_eq!(safe_part("a/b\\c"), "a_b_c");
        assert_eq!(safe_part("a\0b"), "a_b");
    }

    /// All that [`sets_direction`] is about.
    const DIRECTION: [char; 12] = [
        '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
        '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];

    #[test]
    fn characters_that_set_the_direction_of_text_are_dropped() {
        // Shown as "photoexe.jpg".
        assert_eq!(safe_part("photo\u{202E}gpj.exe"), "photogpj.exe");
        for c in DIRECTION {
            for (part, safe) in [
                // In front, in the middle and at the end.
                (format!("{c}a.exe"), "a.exe"),
                (format!("a{c}b.{c}{c}exe"), "ab.exe"),
                (format!("a.exe{c}"), "a.exe"),
                // Nothing else is there.
                (format!("{c}"), "_"),
                (format!("{c}{c}"), "_"),
                // What they hide is treated as if they were not there.
                (format!("a.{c}"), "a_"),
                (format!("a. {c} ."), "a____"),
                (format!(".{c}"), "_"),
                (format!(".{c}."), "__"),
                (format!("{c}..{c}"), "__"),
                (format!("co{c}n.txt"), "_con.txt"),
                (format!("{c}COM1"), "_COM1"),
            ] {
                assert_eq!(safe_part(&part), safe, "{}", part.escape_unicode());
            }
        }
    }

    #[test]
    fn no_other_character_is_dropped() {
        let dropped: Vec<char> = (char::MIN..=char::MAX)
            .filter(|c| safe_part(&format!("a{c}b")) == "ab")
            .collect();
        assert_eq!(dropped, DIRECTION);
        // Emoji and Persian are written with joiners.
        for part in [
            "👨\u{200D}👩\u{200D}👧.jpg",
            "می\u{200C}خواهم.mp3",
            "שלום.pdf",
        ] {
            assert_eq!(safe_part(part), part);
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_keeps_what_sets_the_direction_as_numbers() {
        let on_disk = |bytes: &[u8]| safe_part(&Name::read(bytes).escaped.unwrap());
        assert_eq!(on_disk(b"\xe2\x80\xaea\xff"), "%E2%80%AEa%FF");
        let mut seen = std::collections::HashSet::from([on_disk(b"a\xff")]);
        for c in DIRECTION {
            let name = on_disk(&[format!("a{c}").as_bytes(), b"\xff"].concat());
            assert!(name.is_ascii(), "{name}");
            assert!(seen.insert(name), "{}", c.escape_unicode());
        }
    }

    #[test]
    fn dots_and_spaces_at_the_end_become_underscores() {
        assert_eq!(safe_part("name."), "name_");
        assert_eq!(safe_part("name "), "name_");
        assert_eq!(safe_part("name. ."), "name___");
        assert_eq!(safe_part("..."), "___");
        assert_eq!(safe_part(".. "), "___");
        assert_eq!(safe_part(" "), "_");
        // Never "." or "..", whatever comes in.
        assert_eq!(safe_part("."), "_");
        assert_eq!(safe_part(".."), "__");
    }

    /// Names that Windows gives to devices. The tests of `allmedia-engine` (`probe.rs`)
    /// hold the same list, because the rule is written there once more.
    const DEVICES: [&str; 30] = [
        "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5",
        "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4",
        "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
    ];

    /// Names that are close to those, and ordinary. The same list as there,
    /// too.
    const ORDINARY: [&str; 14] = [
        "CONSOLE", "CON1", "CONIN", "CONOUT", "null", "COM", "COM10", "COM⁴", "COM¹²", "LPT",
        "LPTA", "my.nul", "_CON", "a CON",
    ];

    #[test]
    fn device_names_get_a_prefix() {
        for name in DEVICES {
            for name in [
                name.to_owned(),
                name.to_lowercase(),
                format!("{name}.txt"),
                format!("{name}.tar.gz"),
                format!("{name} .txt"),
            ] {
                assert_eq!(safe_part(&name), format!("_{name}"));
            }
        }
        for name in ORDINARY {
            for name in [name.to_owned(), format!("{name}.txt")] {
                assert_eq!(safe_part(&name), name);
            }
        }
    }

    fn parts(path: &str) -> Vec<String> {
        path.split('/').map(str::to_owned).collect()
    }

    #[test]
    fn the_tree_accepts_distinct_files() {
        let mut tree = PathTree::new();
        assert!(tree.add_file(&parts("a")));
        assert!(tree.add_file(&parts("b")));
        assert!(tree.add_file(&parts("dir/a")));
        assert!(tree.add_file(&parts("dir/b")));
        assert!(tree.add_file(&parts("dir/sub/a")));
        assert!(tree.add_file(&parts("other/dir/a")));
        // Letter case makes a different name.
        assert!(tree.add_file(&parts("A")));
    }

    #[test]
    fn the_tree_refuses_the_same_path_twice() {
        let mut tree = PathTree::new();
        assert!(tree.add_file(&parts("dir/a")));
        assert!(!tree.add_file(&parts("dir/a")));
        assert!(tree.add_file(&parts("a")));
        assert!(!tree.add_file(&parts("a")));
    }

    #[test]
    fn the_tree_refuses_a_file_where_a_folder_is_and_the_reverse() {
        let mut tree = PathTree::new();
        assert!(tree.add_file(&parts("dir/sub/a")));
        assert!(!tree.add_file(&parts("dir")));
        assert!(!tree.add_file(&parts("dir/sub")));
        assert!(tree.add_file(&parts("file")));
        assert!(!tree.add_file(&parts("file/below")));
        assert!(!tree.add_file(&parts("file/far/below")));
    }

    #[test]
    fn the_tree_refuses_an_empty_path() {
        assert!(!PathTree::new().add_file(&[]));
    }
}
