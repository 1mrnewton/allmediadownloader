//! The `info` dictionary: what a torrent contains.

use std::fmt;
use std::ops::Range;
use std::path::PathBuf;

use super::error::{Error, PathProblem, Unsupported};
use super::path::{Name, PathTree, check_part, safe_part};
use crate::InfoHash;
use crate::bencode::{self, Dict, Value};
#[cfg(feature = "webseed")]
use crate::magnet::percent;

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
    /// The name that goes to the disk instead of `name`, if `name` was not
    /// UTF-8: see [`Name::read`].
    name_escaped: Option<String>,
    piece_length: u64,
    /// Where the piece hashes are in `raw`.
    pieces: Range<usize>,
    files: Vec<File>,
    total_length: u64,
    private: bool,
    single_file: bool,
}

/// One file of a torrent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    path: Vec<String>,
    /// The path that goes to the disk instead of `path`, if a part of it
    /// was not UTF-8: see [`Name::read`].
    escaped: Option<Vec<String>>,
    length: u64,
    offset: u64,
    padding: bool,
}

impl File {
    /// The path of the file inside the torrent, as the torrent gives it:
    /// folder names, then the file name. For showing to people; a path to
    /// write to comes from [`Info::safe_path`].
    ///
    /// Never empty for a file with content. A [padding
    /// file](Self::is_padding) need not have a path, and then this is empty.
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

    /// True if the file is padding (BEP 47): zero bytes put between files so
    /// that the next file starts on a piece boundary. A hybrid torrent of
    /// several files needs them. The bytes count in pieces and offsets, but the file is not
    /// content and is not written to disk: [`Info::safe_path`] gives it no
    /// path.
    pub fn is_padding(&self) -> bool {
        self.padding
    }

