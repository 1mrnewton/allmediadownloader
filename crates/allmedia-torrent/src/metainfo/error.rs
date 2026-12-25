//! What can be wrong with a `.torrent` file.

use std::fmt;

use crate::bencode;

/// Why bytes could not be read as a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes are not valid bencode.
    Bencode(bencode::Error),
    /// A required key is absent. Holds the key.
    Missing(&'static str),
    /// A key holds the wrong kind of value. Holds the key; `"torrent"` stands
    /// for the top-level value and `"file"` for an entry of `files`.
    WrongType(&'static str),
    /// `piece length` is zero or negative. Holds the value.
    PieceLength(i64),
    /// `pieces` is not a whole number of 20-byte hashes. Holds its length.
    PiecesLength(usize),
    /// The number of piece hashes does not fit the lengths of the files.
    PieceCount {
        /// How many pieces the total length and the piece length give.
        expected: u64,
        /// How many hashes `pieces` holds.
        found: u64,
    },
    /// A file has a negative length. Holds the value.
    NegativeLength(i64),
    /// The lengths of the files add up to more than 64 bits hold.
    LengthOverflow,
    /// `files` is an empty list.
    NoFiles,
    /// The info dictionary has both `length` and `files`.
    LengthAndFiles,
    /// The name of the torrent cannot be used as a file or folder name.
    UnsafeName(PathProblem),
    /// The path of a file would lead outside the torrent's folder, or is not
    /// a path at all.
    UnsafePath {
        /// Index of the file in `files`.
        file: usize,
        /// What is wrong with its path.
        problem: PathProblem,
    },
    /// Two files have the same path on disk, or one file's path is a folder
    /// in another's. Holds the index of the later file. Padding files are
    /// not written and never conflict.
    PathConflict(usize),
    /// A valid torrent of a kind this crate does not read.
    Unsupported(Unsupported),
}

/// What is wrong with a name or with a path of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathProblem {
    /// The path has no parts, or a part is empty.
    Empty,
    /// A part is `.`.
    CurrentDir,
    /// A part is `..`.
    ParentDir,
    /// The path is absolute: it starts with an empty part, a separator or a
    /// drive letter.
    Absolute,
    /// A part contains `/`, or a `\` that is not half of a character in an
    /// older encoding.
    Separator,
    /// A part contains a NUL byte.
    Nul,
}

/// Kinds of torrent this crate recognises but does not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unsupported {
    /// A version 2 torrent (BEP 52) with no version 1 piece hashes. A hybrid
    /// torrent, which has both, is read as version 1.
    V2Only,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bencode(error) => write!(f, "not a torrent: {error}"),
            Self::Missing(key) => write!(f, "the torrent has no \"{key}\""),
            Self::WrongType(key) => write!(f, "\"{key}\" in the torrent is of the wrong type"),
            Self::PieceLength(value) => write!(f, "the piece length is {value}"),
            Self::PiecesLength(length) => write!(
                f,
                "the piece hashes are {length} bytes, not a multiple of 20"
            ),
            Self::PieceCount { expected, found } => write!(
                f,
                "the files need {expected} piece hashes but the torrent has {found}"
            ),
            Self::NegativeLength(value) => write!(f, "a file has the length {value}"),
            Self::LengthOverflow => f.write_str("the file lengths add up to more than 64 bits"),
            Self::NoFiles => f.write_str("the torrent has no files"),
            Self::LengthAndFiles => {
                f.write_str("the torrent is both a single file and a list of files")
            }
            Self::UnsafeName(problem) => write!(f, "the name of the torrent {problem}"),
            Self::UnsafePath { file, problem } => {
                write!(f, "the path of file {file} {problem}")
            }
            Self::PathConflict(file) => {
                write!(
                    f,
                    "the path of file {file} is already taken by another file"
                )
            }
            Self::Unsupported(what) => what.fmt(f),
        }
    }
}

impl fmt::Display for PathProblem {
    /// Reads as the end of a sentence: "the path of file 3 ...".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "is empty or has an empty part",
            Self::CurrentDir => "has a \".\" part",
            Self::ParentDir => "has a \"..\" part",
            Self::Absolute => "is absolute",
            Self::Separator => "has a path separator inside a part",
            Self::Nul => "has a NUL byte",
        })
    }
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::V2Only => {
                f.write_str("version 2 torrents without version 1 piece hashes are not supported")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bencode(error) => Some(error),
            _ => None,
        }
    }
}

impl From<bencode::Error> for Error {
    fn from(error: bencode::Error) -> Self {
        Self::Bencode(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_read_as_sentences() {
        let error = Error::UnsafePath {
            file: 3,
            problem: PathProblem::ParentDir,
        };
        assert_eq!(error.to_string(), "the path of file 3 has a \"..\" part");
        assert_eq!(
            Error::UnsafeName(PathProblem::Absolute).to_string(),
            "the name of the torrent is absolute"
        );
        assert_eq!(
            Error::Missing("info").to_string(),
            "the torrent has no \"info\""
        );
        assert!(
            Error::Unsupported(Unsupported::V2Only)
                .to_string()
                .contains("version 2")
        );
    }

    #[test]
    fn a_bencode_error_is_the_source() {
        let inner = bencode::decode(b"i-0e").unwrap_err();
        let error = Error::from(inner);
        assert_eq!(error, Error::Bencode(inner));
        assert!(std::error::Error::source(&error).is_some());
        assert!(error.to_string().starts_with("not a torrent: "));
    }
}
