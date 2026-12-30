//! What is taken for the torrent's own when a file has changed or was
//! replaced. The test says which pieces were there.

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use allmedia_torrent::{Metainfo, bencode::Item, storage::DiskStorage};

use super::*;
use crate::torrents::test_dir::TestDir;

const PIECE: usize = 16 * 1024;
static NEVER: AtomicBool = AtomicBool::new(false);

struct Stage {
    dir: TestDir,
    info: Info,
    content: Vec<u8>,
    /// The length of the first file. What is left is the second's, if there
    /// is one.
    first: usize,
}

/// What was there when a run ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    Clean,
    /// The state is that after the first of the pieces.
    Killed,
    /// There was no state yet.
    KilledEarly,
}

impl Stage {
    /// One file, or two in a folder, with bytes of which none is zero.
    fn new(name: &str, first: usize, second: usize) -> Self {
        let content: Vec<u8> = (0..first + second)
            .map(|at| (at * 7 / 5 % 251) as u8 + 1)
            .collect();
        let hashes = content.chunks(PIECE).map(InfoHash::of);
        let hashes: Vec<u8> = hashes.flat_map(|hash| *hash.as_bytes()).collect();
        let file = |name: &str, length: usize| {
            Item::dict([
                ("length", Item::from(length as i64)),
                ("path", Item::list([Item::from(name)])),
            ])
        };
        let files = match second {
            0 => ("length", Item::from(first as i64)),
            _ => ("files", Item::list([file("a", first), file("b", second)])),
        };
        let info = Item::dict([
            files,
            ("name", Item::from("t")),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let bytes = [&b"d4:info"[..], &info.encode(), b"e"].concat();
        let info = Metainfo::from_bytes(&bytes).unwrap().info().clone();
        Self {
            dir: TestDir::new(name),
            info,
            content,
            first,
        }
    }

    fn path(&self, file: usize) -> PathBuf {
        self.dir.join(self.info.safe_path(file).unwrap())
    }

    fn right(&self, file: usize) -> &[u8] {
        let (first, second) = self.content.split_at(self.first);
        [first, second][file]
    }

    /// Has these pieces downloaded, and gives what is known afterwards.
    fn run(&self, pieces: &[usize], stop: Stop) -> Past {
        let proofs = Arc::new(Mutex::new(Proofs::new()));
        let owners = Owners::new([], {
            let proofs = proofs.clone();
            move |file, note| {
                proofs.lock().unwrap().insert(file, Proof::of(note));
            }
        });
        let storage = DiskStorage::open_among(&*self.dir, &self.info, Selection::all(), owners);
        let storage = storage.unwrap();
        let mut saved = Vec::new();
        for (at, piece) in pieces.iter().enumerate() {
            let bytes = self.content.chunks(PIECE).nth(*piece).unwrap();
            let block = Block {
                index: *piece as u32,
                begin: 0,
                length: bytes.len() as u32,
            };
            storage.write_block(block, bytes).unwrap();
            assert!(storage.verify(block.index).unwrap());
            if stop == Stop::Clean || stop == Stop::Killed && at == 0 {
                saved = storage.save_state().unwrap();
            }
        }
        drop(storage);
        let proofs = proofs.lock().unwrap().clone();
        let mut origins = Origins::default();
        origins.note(&proofs);
        Past {
            origins,
            proofs,
            saved,
            is_last: stop == Stop::Clean,
        }
    }

    /// `told` is what the user has agreed to.
    fn settle(&self, past: &Past, told: &Told) -> Result<Vec<Origin>, Refusal> {
        let asks = Mending::Asks(told.clone());
        let marks = Marks::all(&self.info);
        let files: Vec<usize> = marks.wanted().collect();
        let settled = settle(&self.dir, &self.info, &marks, &files, past, &asks, &NEVER)?;
        for (file, origin) in &settled.origins {
            let is_own = matches!(origin, Origin::Made | Origin::Whole);
            assert_eq!(settled.proofs.contains_key(file), is_own);
        }
        Ok(settled.origins.into_iter().map(|(_, now)| now).collect())
    }

    fn remove(&self, past: &Past, all: bool) -> Option<PathBuf> {
        let removal = Removal {
            root: self.dir.to_path_buf(),
            info: self.info.clone(),
            past: past.clone(),
            is_apart: false,
            all,
        };
        removal.run(&NEVER)
    }
}

/// Puts another file there, and not other bytes in the one that was there.
fn replace(path: &Path, content: &[u8]) {
    let new = path.with_file_name("new");
    fs::write(&new, content).unwrap();
    fs::rename(new, path).unwrap();
}

fn touch(path: &Path) {
    let file = fs::File::options().write(true).open(path).unwrap();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(9);
    file.set_modified(later).unwrap();
}

/// For what no leave is asked.
fn refused(result: Result<Vec<Origin>, Refusal>) -> String {
    let refusal = result.unwrap_err();
    assert_eq!(refusal.told, []);
    refusal.failure.to_string()
}

/// The leave to mend the first file as it is now.
fn now_at(path: &Path) -> Told {
    vec![(0, FileMark::at(path).unwrap())]
}

const STOPS: [Stop; 3] = [Stop::Clean, Stop::Killed, Stop::KilledEarly];

/// The pieces that are there, with and without the one that gives the file
/// its full length.
const PIECES: [&[usize]; 3] = [&[0, 1, 2], &[0, 2, 5], &[5, 1]];

#[test]
fn another_file_at_the_place_of_an_unfinished_one_is_the_users() {
    let stage = Stage::new("place-replaced", 90_000, 0);
    let path = stage.path(0);
    // Different only where nothing of the torrent was.
    let mut edited = stage.right(0).to_vec();
    edited[3 * PIECE + 9] ^= 1;
    for stop in STOPS {
        for pieces in PIECES {
            for content in [&edited[..], b"mine"] {
                let past = stage.run(pieces, stop);
                replace(&path, content);
                let refused = refused(stage.settle(&past, &now_at(&path)));
                assert!(refused.contains("there is a file"), "{refused}");
                assert_eq!(stage.remove(&past, false), None);
                assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
                assert_eq!(fs::read(&path).unwrap(), content, "{stop:?} {pieces:?}");
                fs::remove_file(&path).unwrap();
            }
            // The very file is what the torrent wants, and the user's.
            let past = stage.run(pieces, stop);
            replace(&path, stage.right(0));
            assert_eq!(stage.settle(&past, &Told::new()).unwrap(), [Origin::Found]);
            stage.remove(&past, true);
            assert!(path.exists());
            fs::remove_file(&path).unwrap();
        }
    }
}

#[test]
fn an_unfinished_file_is_gone_on_with_whatever_ended_the_run() {
    let stage = Stage::new("place-unfinished", 90_000, 0);
    let path = stage.path(0);
    for stop in STOPS {
        for pieces in PIECES {
            for is_touched in [false, true] {
                let past = stage.run(pieces, stop);
                if is_touched {
                    touch(&path);
                }
                let now = stage.settle(&past, &Told::new()).unwrap();
                assert_eq!(now, [Origin::Made], "{stop:?} {pieces:?} {is_touched}");
                assert_eq!(stage.remove(&past, true), None);
                assert!(!path.exists());
            }
        }
    }
}

#[test]
fn what_was_written_into_an_unfinished_file_is_the_users() {
    let stage = Stage::new("place-written", 90_000, 0);
    let path = stage.path(0);
    let mut edited = stage.right(0).to_vec();
    edited[3 * PIECE + 9] ^= 1;
    for (stop, content) in [
        (Stop::Clean, &edited[..]),
        (Stop::Clean, b"mine"),
        (Stop::Killed, b"mine"),
    ] {
        let past = stage.run(&[0, 2, 5], stop);
        fs::write(&path, content).unwrap();
        let refused = refused(stage.settle(&past, &now_at(&path)));
        assert!(refused.contains("there is a file"), "{refused}");
        assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
        assert_eq!(fs::read(&path).unwrap(), content);
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn a_file_that_was_complete_once_is_known_after_a_crash() {
    // The first ends with a piece, and the second is not complete.
    let stage = Stage::new("place-whole", 2 * PIECE, 50_000);
    let path = stage.path(0);
    for stop in STOPS {
        let begun = || {
            let past = stage.run(&[0, 1, 3], stop);
            assert_eq!(past.origins.of(0), Origin::Whole);
            assert_eq!(past.origins.of(1), Origin::Made);
            past
        };
        let both = [Origin::Whole, Origin::Made];
        let past = begun();
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), both);
        touch(&path);
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), both);
        assert_eq!(stage.remove(&past, true), None);
        assert!(!stage.dir.join("t").exists());

        // A tag, written into the file.
        let past = begun();
        let mut edited = stage.right(0).to_vec();
        edited[9] ^= 1;
        fs::write(&path, &edited).unwrap();
        let refusal = stage.settle(&past, &Told::new()).unwrap_err();
        let words = refusal.failure.to_string();
        assert!(words.contains("has changed since"), "{words}");
        assert_eq!(refusal.told, now_at(&path));
        assert_eq!(stage.settle(&past, &refusal.told).unwrap(), both);
        // Changed once more: that is not what the user has heard of.
        touch(&path);
        assert!(stage.settle(&past, &refusal.told).is_err());
        assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
        assert_eq!(fs::read(&path).unwrap(), edited);

        // Another file is not to be mended, whatever the user has said.
        fs::remove_dir_all(stage.dir.join("t")).unwrap();
        let past = begun();
        replace(&path, &edited);
        let refused = refused(stage.settle(&past, &now_at(&path)));
        assert!(refused.contains("isn't the file"), "{refused}");
        assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
        assert_eq!(fs::read(&path).unwrap(), edited);
        fs::remove_dir_all(stage.dir.join("t")).unwrap();
    }
}