    /// The parts of the path as they are on disk.
    fn on_disk(&self) -> impl Iterator<Item = String> {
        let parts = self.escaped.as_ref().unwrap_or(&self.path);
        parts.iter().map(|part| safe_part(part))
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

        // Version 2 (BEP 52) describes its files in `file tree` with SHA-256
        // hashes. A hybrid torrent also has everything version 1 needs and
        // is read as version 1; one without `pieces` cannot be.
        let version_2 = dict.get("meta version").and_then(Value::as_int) == Some(2)
            || dict.get("file tree").is_some();
        if version_2 && dict.get("pieces").is_none() {
            return Err(Error::Unsupported(Unsupported::V2Only));
        }

        let Name {
            shown: name,
            escaped: name_escaped,
        } = name(dict)?;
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

        let (mut files, single_file) = match (dict.get("length"), dict.get("files")) {
            (Some(_), Some(_)) => return Err(Error::LengthAndFiles),
            (None, None) => return Err(Error::Missing("length")),
            (Some(_), None) => {
                let file = File {
                    path: vec![name.clone()],
                    // On disk the file is the name of the torrent.
                    escaped: None,
                    length: file_length(dict)?,
                    offset: 0,
                    padding: false,
                };
                (vec![file], true)
            }
            (None, Some(list)) => (files(list)?, false),
        };
        // The data of the torrent is its files laid end to end.
        let mut total_length: u64 = 0;
        for file in &mut files {
            file.offset = total_length;
            total_length = total_length
                .checked_add(file.length)
                .ok_or(Error::LengthOverflow)?;
        }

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
            name_escaped,
            piece_length,
            pieces,
            files,
            total_length,
            private,
            single_file,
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
    /// if it has several. For showing to people; the name to write to is in
    /// [`safe_path`](Self::safe_path).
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

    /// True if the torrent is one file saved under the torrent's name; false
    /// if it is a folder of that name with the files in it.
    pub fn is_single_file(&self) -> bool {
        self.single_file
    }

    /// Where file `index` belongs on disk: a relative path to join onto the
    /// download folder. `None` if there is no such file, and for a
    /// [padding file](File::is_padding), which has no place on disk: its
    /// bytes are zeros that exist in the pieces only.
    ///
    /// For a single-file torrent it is the torrent's name; otherwise the name
    /// as a folder, then the file's own path. Every part is a plain name on
    /// every system (see the [module](super) on paths), so the result never
    /// is absolute, never holds `..` and cannot leave the folder it is joined
    /// onto. No two files of a torrent have the same safe path.
    pub fn safe_path(&self, index: usize) -> Option<PathBuf> {
        let file = self.files.get(index).filter(|file| !file.padding)?;
        let name = self.name_escaped.as_ref().unwrap_or(&self.name);
        let mut path = PathBuf::from(safe_part(name));
        if !self.single_file {
            path.extend(file.on_disk());
        }
        Some(path)
    }

    /// The name of the torrent and, if it has several files, the path of file
    /// `index`, as the bytes that the torrent has. `None` as for
    /// [`safe_path`](Self::safe_path).
    #[cfg(feature = "webseed")]
    pub(crate) fn raw_path(&self, index: usize) -> Option<Vec<Vec<u8>>> {
        /// In a name that had to be escaped, every `%` begins an escape. In
        /// the others it is what it is.
        fn raw(shown: &str, on_disk: Option<&String>) -> Vec<u8> {
            match on_disk.filter(|name| *name != shown) {
                Some(escaped) => percent::decode_bytes(escaped, false),
                None => shown.as_bytes().to_vec(),
            }
        }

        let file = self.files.get(index).filter(|file| !file.padding)?;
        let mut path = vec![raw(&self.name, self.name_escaped.as_ref())];
        if !self.single_file {
            path.extend(file.path.iter().enumerate().map(|(at, part)| {
                let on_disk = file.escaped.as_ref().and_then(|path| path.get(at));
                raw(part, on_disk)
            }));
        }
        Some(path)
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
            .field("single_file", &self.single_file)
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

/// The files of a multi-file torrent, without their offsets.
fn files(list: &Value<'_>) -> Result<Vec<File>, Error> {
    let entries = list.as_list().ok_or(Error::WrongType("files"))?;
    if entries.is_empty() {
        return Err(Error::NoFiles);
    }
    let mut tree = PathTree::new();
    let mut files = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let dict = entry.as_dict().ok_or(Error::WrongType("file"))?;
        let length = file_length(dict)?;
        // BEP 47: `attr` is a string of flags, `p` for padding.
        let padding = dict
            .get("attr")
            .and_then(Value::as_bytes)
            .is_some_and(|flags| flags.contains(&b'p'));
        let (path, escaped) = file_path(dict, index, padding)?;
        let file = File {
            path,
            escaped,
            length,
            offset: 0,
            padding,
        };
        // Padding is never written, so its path takes no place on disk and
        // cannot be in the way of anything. It usually is `.pad/<length>`,
        // the same for every padding file of one length.
        if !padding {
            // Compared as they will be on disk: two names that differ only
            // in characters a disk cannot hold would be one file.
            let on_disk: Vec<String> = file.on_disk().collect();
            if !tree.add_file(&on_disk) {
                return Err(Error::PathConflict(index));
            }
        }
        files.push(file);
    }
    Ok(files)
}

/// The path of file number `file`, each part checked: first as it is shown,
/// then as it goes to the disk if that is not the same (a part was not
/// UTF-8, see [`Name::read`]).
///
/// A padding file may come without one (BEP 47 asks readers not to insist
/// on it) and then has the empty path. One that is given is held to the
/// same rules as any other.
fn file_path(
    dict: &Dict<'_>,
    file: usize,
    padding: bool,
) -> Result<(Vec<String>, Option<Vec<String>>), Error> {
    let (path, escaped) = match utf8_path(dict) {
        Some(path) => (path, None),
        None => {
            let parts = match dict.get("path") {
                Some(parts) => parts.as_list().ok_or(Error::WrongType("path"))?,
                None if padding => return Ok((Vec::new(), None)),
                None => return Err(Error::Missing("path")),
            };
            let mut names = Vec::new();
            for part in parts {
                let bytes = part.as_bytes().ok_or(Error::WrongType("path"))?;
                names.push(Name::read(bytes));
            }
            // Kept only for the few torrents that need it.
            let escaped = names.iter().any(|name| name.escaped.is_some()).then(|| {
                let on_disk = |name: &Name| name.escaped.as_ref().unwrap_or(&name.shown).clone();
                names.iter().map(on_disk).collect()
            });
            (names.into_iter().map(|name| name.shown).collect(), escaped)
        }
    };
    let unsafe_path = |problem| Error::UnsafePath { file, problem };
    let Some(last) = path.len().checked_sub(1) else {
        return Err(unsafe_path(PathProblem::Empty));
    };
    for (index, part) in path.iter().enumerate() {
        check_part(part, index == 0, index == last).map_err(unsafe_path)?;
    }
    Ok((path, escaped))
}

/// The path under `path.utf-8`, if that key holds a usable one: a list with
/// at least one part, every part UTF-8. It gets the same checks as `path`.
fn utf8_path(dict: &Dict<'_>) -> Option<Vec<String>> {
    let parts = dict.get("path.utf-8")?.as_list()?;
    if parts.is_empty() {
        return None;
    }
    parts
        .iter()
        .map(|part| part.as_str().map(str::to_owned))
        .collect()
}

/// The name of the torrent: what is under `name.utf-8` if that is there and
/// is UTF-8, else what is under `name`.
///
/// Torrents made before UTF-8 was the rule hold names in whatever encoding
/// their maker used, and some add a second key with the UTF-8 form. Without
/// one, the name is read as [`Name::read`] says: shown with U+FFFD for what
/// is not UTF-8, and written to disk with those bytes escaped, so that two
/// torrents whose names differ only there get a folder each.
fn name(dict: &Dict<'_>) -> Result<Name, Error> {
    if let Some(text) = dict.get("name.utf-8").and_then(Value::as_str) {
        return Ok(Name::read(text.as_bytes()));
    }
    let bytes = dict
        .get("name")
        .ok_or(Error::Missing("name"))?
        .as_bytes()
        .ok_or(Error::WrongType("name"))?;
    Ok(Name::read(bytes))
}

/// Where `part`, a slice borrowed from `whole`, lies in it.
fn offset_in(whole: &[u8], part: &[u8]) -> Option<Range<usize>> {
    let start = part.as_ptr().addr().checked_sub(whole.as_ptr().addr())?;
    let end = start.checked_add(part.len())?;
    (end <= whole.len()).then_some(start..end)
}

#[cfg(test)]
mod tests {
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
        assert!(info.is_single_file());
        assert_eq!(info.safe_path(0), Some(PathBuf::from("file.bin")));
        assert_eq!(info.safe_path(1), None);
    }

    /// One entry of `files`.
    fn file(length: i64, path: &[&str]) -> Item {
        Item::dict([
            ("length", Item::from(length)),
            (
                "path",
                Item::list(path.iter().map(|part| Item::from(*part))),
            ),
        ])
    }

    /// The entries of a valid multi-file info dictionary holding `files`,
    /// with the number of piece hashes their lengths need.
    fn multi(files: Vec<Item>) -> Vec<(&'static str, Item)> {
        let total: u128 = files
            .iter()
            .filter_map(|file| match file {
                Item::Dict(entries) => match entries.get(&b"length"[..]) {
                    Some(Item::Int(length)) => u128::try_from(*length).ok(),
                    _ => None,
                },
                _ => None,
            })
            .sum();
        // Tests whose lengths need more hashes than this set their own.
        let count = u8::try_from(total.div_ceil(4)).unwrap_or(0);
        vec![
            ("name", Item::from("folder")),
            ("piece length", Item::from(4)),
            ("pieces", Item::from(hashes(count))),
            ("files", Item::list(files)),
        ]
    }

    /// A multi-file torrent with one file at `path`.
    fn with_path(path: &[&str]) -> Result<Info, Error> {
        parse(multi(vec![file(3, &["ok.txt"]), file(5, path)]))
    }

    #[test]
    fn a_multi_file_torrent() {
        let entries = multi(vec![
            file(3, &["a.txt"]),
            file(0, &["empty"]),
            file(6, &["sub", "deeper", "b.bin"]),
        ]);
        let info = parse(entries).unwrap();
        assert!(!info.is_single_file());
        assert_eq!(info.name(), "folder");
        assert_eq!(info.total_length(), 9);
        assert_eq!(info.piece_count(), 3);
        assert_eq!(info.piece_size(2), Some(1));
        let files = info.files();
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path(), ["a.txt"]);
        assert_eq!((files[0].offset(), files[0].length()), (0, 3));
        assert_eq!((files[1].offset(), files[1].length()), (3, 0));
        assert_eq!(files[2].path(), ["sub", "deeper", "b.bin"]);
        assert_eq!((files[2].offset(), files[2].length()), (3, 6));
    }

