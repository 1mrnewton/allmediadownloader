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
    io,
    path::{Path, PathBuf},
};

use tokio::{
    fs::{self, File, OpenOptions},
    io::AsyncWriteExt,
};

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
pub(crate) async fn load(folder: &Path) -> io::Result<HashMap<String, Entry>> {
    let text = match fs::read(folder.join(FILE_NAME)).await {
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

/// The state file, open for adding lines.
#[derive(Debug)]
pub(crate) struct StateFile {
    path: PathBuf,
    file: File,
}

impl StateFile {
    /// Starts the state file of `folder` afresh with the pieces that are
    /// known to be complete, and leaves it open for more.
    ///
    /// The new file is written beside the old one and renamed over it, so
    /// there is a whole state file at every moment.
    pub(crate) async fn start(folder: &Path, complete: &[(&str, Entry)]) -> io::Result<Self> {
        let path = folder.join(FILE_NAME);
        let fresh = folder.join(format!("{FILE_NAME}.part"));
        let mut text = format!("{HEADER}\n");
        for (name, entry) in complete {
            text.push_str(&line(name, *entry));
        }
        let mut file = File::create(&fresh).await?;
        file.write_all(text.as_bytes()).await?;
        file.sync_data().await?;
        drop(file);
        fs::rename(&fresh, &path).await?;

        let file = OpenOptions::new().append(true).open(&path).await?;
        Ok(Self { path, file })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Records that a piece is complete under its final name.
    pub(crate) async fn record(&mut self, name: &str, entry: Entry) -> io::Result<()> {
        // One write for the whole line, then through to the system, so a
        // line is either there or not when the next fetch reads the file.
        self.file.write_all(line(name, entry).as_bytes()).await?;
        self.file.flush().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(load(&folder).await.expect("readable").is_empty());

        let mut state = StateFile::start(&folder, &[("init.mp4", B)])
            .await
            .expect("a state file");
        state.record("seg-000000.ts", A).await.expect("a line");
        drop(state);

        let text = std::fs::read_to_string(folder.join(FILE_NAME)).expect("the file");
        assert_eq!(
            text,
            "allmedia-stream 2\ninit.mp4 0 0000000000000011\nseg-000000.ts 564 9f3ac0d2e41b7a55\n"
        );
        let entries = load(&folder).await.expect("readable");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries["init.mp4"], B);
        assert_eq!(entries["seg-000000.ts"], A);

        // Starting again keeps only what it is told to keep.
        let state = StateFile::start(&folder, &[("seg-000000.ts", A)])
            .await
            .expect("a state file");
        drop(state);
        let entries = load(&folder).await.expect("readable");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries["seg-000000.ts"], A);
        std::fs::remove_dir_all(&folder).expect("cleaned up");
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
