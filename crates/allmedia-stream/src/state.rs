//! The state file: which pieces in a folder are complete.
//!
//! A small text file, one line per complete piece:
//!
//! ```text
//! allmedia-stream 2
//! seg-000000.ts 564 9f3ac0d2e41b7a55
//! seg-000002.ts 940 0c11d6a09e3b2f84
//! ```
//!
//! The fields are the piece's file name, its size in bytes and its identity
//! (see `pieces::identity`). A line is added only after the piece has its
//! final name, so the file never claims more than the folder holds. It is
//! not trusted the other way round either: a piece counts as complete only
//! if its line is whole, its identity is the one the playlist gives it now,
//! and its file is there with exactly that size.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::disk::Disk;

/// The state file's name inside the folder.
pub(crate) const FILE_NAME: &str = "stream.state";

/// The number goes up when older files must not be believed any more. In
/// version 1 an identity covered no more of a link than the file name at its
/// end, which two qualities of one video can share.
const HEADER: &str = "allmedia-stream 2";

/// What the state file says about one piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) size: u64,
    pub(crate) identity: u64,
}

/// Reads the state file of `folder`: file name to entry.
///
/// A folder without one is a folder with nothing complete. So is a file with
/// another header. A line that cannot be read is skipped: after a crash the
/// last line may be cut short, and a cut line must not count.
///
/// Blocks: call it through [`Disk::run`].
pub(crate) fn load(folder: &Path) -> io::Result<HashMap<String, Entry>> {
    let text = match fs::read(folder.join(FILE_NAME)) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(error),
    };
    Ok(parse(&text))
}

fn parse(text: &str) -> HashMap<String, Entry> {
    let mut entries = HashMap::new();
    // `split_inclusive` keeps the line ends, so a last line without one is
    // seen for what it is: not finished.
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(HEADER) {
        return entries;
    }
    for line in lines {
        let Some(line) = line.strip_suffix('\n') else {
            continue;
        };
        let mut fields = line.split(' ');
        let (Some(name), Some(size), Some(identity), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(size), true) = (size.parse(), identity.len() == 16) else {
            continue;
        };
        let Ok(identity) = u64::from_str_radix(identity, 16) else {
            continue;
        };
        // A later line for the same piece replaces an earlier one.
        entries.insert(name.to_owned(), Entry { size, identity });
    }
    entries
}

fn line(name: &str, entry: Entry) -> String {
    format!("{name} {} {:016x}\n", entry.size, entry.identity)
}

/// Starts the state file of `folder` afresh with the pieces that are known
/// to be complete, and returns it open for more lines.
///
/// The new file is written beside the old one and renamed over it, so there
/// is a whole state file at every moment, also when the disk is full.
///
/// Blocks: call it through [`Disk::run`].
pub(crate) fn start<'a>(
    folder: &Path,
    complete: impl Iterator<Item = (&'a str, Entry)>,
) -> io::Result<File> {
    let path = folder.join(FILE_NAME);
    let fresh = folder.join(format!("{FILE_NAME}.part"));
    let mut text = format!("{HEADER}\n");
    for (name, entry) in complete {
        text.push_str(&line(name, entry));
    }
    let written = File::create(&fresh)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_data()
        })
        .and_then(|()| fs::rename(&fresh, &path));
    if let Err(error) = written {
        let _ = fs::remove_file(&fresh);
        return Err(error);
    }
    OpenOptions::new().append(true).open(&path)
}

/// Removes the state file of `folder` if it lists no piece. True when the
/// folder is without one now: nothing in it is known to be complete.
///
/// A file with another header stays. It may list pieces in a way this
/// version cannot read.
///
/// Blocks.
pub(crate) fn remove_if_empty(folder: &Path) -> bool {
    let path = folder.join(FILE_NAME);
    let empty = format!("{HEADER}\n");
    match fs::metadata(&path) {
        Err(error) => error.kind() == io::ErrorKind::NotFound,
        // Its length first: a file with many pieces is not read for this.
        Ok(file) if file.len() == empty.len() as u64 => {
            fs::read(&path).is_ok_and(|text| text == empty.as_bytes())
                && fs::remove_file(&path).is_ok()
        }
        Ok(_) => false,
    }
}

/// The state file, open for adding lines.
#[derive(Debug)]
pub(crate) struct StateFile {
    path: PathBuf,
    file: Arc<File>,
    disk: Disk,
}