#[test]
fn the_user_hears_of_every_file_that_is_to_be_mended() {
    let stage = Stage::new("place-told", 2 * PIECE, 2 * PIECE);
    let past = stage.run(&[0, 1, 2, 3], Stop::Clean);
    let paths = [stage.path(0), stage.path(1)];
    let edit = |file: usize| {
        let mut content = stage.right(file).to_vec();
        content[9] ^= 1;
        fs::write(&paths[file], content).unwrap();
    };
    edit(0);
    let first = stage.settle(&past, &Told::new()).unwrap_err();
    assert_eq!(first.told, now_at(&paths[0]));
    // Of this one nobody has said a word.
    edit(1);
    let second = stage.settle(&past, &first.told).unwrap_err();
    let words = second.failure.to_string();
    assert!(words.contains(&*paths[1].to_string_lossy()), "{words}");
    assert!(!words.contains(&*paths[0].to_string_lossy()), "{words}");
    stage.settle(&past, &second.told).unwrap();
    let both = stage.settle(&past, &Told::new()).unwrap_err();
    let words = both.failure.to_string();
    for path in &paths {
        assert!(words.contains(&*path.to_string_lossy()), "{words}");
    }
    assert_eq!(both.told, second.told);
}

#[test]
fn nothing_is_read_any_more_when_it_is_called_off() {
    let stage = Stage::new("place-cancelled", 90_000, 0);
    let past = stage.run(&[0, 2, 5], Stop::Clean);
    touch(&stage.path(0));
    let marks = Marks::all(&stage.info);
    let ended = AtomicBool::new(true);
    let asks = Mending::Asks(Told::new());
    let result = settle(&stage.dir, &stage.info, &marks, &[0], &past, &asks, &ended);
    let cancelled = failures::of_storage(&Error::Cancelled);
    assert_eq!(*result.unwrap_err().failure, cancelled);
    let removal = Removal {
        root: stage.dir.to_path_buf(),
        info: stage.info.clone(),
        past,
        is_apart: false,
        all: true,
    };
    assert_eq!(removal.run(&ended), Some(stage.path(0)));
    assert!(stage.path(0).exists());
}