    #[test]
    fn safe_paths_sit_inside_a_folder_named_after_the_torrent() {
        let info = parse(multi(vec![
            file(3, &["a.txt"]),
            file(6, &["sub", "deeper", "b.bin"]),
        ]))
        .unwrap();
        assert_eq!(info.safe_path(0), Some(PathBuf::from("folder/a.txt")));
        let expected: PathBuf = ["folder", "sub", "deeper", "b.bin"].iter().collect();
        assert_eq!(info.safe_path(1), Some(expected));
        assert_eq!(info.safe_path(2), None);
    }

    #[test]
    fn safe_paths_are_plain_relative_paths_whatever_the_names() {
        use std::path::Component;

        let entries = multi(vec![
            file(1, &["C:file", "nul.txt"]),
            file(1, &["...", "trailing. "]),
            file(1, &["a:b*c?", "<x>|\"y\""]),
            file(1, &["~", "-rf", "$HOME"]),
        ]);
        let entries = with(entries, "name", Some(Item::from("CON")));
        let info = parse(entries).unwrap();
        let paths: Vec<PathBuf> = (0..4).map(|index| info.safe_path(index).unwrap()).collect();
        for path in &paths {
            assert!(path.is_relative());
            assert!(
                path.components()
                    .all(|part| matches!(part, Component::Normal(_))),
                "{path:?}"
            );
        }
        assert_eq!(
            paths[0],
            ["_CON", "C_file", "_nul.txt"].iter().collect::<PathBuf>()
        );
        assert_eq!(
            paths[1],
            ["_CON", "___", "trailing__"].iter().collect::<PathBuf>()
        );
        assert_eq!(
            paths[2],
            ["_CON", "a_b_c_", "_x___y_"].iter().collect::<PathBuf>()
        );
        assert_eq!(
            paths[3],
            ["_CON", "~", "-rf", "$HOME"].iter().collect::<PathBuf>()
        );
        // What the torrent said is still there to show.
        assert_eq!(info.files()[0].path(), ["C:file", "nul.txt"]);
        assert_eq!(info.name(), "CON");
    }

