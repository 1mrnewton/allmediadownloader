//! Knowing one's own partial file again.
//!
//! A partial file has the full length of the download from the start, so its
//! length says nothing about whose it is: with two disks swapped under one
//! path, or two files under each other's names, another download's parts
//! would be completed into a file that nobody ever sent. So a resume state
//! holds marks of what was written, and a download only goes on from a
//! partial file that has the same bytes at those places.
//!
//! ## Why marks of the content, and no file id
//!
//! There are three cases to tell apart: another file in the place of ours
//! (start over), our file changed by somebody (start over), and our file put
//! back from a copy (go on). The id of the file (device and inode) gets the
//! last two wrong: a file that was edited in place keeps its id, and a copy
//! has another. On Windows the standard library doesn't tell the id at all.
//! The time of the last change does not help either: a crash after the last
//! saved state moves it on, and so does copying. What is in the file gets all
//! three right, and it is cheap: the hash of the last blocks is made from
//! what is in memory for writing anyway, and the check reads 16 MiB at most,
//! whatever the size of the file.
//!
//! ## Before the first byte
//!
//! A state without a byte has no marks. Its file is empty, or has the room
//! that was reserved for the download and nothing in it. Only such a file is
//! taken for it ([`KnownBy::NoData`]): what has data in it is somebody
//! else's, whatever its length.
//!
//! ## What that can miss
//!
//! The file is divided into [`STRETCHES`] equal parts, and each keeps the
//! mark of what was written there last, up to [`BLOCK`] bytes. The ends of the
//! ranges are among them, where a download goes on. Somebody else's file has
//! other bytes in nearly any block. But an edit of a few bytes between two
//! marked blocks is not noticed. A small file that came fast hardly has such
//! places; a big one has many. To notice each edit, all that was saved would
//! have to be read again on every resume, which takes minutes for a big file
//! on a slow disk. For the same reason a file counts as one without data if
//! there is none in as many places all over it.

use std::{collections::BTreeMap, fs::File, io, path::Path};

use serde::{Deserialize, Serialize};

use crate::file::read_exact_at;

/// How many marks a file has at most.
const STRETCHES: u64 = 64;

/// The most bytes one mark covers: the default write buffer.
const BLOCK: usize = 256 * 1024;

/// What was written at one place of the partial file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    at: u64,
    len: u32,
    hash: u64,
}

impl Mark {
    /// The mark of `data`, written at `offset`. Of a long one the end.
    fn of(offset: u64, data: &[u8]) -> Self {
        let skipped = data.len().saturating_sub(BLOCK);
        let block = &data[skipped..];
        Self {
            at: offset + skipped as u64,
            len: block.len() as u32,
            hash: hash(block),
        }
    }

    /// The byte after the last one it covers. `None` if the mark can't be one
    /// of ours: it comes from a file.
    fn end(&self) -> Option<u64> {
        let is_block = (1..=BLOCK).contains(&(self.len as usize));
        self.at
            .checked_add(u64::from(self.len))
            .filter(|_| is_block)
    }

