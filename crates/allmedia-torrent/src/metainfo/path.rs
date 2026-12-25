//! File names from a torrent are input from a stranger. This module decides
//! which are refused and how the rest become names that are safe on disk.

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
    // "C:" alone or "C:\\Windows": a drive on Windows. A longer name that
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
        assert_eq!(
            check_part("C:file", true, false),
            Err(PathProblem::Absolute)
        );
        // Further in, a colon after one letter is only an odd name.
        assert_eq!(middle("C:file"), Ok(()));
    }

    #[test]
    fn nul_bytes_are_refused() {
        assert_eq!(middle("a\0b"), Err(PathProblem::Nul));
        assert_eq!(middle("\0"), Err(PathProblem::Nul));
    }
}