    #[test]
    fn a_path_with_dot_dot_is_rejected() {
        for path in [&[".."][..], &["..", "x"], &["a", "..", "x"], &["a", ".."]] {
            assert_eq!(
                with_path(path),
                Err(Error::UnsafePath {
                    file: 1,
                    problem: PathProblem::ParentDir
                })
            );
        }
        assert_eq!(
            with_path(&["a", ".", "x"]),
            Err(Error::UnsafePath {
                file: 1,
                problem: PathProblem::CurrentDir
            })
        );
    }

    #[test]
    fn an_absolute_path_is_rejected() {
        for path in [
            &["", "etc", "passwd"][..],
            &["/etc/passwd"],
            &["/", "etc"],
            &["a", "/etc/passwd"],
            &["C:", "Windows"],
            &["C:\\Windows\\system32"],
            &["\\\\server\\share"],
        ] {
            assert_eq!(
                with_path(path),
                Err(Error::UnsafePath {
                    file: 1,
                    problem: PathProblem::Absolute
                }),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_path_with_an_empty_part_is_rejected() {
        for path in [&[][..], &[""], &["a", ""], &["a", "", "b"]] {
            assert_eq!(
                with_path(path),
                Err(Error::UnsafePath {
                    file: 1,
                    problem: PathProblem::Empty
                }),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_path_with_a_separator_inside_a_part_is_rejected() {
        for path in [
            &["a/b"][..],
            &["a\\b"],
            &["../../etc/passwd"],
            &["..\\..\\x"],
            &["dir", "x/../../y"],
        ] {
            assert_eq!(
                with_path(path),
                Err(Error::UnsafePath {
                    file: 1,
                    problem: PathProblem::Separator
                }),
                "{path:?}"
            );
        }
    }

    #[test]
    fn a_path_with_a_nul_byte_is_rejected() {
        assert_eq!(
            with_path(&["a\0.txt"]),
            Err(Error::UnsafePath {
                file: 1,
                problem: PathProblem::Nul
            })
        );
    }

    #[test]
    fn the_utf8_name_is_preferred() {
        let entries = with(single(), "name", Some(Item::from(&b"caf\xe9.txt"[..])));
        let entries = with(entries, "name.utf-8", Some(Item::from("café.txt")));
        let info = parse(entries).unwrap();
        assert_eq!(info.name(), "café.txt");
        assert_eq!(info.files()[0].path(), ["café.txt"]);
        // It is enough on its own.
        let entries = with(single(), "name", None);
        let entries = with(entries, "name.utf-8", Some(Item::from("solo")));
        assert_eq!(parse(entries).unwrap().name(), "solo");
    }

    #[test]
    fn a_utf8_name_that_is_unusable_falls_back_to_the_name() {
        for bad in [Item::from(&b"\xff\xfe"[..]), Item::from(7), Item::list([])] {
            let entries = with(single(), "name.utf-8", Some(bad));
            assert_eq!(parse(entries).unwrap().name(), "file.bin");
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_is_shown_with_replacement_characters() {
        // Latin-1 bytes, with no UTF-8 variant beside them.
        let entries = with(single(), "name", Some(Item::from(&b"caf\xe9.txt"[..])));
        let bytes = Item::dict(entries).encode();
        let info = Info::from_bytes(&bytes).unwrap();
        assert_eq!(info.name(), "caf\u{fffd}.txt");
        assert_eq!(info.files()[0].path(), ["caf\u{fffd}.txt"]);
        // On disk the byte is kept, escaped.
        assert_eq!(info.safe_path(0), Some(PathBuf::from("caf%E9.txt")));
        // The identity of the torrent is still that of the original bytes.
        assert_eq!(info.info_hash(), InfoHash::of(&bytes));
        assert_eq!(info.as_bytes(), bytes);
    }

    #[test]
    fn torrents_whose_names_are_not_utf8_get_a_folder_each() {
        // "Песни" and "Стихи" in Windows-1251: the same five U+FFFD when
        // shown, and both would be downloaded into one folder.
        let named = |name: &[u8]| {
            let entries = multi(vec![file(3, &["a.txt"])]);
            parse(with(entries, "name", Some(Item::from(name)))).unwrap()
        };
        let one = named(b"\xcf\xe5\xf1\xed\xe8");
        let two = named(b"\xd1\xf2\xe8\xf5\xe8");
        assert_eq!(one.name(), two.name());
        assert_eq!(
            one.safe_path(0),
            Some(PathBuf::from("%CF%E5%F1%ED%E8/a.txt"))
        );
        assert_eq!(
            two.safe_path(0),
            Some(PathBuf::from("%D1%F2%E8%F5%E8/a.txt"))
        );
    }

    #[test]
    fn a_backslash_inside_a_torrent_name_that_is_not_utf8_is_no_separator() {
        // "表紙" in Shift-JIS.
        let entries = with(single(), "name", Some(Item::from(&b"\x95\x5c\x8e\x86"[..])));
        let info = parse(entries).unwrap();
        assert_eq!(info.name(), "\u{fffd}\u{fffd}\u{fffd}\u{fffd}");
        assert_eq!(info.safe_path(0), Some(PathBuf::from("%95%5C%8E%86")));
        // A slash still is one.
        let entries = with(single(), "name", Some(Item::from(&b"../up\xff"[..])));
        assert_eq!(
            parse(entries),
            Err(Error::UnsafeName(PathProblem::Separator))
        );
    }

    #[test]
    fn the_utf8_name_gets_the_same_checks() {
        let entries = with(single(), "name.utf-8", Some(Item::from("../up")));
        assert_eq!(
            parse(entries),
            Err(Error::UnsafeName(PathProblem::Separator))
        );
    }

    /// A file entry with a `path` in Latin-1 and the given `path.utf-8`.
    fn file_with_utf8_path(utf8: Item) -> Item {
        Item::dict([
            ("length", Item::from(5)),
            (
                "path",
                Item::list([Item::from("d"), Item::from(&b"caf\xe9"[..])]),
            ),
            ("path.utf-8", utf8),
        ])
    }

    #[test]
    fn the_utf8_path_is_preferred() {
        let utf8 = Item::list([Item::from("d"), Item::from("café")]);
        let info = parse(multi(vec![file_with_utf8_path(utf8)])).unwrap();
        assert_eq!(info.files()[0].path(), ["d", "café"]);
        // It is enough on its own.
        let only = Item::dict([
            ("length", Item::from(5)),
            ("path.utf-8", Item::list([Item::from("solo")])),
        ]);
        assert_eq!(
            parse(multi(vec![only])).unwrap().files()[0].path(),
            ["solo"]
        );
    }

    #[test]
    fn a_utf8_path_that_is_unusable_falls_back_to_the_path() {
        for bad in [
            Item::list([]),
            Item::from("d/x"),
            Item::list([Item::from(1)]),
            Item::list([Item::from("d"), Item::from(&b"\xff"[..])]),
        ] {
            let info = parse(multi(vec![file_with_utf8_path(bad)])).unwrap();
            assert_eq!(info.files()[0].path(), ["d", "caf\u{fffd}"]);
        }
    }

    /// One entry of `files` whose path parts are bytes in any encoding.
    fn file_at(length: i64, path: &[&[u8]]) -> Item {
        Item::dict([
            ("length", Item::from(length)),
            (
                "path",
                Item::list(path.iter().map(|part| Item::from(*part))),
            ),
        ])
    }

    #[test]
    fn names_that_are_not_utf8_stay_apart_on_disk() {
        // "Песня.mp3" and "Слово.mp3" in Windows-1251: five bytes that are
        // not UTF-8 each, so both are shown as the same five U+FFFD.
        let info = parse(multi(vec![
            file_at(3, &[b"\xcf\xe5\xf1\xed\xff.mp3"]),
            file_at(5, &[b"\xd1\xeb\xee\xe2\xee.mp3"]),
        ]))
        .unwrap();
        let shown = "\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}.mp3";
        assert_eq!(info.files()[0].path(), [shown]);
        assert_eq!(info.files()[1].path(), [shown]);
        assert_eq!(
            info.safe_path(0),
            Some(PathBuf::from("folder/%CF%E5%F1%ED%FF.mp3"))
        );
        assert_eq!(
            info.safe_path(1),
            Some(PathBuf::from("folder/%D1%EB%EE%E2%EE.mp3"))
        );
    }

    #[test]
    fn folders_that_are_not_utf8_stay_apart_on_disk() {
        // "Музыка" and "Фильмы" in Windows-1251, each with a `1.txt`.
        let info = parse(multi(vec![
            file_at(3, &[b"\xcc\xf3\xe7\xfb\xea\xe0", b"1.txt"]),
            file_at(5, &[b"\xd4\xe8\xeb\xfc\xec\xfb", b"1.txt"]),
            file_at(1, &[b"plain", b"1.txt"]),
        ]))
        .unwrap();
        assert_eq!(info.files()[0].path(), info.files()[1].path());
        let on_disk = |index| info.safe_path(index).unwrap();
        assert_eq!(
            on_disk(0),
            ["folder", "%CC%F3%E7%FB%EA%E0", "1.txt"]
                .iter()
                .collect::<PathBuf>()
        );
        assert_eq!(
            on_disk(1),
            ["folder", "%D4%E8%EB%FC%EC%FB", "1.txt"]
                .iter()
                .collect::<PathBuf>()
        );
        // Parts that are UTF-8 are not touched, in the same path or another.
        assert_eq!(
            on_disk(2),
            ["folder", "plain", "1.txt"].iter().collect::<PathBuf>()
        );
    }

    #[test]
    fn a_backslash_inside_a_name_that_is_not_utf8_is_no_separator() {
        // "表紙.jpg" in Shift-JIS: the second byte of the first character is
        // 0x5C, a backslash to anyone reading ASCII.
        let info = parse(multi(vec![file_at(3, &[b"\x95\x5c\x8e\x86.jpg"])])).unwrap();
        assert_eq!(
            info.files()[0].path(),
            ["\u{fffd}\u{fffd}\u{fffd}\u{fffd}.jpg"]
        );
        assert_eq!(
            info.safe_path(0),
            Some(PathBuf::from("folder/%95%5C%8E%86.jpg"))
        );
        // It is no way around the rules: the name it gives is one plain part.
        let info = parse(multi(vec![file_at(3, &[b"..\\..\\up\xff"])])).unwrap();
        assert_eq!(
            info.safe_path(0),
            Some(PathBuf::from("folder/..%5C..%5Cup%FF"))
        );
        // A slash is a separator in every encoding, and still refused.
        for path in [&b"../up\xff"[..], b"a/b\xff"] {
            assert_eq!(
                parse(multi(vec![file_at(3, &[path])])),
                Err(Error::UnsafePath {
                    file: 0,
                    problem: PathProblem::Separator
                })
            );
        }
        // In a name that is UTF-8 a backslash is one, as before.
        assert_eq!(
            parse(multi(vec![file_at(3, &[b"a\\b"])])),
            Err(Error::UnsafePath {
                file: 0,
                problem: PathProblem::Separator
            })
        );
    }

    #[test]
    fn names_that_are_not_utf8_cannot_be_given_twice_either() {
        let twice = || file_at(1, &[b"caf\xe9"]);
        assert_eq!(
            parse(multi(vec![twice(), twice()])),
            Err(Error::PathConflict(1))
        );
        // Nor can a name be taken that spells out an escaped one.
        let spelled = file_at(1, &[b"caf%E9"]);
        assert_eq!(
            parse(multi(vec![twice(), spelled])),
            Err(Error::PathConflict(1))
        );
    }

    #[test]
    fn the_utf8_path_gets_the_same_checks() {
        let utf8 = Item::list([Item::from(".."), Item::from("up")]);
        assert_eq!(
            parse(multi(vec![file_with_utf8_path(utf8)])),
            Err(Error::UnsafePath {
                file: 0,
                problem: PathProblem::ParentDir
            })
        );
    }

    /// What version 2 adds to an info dictionary: one file, `a.txt`.
    fn version_2_keys() -> [(&'static str, Item); 2] {
        let leaf = Item::dict([(
            "",
            Item::dict([
                ("length", Item::from(10)),
                ("pieces root", Item::from(vec![7; 32])),
            ]),
        )]);
        [
            ("meta version", Item::from(2)),
            ("file tree", Item::dict([("a.txt", leaf)])),
        ]
    }

    #[test]
    fn a_version_2_only_torrent_is_unsupported() {
        let mut entries = vec![
            ("name", Item::from("v2")),
            ("piece length", Item::from(16384)),
        ];
        entries.extend(version_2_keys());
        assert_eq!(parse(entries), Err(Error::Unsupported(Unsupported::V2Only)));
        // Either key is enough to tell.
        for key in ["meta version", "file tree"] {
            let mut entries = vec![("name", Item::from("v2"))];
            entries.extend(version_2_keys().into_iter().filter(|(k, _)| *k == key));
            assert_eq!(parse(entries), Err(Error::Unsupported(Unsupported::V2Only)));
        }
    }

    #[test]
    fn a_hybrid_torrent_is_read_as_version_1() {
        let mut entries = multi(vec![file(10, &["a.txt"])]);
        entries.extend(version_2_keys());
        let bytes = Item::dict(entries).encode();
        let info = Info::from_bytes(&bytes).unwrap();
        assert_eq!(info.files()[0].path(), ["a.txt"]);
        assert_eq!(info.total_length(), 10);
        assert_eq!(info.piece_count(), 3);
        // The version 1 hash covers the whole dictionary, version 2 keys included.
        assert_eq!(info.info_hash(), InfoHash::of(&bytes));
    }

    #[test]
    fn a_version_1_torrent_without_pieces_is_just_incomplete() {
        let entries = with(single(), "meta version", Some(Item::from(1)));
        assert_eq!(
            parse(with(entries, "pieces", None)),
            Err(Error::Missing("pieces"))
        );
    }

    #[test]
    fn padding_files_are_marked() {
        let pad = Item::dict([
            ("attr", Item::from("p")),
            ("length", Item::from(1)),
            ("path", Item::list([Item::from(".pad"), Item::from("1")])),
        ]);
        let hidden = Item::dict([
            ("attr", Item::from("hx")),
            ("length", Item::from(4)),
            ("path", Item::list([Item::from("b")])),
        ]);
        let info = parse(multi(vec![file(3, &["a"]), pad, hidden])).unwrap();
        let padding: Vec<bool> = info.files().iter().map(File::is_padding).collect();
        assert_eq!(padding, [false, true, false]);
        // Padding still takes its place in the data.
        assert_eq!(info.files()[2].offset(), 4);
        assert_eq!(info.total_length(), 8);
        // But none on disk.
        assert_eq!(info.safe_path(1), None);
        assert_eq!(info.files()[1].path(), [".pad", "1"]);
        assert_eq!(info.safe_path(2), Some(PathBuf::from("folder/b")));
        assert!(!parse(single()).unwrap().files()[0].is_padding());
    }

    /// A padding file of `length` bytes on the path BEP 47 recommends.
    fn pad(length: i64) -> Item {
        Item::dict([
            ("attr", Item::from("p")),
            ("length", Item::from(length)),
            (
                "path",
                Item::list([Item::from(".pad"), Item::from(length.to_string())]),
            ),
        ])
    }

    /// `entries` with pieces of 16 384 bytes and `count` piece hashes.
    fn with_large_pieces(entries: Vec<(&'static str, Item)>, count: u8) -> Info {
        let entries = with(entries, "piece length", Some(Item::from(16_384)));
        parse(with(entries, "pieces", Some(Item::from(hashes(count))))).unwrap()
    }

    #[test]
    fn padding_files_of_one_length_share_a_path() {
        // Every file but the last is padded to a piece boundary, so two
        // files of one length are followed by the same padding file.
        let entries = multi(vec![
            file(10_000, &["a"]),
            pad(6384),
            file(10_000, &["b"]),
            pad(6384),
            file(5, &["c"]),
        ]);
        let info = with_large_pieces(entries, 3);
        let files = info.files();
        assert_eq!(files[1].path(), [".pad", "6384"]);
        assert_eq!(files[3].path(), [".pad", "6384"]);
        assert!(files[1].is_padding() && files[3].is_padding());
        // Each content file starts on a piece boundary.
        assert_eq!(files[2].offset(), 16_384);
        assert_eq!(files[4].offset(), 32_768);
        assert_eq!(info.total_length(), 32_773);
        let on_disk: Vec<Option<PathBuf>> = (0..5).map(|index| info.safe_path(index)).collect();
        assert_eq!(
            on_disk,
            [
                Some(PathBuf::from("folder/a")),
                None,
                Some(PathBuf::from("folder/b")),
                None,
                Some(PathBuf::from("folder/c")),
            ]
        );
    }

    #[test]
    fn a_padding_file_needs_no_path() {
        let bare = || Item::dict([("attr", Item::from("p")), ("length", Item::from(1))]);
        let info = parse(multi(vec![
            file(3, &["a"]),
            bare(),
            file(3, &["b"]),
            bare(),
        ]))
        .unwrap();
        let files = info.files();
        assert!(files[1].is_padding() && files[3].is_padding());
        assert!(files[1].path().is_empty() && files[3].path().is_empty());
        assert_eq!((files[1].offset(), files[1].length()), (3, 1));
        assert_eq!(files[2].offset(), 4);
        assert_eq!(info.total_length(), 8);
        assert_eq!(info.safe_path(1), None);
        assert_eq!(info.safe_path(2), Some(PathBuf::from("folder/b")));
        // Only padding is let off.
        let hidden = Item::dict([("attr", Item::from("h")), ("length", Item::from(1))]);
        assert_eq!(parse(multi(vec![hidden])), Err(Error::Missing("path")));
    }

    #[test]
    fn a_path_given_for_a_padding_file_is_still_checked() {
        let pad_at = |path: Item| {
            let pad = Item::dict([
                ("attr", Item::from("p")),
                ("length", Item::from(1)),
                ("path", path),
            ]);
            parse(multi(vec![file(3, &["a"]), pad]))
        };
        let unsafe_path = |problem| Err(Error::UnsafePath { file: 1, problem });
        let parts = |parts: &[&str]| Item::list(parts.iter().map(|part| Item::from(*part)));
        assert_eq!(
            pad_at(parts(&["..", "1"])),
            unsafe_path(PathProblem::ParentDir)
        );
        assert_eq!(
            pad_at(parts(&["", "etc"])),
            unsafe_path(PathProblem::Absolute)
        );
        assert_eq!(
            pad_at(parts(&[".pad/1"])),
            unsafe_path(PathProblem::Separator)
        );
        assert_eq!(pad_at(parts(&[])), unsafe_path(PathProblem::Empty));
        assert_eq!(pad_at(Item::from(".pad")), Err(Error::WrongType("path")));
    }

    #[test]
    fn padding_is_never_in_the_way_of_content() {
        // A file where the padding has its folder, and one on its very path.
        let entries = multi(vec![
            file(1, &[".pad"]),
            pad(3),
            file(4, &["d", "x"]),
            Item::dict([
                ("attr", Item::from("p")),
                ("length", Item::from(4)),
                ("path", Item::list([Item::from("d"), Item::from("x")])),
            ]),
        ]);
        let info = parse(entries).unwrap();
        assert_eq!(info.safe_path(0), Some(PathBuf::from("folder/.pad")));
        assert_eq!(info.safe_path(1), None);
        assert_eq!(info.safe_path(2), Some(PathBuf::from("folder/d/x")));
        assert_eq!(info.safe_path(3), None);
        // Content is still held to it.
        let entries = multi(vec![file(1, &["x"]), pad(3), file(4, &["x"])]);
        assert_eq!(parse(entries), Err(Error::PathConflict(2)));
    }

    #[test]
    fn a_torrent_must_have_a_file() {
        assert_eq!(parse(multi(vec![])), Err(Error::NoFiles));
    }

    #[test]
    fn a_torrent_cannot_be_both_one_file_and_many() {
        let entries = with(single(), "files", Some(Item::list([file(10, &["a"])])));
        assert_eq!(parse(entries), Err(Error::LengthAndFiles));
    }

    #[test]
    fn files_must_be_well_formed() {
        let files = |value| parse(with(multi(vec![file(1, &["a"])]), "files", Some(value)));
        assert_eq!(files(Item::from("a")), Err(Error::WrongType("files")));
        assert_eq!(
            files(Item::list([Item::from("a")])),
            Err(Error::WrongType("file"))
        );
        let no_length = Item::dict([("path", Item::list([Item::from("a")]))]);
        assert_eq!(
            files(Item::list([no_length])),
            Err(Error::Missing("length"))
        );
        let no_path = Item::dict([("length", Item::from(1))]);
        assert_eq!(files(Item::list([no_path])), Err(Error::Missing("path")));
        let path_is_text = Item::dict([("length", Item::from(1)), ("path", Item::from("a"))]);
        assert_eq!(
            files(Item::list([path_is_text])),
            Err(Error::WrongType("path"))
        );
        let part_is_number = Item::dict([
            ("length", Item::from(1)),
            ("path", Item::list([Item::from(1)])),
        ]);
        assert_eq!(
            files(Item::list([part_is_number])),
            Err(Error::WrongType("path"))
        );
    }

    #[test]
    fn a_negative_file_length_is_rejected() {
        let entries = multi(vec![file(4, &["a"]), file(-4, &["b"])]);
        assert_eq!(parse(entries), Err(Error::NegativeLength(-4)));
    }

    #[test]
    fn lengths_that_overflow_are_rejected() {
        // Two of these still fit in 64 bits without a sign; three do not.
        let huge = |name| file(i64::MAX, &[name]);
        let entries = multi(vec![huge("a"), huge("b"), huge("c")]);
        assert_eq!(parse(entries), Err(Error::LengthOverflow));
        let entries = with(
            multi(vec![huge("a"), huge("b")]),
            "piece length",
            Some(Item::from(i64::MAX)),
        );
        let entries = with(entries, "pieces", Some(Item::from(hashes(2))));
        let info = parse(entries).unwrap();
        assert_eq!(info.total_length(), u64::MAX - 1);
        assert_eq!(info.files()[1].offset(), i64::MAX as u64);
    }

    #[test]
    fn the_piece_count_must_match_the_sum_of_the_files() {
        let entries = multi(vec![file(3, &["a"]), file(6, &["b"])]);
        let entries = with(entries, "pieces", Some(Item::from(hashes(2))));
        assert_eq!(
            parse(entries),
            Err(Error::PieceCount {
                expected: 3,
                found: 2
            })
        );
    }

    #[test]
    fn two_files_on_one_path_are_rejected() {
        let entries = multi(vec![
            file(1, &["d", "a"]),
            file(1, &["b"]),
            file(1, &["d", "a"]),
        ]);
        assert_eq!(parse(entries), Err(Error::PathConflict(2)));
        // The same once made safe for the disk.
        let entries = multi(vec![file(1, &["a:b"]), file(1, &["a_b"])]);
        assert_eq!(parse(entries), Err(Error::PathConflict(1)));
        // Letter case makes two names; the disk may disagree, the torrent does not.
        assert!(parse(multi(vec![file(1, &["README"]), file(1, &["readme"])])).is_ok());
    }

    #[test]
    fn a_file_cannot_also_be_a_folder() {
        let entries = multi(vec![file(1, &["a"]), file(1, &["a", "b"])]);
        assert_eq!(parse(entries), Err(Error::PathConflict(1)));
        let entries = multi(vec![file(1, &["a", "b"]), file(1, &["a"])]);
        assert_eq!(parse(entries), Err(Error::PathConflict(1)));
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