    fn is_in(&self, file: &File) -> io::Result<bool> {
        let mut block = vec![0; self.len as usize];
        match read_exact_at(file, &mut block, self.at) {
            Ok(()) => Ok(hash(&block) == self.hash),
            // Cut short since its length was looked at.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// FNV-1a, eight bytes at a time: a few gigabytes per second. It is there to
/// tell files apart that have nothing to do with each other, and not against
/// somebody who wants to be mistaken.
fn hash(data: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mix = |hash: u64, word: u64| (hash ^ word).wrapping_mul(PRIME).rotate_left(23);
    let (words, rest) = data.as_chunks::<8>();
    let hash = words.iter().fold(0xcbf2_9ce4_8422_2325, |hash, word| {
        mix(hash, u64::from_le_bytes(*word))
    });
    rest.iter().fold(hash, |hash, &b| mix(hash, u64::from(b)))
}

/// The marks of one partial file. See the module's documentation.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Mark>", into = "Vec<Mark>")]
pub struct Marks {
    /// By the offset, so that they are read in the order of the file.
    by_offset: BTreeMap<u64, Mark>,
}

impl From<Vec<Mark>> for Marks {
    fn from(marks: Vec<Mark>) -> Self {
        Self {
            by_offset: marks.into_iter().map(|mark| (mark.at, mark)).collect(),
        }
    }
}

impl From<Marks> for Vec<Mark> {
    fn from(marks: Marks) -> Self {
        marks.by_offset.into_values().collect()
    }
}

/// What is in the file at the place of a partial file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    Nothing,
    /// The file these marks were made of, as far as can be told, at its full
    /// length.
    Own,
    /// It can't be gone on with, but there is nothing in it to be careful
    /// with either: it is empty, or was cut short and has its own bytes in
    /// what is left. Also a file of another length when only that says whose
    /// it is, because the state comes from an older version.
    Spoilt,
    /// Another file, or this one and somebody has changed it.
    Anothers,
}

impl Marks {
    /// Whether there is nothing to know the file by.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_offset.is_empty()
    }

    /// Notes what was written to a file of `total` bytes. `data` must never be
    /// written over again.
    pub(crate) fn note(&mut self, total: u64, offset: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mark = Mark::of(offset, data);
        let stretch = total.div_ceil(STRETCHES).max(1);
        let place = |mark: &Mark| (mark.at + u64::from(mark.len) - 1) / stretch;
        let here = place(&mark);
        // Those of the same stretch end in it, so they begin at most a block
        // before it.
        let first = (here * stretch).saturating_sub(BLOCK as u64);
        let older: Vec<u64> = (self.by_offset.range(first..(here + 1) * stretch))
            .filter(|(_, mark)| place(mark) == here)
            .map(|(&at, _)| at)
            .collect();
        for at in older {
            self.by_offset.remove(&at);
        }
        self.by_offset.insert(mark.at, mark);
    }

    /// Whether `file`, which has `len` of `total` bytes, has these marks.
    fn are_in(&self, file: &File, len: u64, total: u64) -> io::Result<bool> {
        let mut known = false;
        for mark in self.by_offset.values() {
            match mark.end() {
                Some(end) if end <= len => {}
                // What it covers was cut off.
                Some(end) if end <= total => continue,
                _ => return Ok(false),
            }
            if !mark.is_in(file)? {
                return Ok(false);
            }
            known = true;
        }
        Ok(known)
    }
}

/// How a download knows its partial file again.
#[derive(Debug, Clone, Copy)]
pub(crate) enum KnownBy<'a> {
    /// By what was written to it. There is at least one mark.
    Marks(&'a Marks),
    /// Nothing was written to it.
    NoData,
    /// By its length alone, as versions did that made no marks.
    Length,
}

impl KnownBy<'_> {
    /// Looks for the file of `total` bytes at `path`. Blocks.
    pub(crate) fn look(self, path: &Path, total: u64) -> io::Result<Found> {
        let there = match std::fs::metadata(path) {
            Ok(there) => there,
            Err(e) => {
                return match e.kind() {
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Ok(Found::Nothing),
                    _ => Err(e),
                };
            }
        };
        if !there.is_file() {
            return Ok(match self {
                Self::Length => Found::Spoilt,
                Self::Marks(_) | Self::NoData => Found::Anothers,
            });
        }
        // Without opening it, where that says enough.
        match (self, there.len()) {
            (_, 0) => Ok(Found::Spoilt),
            (Self::Length, len) if len == total => Ok(Found::Own),
            (Self::Length, _) => Ok(Found::Spoilt),
            (Self::NoData, len) if len != total => Ok(Found::Anothers),
            _ => {
                #[cfg(feature = "slow-disk")]
                crate::slow_disk::wait(crate::slow_disk::Slow::Read, path);
                self.look_into(&File::open(path)?, total)
            }
        }
    }

