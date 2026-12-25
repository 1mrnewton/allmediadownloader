//! The `info` dictionary: what a torrent contains.

use std::fmt;
use std::ops::Range;

use super::error::Error;
use super::path::check_part;
use crate::InfoHash;
use crate::bencode::{self, Dict, Value};

/// Bytes in one piece hash (SHA-1).
const HASH_LEN: usize = InfoHash::LEN;

/// The `info` dictionary of a torrent: its name, its files and the hashes of
/// its pieces.
///
/// It keeps the exact bytes it was read from ([`as_bytes`](Self::as_bytes)),
/// because those bytes are what the info-hash names and what peers ask each
/// other for when a download starts from a magnet link.
#[derive(Clone, PartialEq, Eq)]
pub struct Info {
    /// The dictionary as it stood in the file.
    raw: Vec<u8>,
    info_hash: InfoHash,
    name: String,
    piece_length: u64,
    /// Where the piece hashes are in `raw`.
    pieces: Range<usize>,
    files: Vec<File>,
    total_length: u64,
    private: bool,
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    path: Vec<String>,
    length: u64,
    offset: u64,
}

impl File {
    /// The path of the file inside the torrent, as the torrent gives it:
    /// folder names, then the file name. For showing to people; a path to
    /// write to comes from [`Info::safe_path`].
    pub fn path(&self) -> &[String] {
        &self.path
    }

    /// Length in bytes.
    pub fn length(&self) -> u64 {
        self.length
    }

    /// Where the file starts in the torrent's data, which is all its files
    /// laid end to end in order.
    pub fn offset(&self) -> u64 {
        self.offset
    }
}

impl Info {
    /// Reads an `info` dictionary that stands on its own, as peers send it
    /// for a magnet link.
    ///
    /// Compare [`info_hash`](Self::info_hash) with the hash of the magnet
    /// link before trusting what was received.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Self::from_value(&bencode::decode(bytes)?)
    }

    pub(crate) fn from_value(value: &Value<'_>) -> Result<Self, Error> {
        let raw = value.raw();
        let dict = value.as_dict().ok_or(Error::WrongType("info"))?;

        let name = text(dict, "name")?;
        check_part(&name, true, true).map_err(Error::UnsafeName)?;

        let piece_length = integer(dict, "piece length")?;
        if piece_length <= 0 {
            return Err(Error::PieceLength(piece_length));
        }
        let piece_length = piece_length.unsigned_abs();

        let pieces = dict
            .get("pieces")
            .ok_or(Error::Missing("pieces"))?
            .as_bytes()
            .ok_or(Error::WrongType("pieces"))?;
        if pieces.len() % HASH_LEN != 0 {
            return Err(Error::PiecesLength(pieces.len()));
        }

        let length = file_length(dict)?;
        let files = vec![File {
            path: vec![name.clone()],
            length,
            offset: 0,
        }];
        let total_length = length;

        let expected = total_length.div_ceil(piece_length);
        let found = (pieces.len() / HASH_LEN) as u64;
        if expected != found {
            return Err(Error::PieceCount { expected, found });
        }

        let private = match dict.get("private") {
            None => false,
            Some(value) => value.as_int().ok_or(Error::WrongType("private"))? == 1,
        };

        let pieces = offset_in(raw, pieces).ok_or(Error::WrongType("pieces"))?;
        Ok(Self {
            raw: raw.to_vec(),
            info_hash: InfoHash::of(raw),
            name,
            piece_length,
            pieces,
            files,
            total_length,
            private,
        })
    }

    /// The identity of the torrent: SHA-1 of [`as_bytes`](Self::as_bytes).
    pub fn info_hash(&self) -> InfoHash {
        self.info_hash
    }

    /// The dictionary exactly as it stood in the file.
    pub fn as_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// The name of the torrent: of its file if it has one file, of its folder
    /// if it has several.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Bytes in a piece. The last piece may be shorter: see
    /// [`piece_size`](Self::piece_size).
    pub fn piece_length(&self) -> u64 {
        self.piece_length
    }

    /// The SHA-1 of every piece, in order.
    pub fn pieces(&self) -> &[[u8; HASH_LEN]] {
        // The range was taken from `raw` and its length is a multiple of 20.
        self.raw[self.pieces.clone()].as_chunks().0
    }

    /// How many pieces there are.
    pub fn piece_count(&self) -> usize {
        self.pieces.len() / HASH_LEN
    }

    /// Bytes in piece `index`: the piece length, or what is left for the
    /// last piece. `None` if there is no such piece.
    pub fn piece_size(&self, index: usize) -> Option<u64> {
        let count = self.piece_count();
        if index >= count {
            None
        } else if index + 1 < count {
            Some(self.piece_length)
        } else {
            // The piece count was checked against the total length, so all
            // pieces before the last fit inside it.
            Some(self.total_length - self.piece_length * (count as u64 - 1))
        }
    }

    /// The files, in the order their data is laid out.
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Bytes in all files together.
    pub fn total_length(&self) -> u64 {
        self.total_length
    }

    /// True if the torrent asks to be shared through its trackers only, with
    /// no DHT and no peer exchange (BEP 27).
    pub fn is_private(&self) -> bool {
        self.private
    }
}

