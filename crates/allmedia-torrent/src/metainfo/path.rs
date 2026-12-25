//! File names from a torrent are input from a stranger. This module decides
//! which are refused and how the rest become names that are safe on disk.

use std::collections::HashMap;

use super::error::PathProblem;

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
pub(crate) fn safe_part(part: &str) -> String {
    let mut name: String = part
        .chars()
        .map(|character| if is_unsafe(character) { '_' } else { character })
        .collect();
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

/// True for the names Windows gives to devices, with or without an extension
/// and in any letter case.
fn is_device_name(name: &str) -> bool {
    const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if DEVICES
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return true;
    }
    // COM1 to COM9 and LPT1 to LPT9, the digit also as a superscript.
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

    #[test]
    fn device_names_get_a_prefix() {
        assert_eq!(safe_part("CON"), "_CON");
        assert_eq!(safe_part("nul"), "_nul");
        assert_eq!(safe_part("NUL.txt"), "_NUL.txt");
        assert_eq!(safe_part("aux.tar.gz"), "_aux.tar.gz");
        assert_eq!(safe_part("com1"), "_com1");
        assert_eq!(safe_part("LPT9.log"), "_LPT9.log");
        assert_eq!(safe_part("COM¹"), "_COM¹");
        assert_eq!(safe_part("PRN .txt"), "_PRN .txt");
        assert_eq!(safe_part("conout$"), "_conout$");
        // Close, but ordinary names.
        assert_eq!(safe_part("CONSOLE"), "CONSOLE");
        assert_eq!(safe_part("COM"), "COM");
        assert_eq!(safe_part("null"), "null");
        assert_eq!(safe_part("my.nul"), "my.nul");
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