    /// The same for a file that is open. Blocks.
    pub(crate) fn look_into(self, file: &File, total: u64) -> io::Result<Found> {
        let len = file.metadata()?.len();
        let is_known = match self {
            _ if len == 0 => return Ok(Found::Spoilt),
            Self::Marks(marks) => marks.are_in(file, len, total)?,
            Self::NoData => len == total && has_no_data(file, len)?,
            Self::Length => true,
        };
        Ok(match is_known {
            true if len == total => Found::Own,
            true => Found::Spoilt,
            false => Found::Anothers,
        })
    }
}

/// Whether there are only zeros in `file`, which has `len` bytes: in all of
/// it if it is small, or else in [`STRETCHES`] places from the first byte to
/// the last.
///
/// How much room the file takes up on the disk would tell the same without
/// reading, but not everywhere: some file systems count it only once the
/// data is on the disk, and others give a file all of its room at once.
fn has_no_data(file: &File, len: u64) -> io::Result<bool> {
    let block = BLOCK as u64;
    let last = len.saturating_sub(block);
    let step = last.div_ceil(STRETCHES - 1).max(block);
    let mut data = vec![0; BLOCK.min(len as usize)];
    for n in 0..STRETCHES {
        let at = (n * step).min(last);
        match read_exact_at(file, &mut data, at) {
            Ok(()) if data.iter().all(|&byte| byte == 0) => {}
            Ok(()) => return Ok(false),
            // Cut short since its length was looked at.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        }
        if at == last {
            break;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const KIB: usize = 1024;

    /// Bytes that don't repeat, other ones for each `seed`.
    fn content(seed: u64, len: usize) -> Vec<u8> {
        let word = |n: usize| hash(&(n as u64 ^ (seed << 40)).to_le_bytes()).to_le_bytes();
        (0..len.div_ceil(8)).flat_map(word).take(len).collect()
    }

    /// Written from the start in pieces of `piece`, up to `end`.
    fn written(content: &[u8], piece: usize, end: usize) -> Marks {
        let mut marks = Marks::default();
        for (n, data) in content[..end].chunks(piece).enumerate() {
            marks.note(content.len() as u64, (n * piece) as u64, data);
        }
        marks
    }

    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(name: &str, content: &[u8]) -> Self {
            let name = format!("allmedia-engine-marks-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, content).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn a_file_is_known_by_what_is_in_it() {
        let own = content(1, 1000 * KIB);
        let total = own.len() as u64;
        // The rest of it is zeros, as long as nothing was written there.
        let mut half = own.clone();
        half[512 * KIB..].fill(0);
        let marks = written(&own, 64 * KIB, 512 * KIB);
        let look = |name: &str, content: &[u8]| {
            let file = TempFile::new(name, content);
            KnownBy::Marks(&marks).look(&file.0, total).unwrap()
        };

        assert_eq!(look("own", &half), Found::Own);
        assert_eq!(look("others", &content(2, 1000 * KIB)), Found::Anothers);
        assert_eq!(look("zeros", &vec![0; 1000 * KIB]), Found::Anothers);
        assert_eq!(
            look("other-length", &content(2, 700 * KIB)),
            Found::Anothers
        );
        assert_eq!(look("cut", &half[..300 * KIB]), Found::Spoilt);
        assert_eq!(look("cut-early", &half[..10]), Found::Anothers);
        assert_eq!(look("empty", b""), Found::Spoilt);
        let nowhere = std::env::temp_dir().join("allmedia-engine-marks-nowhere");
        let known_by = KnownBy::Marks(&marks);
        assert_eq!(known_by.look(&nowhere, total).unwrap(), Found::Nothing);
        let folder = std::env::temp_dir();
        assert_eq!(known_by.look(&folder, total).unwrap(), Found::Anothers);

        // One byte is another, wherever: such a small file is all marked.
        for at in [0, 70 * KIB, 512 * KIB - 1] {
            let mut edited = half.clone();
            edited[at] ^= 1;
            assert_eq!(look("edited", &edited), Found::Anothers, "{at}");
        }
    }

    #[test]
    fn without_marks_the_length_decides() {
        let file = TempFile::new("no-marks", &content(1, 100));
        let look = |total| KnownBy::Length.look(&file.0, total).unwrap();
        assert_eq!(look(100), Found::Own);
        assert_eq!(look(101), Found::Spoilt);
    }

    #[test]
    fn before_the_first_byte_only_a_file_without_data_is_the_own() {
        let look = |content: &[u8], total: usize| {
            let file = TempFile::new("no-data", content);
            KnownBy::NoData.look(&file.0, total as u64).unwrap()
        };
        // From one that is read once to one that is read in some places only.
        for len in [1, BLOCK, BLOCK + 1, 64 * BLOCK, 64 * BLOCK + 1, 80 * BLOCK] {
            let mut file = vec![0; len];
            assert_eq!(look(&file, len), Found::Own, "{len}");
            assert_eq!(look(&file, len + 1), Found::Anothers, "{len}");
            for at in [0, len - 1] {
                file[at] = 1;
                assert_eq!(look(&file, len), Found::Anothers, "{len}: {at}");
                file[at] = 0;
            }
            assert_eq!(look(&content(1, len), len), Found::Anothers, "{len}");
        }
        assert_eq!(look(b"", 100), Found::Spoilt);
        let look = |path: &Path| KnownBy::NoData.look(path, 100).unwrap();
        let folder = std::env::temp_dir();
        assert_eq!(look(&folder), Found::Anothers);
        assert_eq!(look(&folder.join("allmedia-nowhere")), Found::Nothing);

        // In a small one no byte is passed over.
        let mut file = vec![0; 3 * BLOCK + 5];
        for at in (0..file.len()).step_by(BLOCK / 3) {
            file[at] = 1;
            let there = TempFile::new("one-byte", &file);
            let found = KnownBy::NoData.look(&there.0, file.len() as u64);
            assert_eq!(found.unwrap(), Found::Anothers, "{at}");
            file[at] = 0;
        }
    }

    #[test]
    fn a_long_download_has_a_bounded_number_of_marks_all_over_it() {
        let total = 1 << 30;
        let data = vec![7; 100 * KIB];
        let mut marks = Marks::default();
        // Eight ranges that grow at the same time.
        let range = total / 8;
        for n in 0..range / data.len() as u64 {
            for start in 0..8 {
                marks.note(total, start * range + n * data.len() as u64, &data);
            }
            assert!(marks.by_offset.len() <= STRETCHES as usize);
        }
        assert_eq!(marks.by_offset.len(), STRETCHES as usize);
        let ends: Vec<u64> = marks.by_offset.values().filter_map(Mark::end).collect();
        for pair in ends.windows(2) {
            assert!(pair[1] - pair[0] <= 2 * total / STRETCHES, "{pair:?}");
        }
        // Writes may be bigger than a block, and then their end is marked.
        marks.note(total, 0, &vec![1; 3 * BLOCK]);
        let long = marks.by_offset[&(2 * BLOCK as u64)];
        assert_eq!(long.end(), Some(3 * BLOCK as u64));
    }

    #[test]
    fn marks_survive_being_saved_and_nonsense_is_no_match() {
        let own = content(3, 100 * KIB);
        let marks = written(&own, 10 * KIB, 100 * KIB);
        let text = serde_json::to_string(&marks).unwrap();
        assert_eq!(serde_json::from_str::<Marks>(&text).unwrap(), marks);

        let file = TempFile::new("nonsense", &own);
        for (at, len) in [(u64::MAX, 9), (0, 0), (0, u32::MAX), (100 * KIB as u64, 1)] {
            let text = format!(r#"[{{"at":{at},"len":{len},"hash":1}}]"#);
            let marks: Marks = serde_json::from_str(&text).unwrap();
            let found = KnownBy::Marks(&marks).look(&file.0, own.len() as u64);
            let found = found.unwrap();
            assert_eq!(found, Found::Anothers, "{at} {len}");
        }
    }
}