impl fmt::Debug for Info {
    /// Everything but the raw bytes and the piece hashes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Info")
            .field("info_hash", &self.info_hash)
            .field("name", &self.name)
            .field("piece_length", &self.piece_length)
            .field("piece_count", &self.piece_count())
            .field("total_length", &self.total_length)
            .field("private", &self.private)
            .field("files", &self.files)
            .finish_non_exhaustive()
    }
}

/// The integer under `key`.
fn integer(dict: &Dict<'_>, key: &'static str) -> Result<i64, Error> {
    dict.get(key)
        .ok_or(Error::Missing(key))?
        .as_int()
        .ok_or(Error::WrongType(key))
}

/// The length of a file, from the dictionary that describes it.
fn file_length(dict: &Dict<'_>) -> Result<u64, Error> {
    let length = integer(dict, "length")?;
    u64::try_from(length).map_err(|_| Error::NegativeLength(length))
}

/// The text under `key`.
fn text(dict: &Dict<'_>, key: &'static str) -> Result<String, Error> {
    let bytes = dict
        .get(key)
        .ok_or(Error::Missing(key))?
        .as_bytes()
        .ok_or(Error::WrongType(key))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// Where `part`, a slice borrowed from `whole`, lies in it.
fn offset_in(whole: &[u8], part: &[u8]) -> Option<Range<usize>> {
    let start = part.as_ptr().addr().checked_sub(whole.as_ptr().addr())?;
    let end = start.checked_add(part.len())?;
    (end <= whole.len()).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::super::error::PathProblem;
    use super::*;
    use crate::bencode::Item;

    /// `count` piece hashes; hash `i` is twenty bytes of `i`.
    fn hashes(count: u8) -> Vec<u8> {
        (0..count).flat_map(|index| [index; HASH_LEN]).collect()
    }

    /// The entries of a valid single-file info dictionary: 10 bytes in
    /// pieces of 4, so three pieces.
    fn single() -> Vec<(&'static str, Item)> {
        vec![
            ("name", Item::from("file.bin")),
            ("piece length", Item::from(4)),
            ("pieces", Item::from(hashes(3))),
            ("length", Item::from(10)),
        ]
    }

    /// `entries` with the value under `key` replaced, or removed for `None`.
    fn with(
        mut entries: Vec<(&'static str, Item)>,
        key: &'static str,
        value: Option<Item>,
    ) -> Vec<(&'static str, Item)> {
        entries.retain(|(existing, _)| *existing != key);
        entries.extend(value.map(|value| (key, value)));
        entries
    }

    fn parse(entries: Vec<(&'static str, Item)>) -> Result<Info, Error> {
        Info::from_bytes(&Item::dict(entries).encode())
    }

    #[test]
    fn a_single_file_torrent() {
        let bytes = Item::dict(single()).encode();
        let info = Info::from_bytes(&bytes).unwrap();
        assert_eq!(info.name(), "file.bin");
        assert_eq!(info.piece_length(), 4);
        assert_eq!(info.total_length(), 10);
        assert!(!info.is_private());
        assert_eq!(info.as_bytes(), bytes);
        assert_eq!(info.info_hash(), InfoHash::of(&bytes));
        assert_eq!(info.files().len(), 1);
        let file = &info.files()[0];
        assert_eq!(file.path(), ["file.bin"]);
        assert_eq!(file.length(), 10);
        assert_eq!(file.offset(), 0);
    }

    #[test]
    fn piece_hashes_come_back_in_order() {
        let info = parse(single()).unwrap();
        assert_eq!(info.piece_count(), 3);
        assert_eq!(info.pieces(), [[0; 20], [1; 20], [2; 20]]);
    }

    #[test]
    fn the_last_piece_is_as_long_as_what_is_left() {
        let info = parse(single()).unwrap();
        assert_eq!(info.piece_size(0), Some(4));
        assert_eq!(info.piece_size(1), Some(4));
        assert_eq!(info.piece_size(2), Some(2));
        assert_eq!(info.piece_size(3), None);
        // A length that is a whole number of pieces.
        let even = with(single(), "length", Some(Item::from(12)));
        assert_eq!(parse(even).unwrap().piece_size(2), Some(4));
    }

    #[test]
    fn an_empty_file_has_no_pieces() {
        let entries = with(single(), "length", Some(Item::from(0)));
        let entries = with(entries, "pieces", Some(Item::from("")));
        let info = parse(entries).unwrap();
        assert_eq!(info.total_length(), 0);
        assert_eq!(info.piece_count(), 0);
        assert!(info.pieces().is_empty());
        assert_eq!(info.piece_size(0), None);
    }

    #[test]
    fn info_must_be_a_dictionary() {
        assert_eq!(Info::from_bytes(b"le"), Err(Error::WrongType("info")));
        assert_eq!(Info::from_bytes(b"i1e"), Err(Error::WrongType("info")));
        assert!(matches!(Info::from_bytes(b"d"), Err(Error::Bencode(_))));
    }

    #[test]
    fn required_keys_must_be_there() {
        for key in ["name", "piece length", "pieces", "length"] {
            assert_eq!(parse(with(single(), key, None)), Err(Error::Missing(key)));
        }
    }

    #[test]
    fn keys_must_hold_the_right_kind_of_value() {
        let wrong = [
            ("name", Item::from(1)),
            ("piece length", Item::from("4")),
            ("pieces", Item::list([])),
            ("length", Item::from("10")),
            ("private", Item::from("1")),
        ];
        for (key, value) in wrong {
            assert_eq!(
                parse(with(single(), key, Some(value))),
                Err(Error::WrongType(key))
            );
        }
    }

    #[test]
    fn the_piece_length_must_be_positive() {
        for bad in [0, -1, i64::MIN] {
            assert_eq!(
                parse(with(single(), "piece length", Some(Item::from(bad)))),
                Err(Error::PieceLength(bad))
            );
        }
    }

    #[test]
    fn pieces_must_be_a_multiple_of_twenty_bytes() {
        for length in [1, 19, 21, 59, 61] {
            let pieces = Item::from(vec![0; length]);
            assert_eq!(
                parse(with(single(), "pieces", Some(pieces))),
                Err(Error::PiecesLength(length))
            );
        }
    }

    #[test]
    fn the_piece_count_must_match_the_length() {
        for (count, length) in [(2, 10), (4, 10), (3, 13), (3, 8), (0, 10), (3, 0)] {
            let entries = with(single(), "pieces", Some(Item::from(hashes(count))));
            let entries = with(entries, "length", Some(Item::from(length)));
            let expected = (length as u64).div_ceil(4);
            assert_eq!(
                parse(entries),
                Err(Error::PieceCount {
                    expected,
                    found: count.into()
                })
            );
        }
    }

    #[test]
    fn a_huge_piece_length_does_not_overflow() {
        let entries = with(single(), "piece length", Some(Item::from(i64::MAX)));
        let entries = with(entries, "pieces", Some(Item::from(hashes(1))));
        let entries = with(entries, "length", Some(Item::from(i64::MAX)));
        let info = parse(entries).unwrap();
        assert_eq!(info.piece_size(0), Some(i64::MAX as u64));
    }

    #[test]
    fn a_negative_length_is_rejected() {
        for bad in [-1, i64::MIN] {
            assert_eq!(
                parse(with(single(), "length", Some(Item::from(bad)))),
                Err(Error::NegativeLength(bad))
            );
        }
    }

    #[test]
    fn the_private_flag_is_one_or_not_set() {
        for (value, private) in [(1, true), (0, false), (2, false), (-1, false)] {
            let info = parse(with(single(), "private", Some(Item::from(value)))).unwrap();
            assert_eq!(info.is_private(), private);
        }
    }

    #[test]
    fn a_name_that_is_not_a_plain_name_is_rejected() {
        let bad = [
            ("", PathProblem::Empty),
            (".", PathProblem::CurrentDir),
            ("..", PathProblem::ParentDir),
            ("/etc/passwd", PathProblem::Absolute),
            ("C:\\Windows", PathProblem::Absolute),
            ("../../outside", PathProblem::Separator),
            ("a/b", PathProblem::Separator),
            ("a\\b", PathProblem::Separator),
            ("a\0b", PathProblem::Nul),
        ];
        for (name, problem) in bad {
            assert_eq!(
                parse(with(single(), "name", Some(Item::from(name)))),
                Err(Error::UnsafeName(problem)),
                "{name:?}"
            );
        }
    }

    #[test]
    fn unknown_keys_are_part_of_the_hash_and_otherwise_ignored() {
        let plain = parse(single()).unwrap();
        let entries = with(single(), "source", Some(Item::from("somewhere")));
        let bytes = Item::dict(entries).encode();
        let tagged = Info::from_bytes(&bytes).unwrap();
        assert_eq!(tagged.name(), plain.name());
        assert_eq!(tagged.info_hash(), InfoHash::of(&bytes));
        assert_ne!(tagged.info_hash(), plain.info_hash());
    }

    #[test]
    fn debug_output_leaves_the_hashes_out() {
        let text = format!("{:?}", parse(single()).unwrap());
        assert!(text.contains("name: \"file.bin\""));
        assert!(text.contains("piece_count: 3"));
        assert!(!text.contains("raw"));
    }
}