impl StateFile {
    /// `file` is what [`start`] returned for `folder`.
    pub(crate) fn new(folder: &Path, file: File, disk: Disk) -> Self {
        Self {
            path: folder.join(FILE_NAME),
            file: Arc::new(file),
            disk,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Records that a piece is complete under its final name.
    pub(crate) async fn record(&self, name: &str, entry: Entry) -> io::Result<()> {
        // One write for the whole line, so a line is either there or not
        // when the next fetch reads the file.
        let line = line(name, entry);
        let file = Arc::clone(&self.file);
        self.disk
            .run(move || (&*file).write_all(line.as_bytes()))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder::FolderLock;

    fn folder(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-stream-tests")
            .join(format!("state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a folder");
        folder
    }

    const A: Entry = Entry {
        size: 564,
        identity: 0x9f3a_c0d2_e41b_7a55,
    };
    const B: Entry = Entry {
        size: 0,
        identity: 0x11,
    };

    #[tokio::test]
    async fn what_is_recorded_is_read_back() {
        let folder = folder("round-trip");
        assert!(load(&folder).expect("readable").is_empty());

        let (disk, _idle) = Disk::new(FolderLock::of(&folder).await);
        let file = start(&folder, [("init.mp4", B)].into_iter()).expect("a state file");
        let state = StateFile::new(&folder, file, disk);
        state.record("seg-000000.ts", A).await.expect("a line");
        drop(state);

        let text = fs::read_to_string(folder.join(FILE_NAME)).expect("the file");
        assert_eq!(
            text,
            "allmedia-stream 2\ninit.mp4 0 0000000000000011\nseg-000000.ts 564 9f3ac0d2e41b7a55\n"
        );
        let entries = load(&folder).expect("readable");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries["init.mp4"], B);
        assert_eq!(entries["seg-000000.ts"], A);

        // Starting again keeps only what it is told to keep.
        start(&folder, [("seg-000000.ts", A)].into_iter()).expect("a state file");
        let entries = load(&folder).expect("readable");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries["seg-000000.ts"], A);
        fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[test]
    fn a_state_file_that_cannot_be_replaced_leaves_nothing_behind() {
        let folder = folder("stuck");
        // A folder in its place: the rename fails.
        fs::create_dir_all(folder.join(FILE_NAME).join("x")).expect("a folder");
        assert!(start(&folder, std::iter::empty()).is_err());
        let left: Vec<_> = fs::read_dir(&folder).expect("readable").collect();
        assert_eq!(left.len(), 1);
        fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[test]
    fn only_a_state_file_that_lists_nothing_is_removed() {
        let folder = folder("empty");
        assert!(remove_if_empty(&folder), "there is none");
        start(&folder, std::iter::empty()).expect("a state file");
        assert!(remove_if_empty(&folder));
        assert!(!folder.join(FILE_NAME).exists());

        start(&folder, [("seg-000000.ts", A)].into_iter()).expect("a state file");
        assert!(!remove_if_empty(&folder));
        for other in ["", "allmedia-stream 1\n", "allmedia-stream 9\n"] {
            fs::write(folder.join(FILE_NAME), other).expect("a file");
            assert!(!remove_if_empty(&folder), "{other:?}");
            assert!(folder.join(FILE_NAME).exists(), "{other:?}");
        }
        fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[test]
    fn a_line_cut_short_does_not_count() {
        let whole = "allmedia-stream 2\nseg-000000.ts 564 9f3ac0d2e41b7a55\n";
        assert_eq!(parse(whole).len(), 1);
        // Every way the last line can be cut: none of them is a piece.
        let last = "seg-000001.ts 940 0c11d6a09e3b2f84\n";
        for cut in 0..last.len() {
            let text = format!("{whole}{}", &last[..cut]);
            let entries = parse(&text);
            assert_eq!(entries.len(), 1, "cut at {cut}: {text:?}");
            assert_eq!(entries["seg-000000.ts"], A);
        }
        assert_eq!(parse(&format!("{whole}{last}")).len(), 2);
    }

    #[test]
    fn lines_that_are_not_ours_are_skipped() {
        let text = "allmedia-stream 2\n\
            \n\
            seg-000000.ts 564 9f3ac0d2e41b7a55 extra\n\
            seg-000001.ts many 9f3ac0d2e41b7a55\n\
            seg-000002.ts 5 9f3a\n\
            seg-000003.ts 5 zzzzzzzzzzzzzzzz\n\
            seg-000004.ts 7 00000000000000ff\n";
        let entries = parse(text);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries["seg-000004.ts"],
            Entry {
                size: 7,
                identity: 0xff
            }
        );
    }

    #[test]
    fn another_header_means_nothing_is_complete() {
        assert!(parse("").is_empty());
        assert!(parse("allmedia-stream 1\nseg-000000.ts 564 9f3ac0d2e41b7a55\n").is_empty());
        assert!(parse("allmedia-stream 9\nseg-000000.ts 564 9f3ac0d2e41b7a55\n").is_empty());
        assert!(parse("seg-000000.ts 564 9f3ac0d2e41b7a55\n").is_empty());
    }

    #[test]
    fn a_later_line_replaces_an_earlier_one() {
        let text = "allmedia-stream 2\n\
            seg-000000.ts 1 0000000000000001\n\
            seg-000000.ts 2 0000000000000002\n";
        assert_eq!(
            parse(text)["seg-000000.ts"],
            Entry {
                size: 2,
                identity: 2
            }
        );
    }
}
