//! What is taken for the torrent's own when a file has changed or was
//! replaced. The test says which pieces were there.

#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use allmedia_torrent::{Metainfo, bencode::Item, storage::DiskStorage};

use super::*;
use crate::torrents::test_dir::TestDir;

const BLOCK: usize = 16 * 1024;
const PIECE: usize = BLOCK;
static NEVER: AtomicBool = AtomicBool::new(false);

struct Stage {
    dir: TestDir,
    info: Info,
    /// The length of a piece.
    piece: usize,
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
        Self::of(name, PIECE, first, second)
    }

    fn of(name: &str, piece: usize, first: usize, second: usize) -> Self {
        match second {
            0 => Self::with(name, piece, &[first]),
            _ => Self::with(name, piece, &[first, second]),
        }
    }

    /// A file for each length.
    fn with(name: &str, piece: usize, lengths: &[usize]) -> Self {
        let content: Vec<u8> = (0..lengths.iter().sum())
            .map(|at| (at * 7 / 5 % 251) as u8 + 1)
            .collect();
        let hashes = content.chunks(piece).map(InfoHash::of);
        let hashes: Vec<u8> = hashes.flat_map(|hash| *hash.as_bytes()).collect();
        let file = |name: &str, length: usize| {
            Item::dict([
                ("length", Item::from(length as i64)),
                ("path", Item::list([Item::from(name)])),
            ])
        };
        let files = match lengths {
            [only] => ("length", Item::from(*only as i64)),
            [first, second] => ("files", Item::list([file("a", *first), file("b", *second)])),
            many => {
                let files = many.iter().enumerate();
                let files = files.map(|(at, length)| file(&at.to_string(), *length));
                ("files", Item::list(files))
            }
        };
        let info = Item::dict([
            files,
            ("name", Item::from("t")),
            ("piece length", Item::from(piece as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let bytes = [&b"d4:info"[..], &info.encode(), b"e"].concat();
        let info = Metainfo::from_bytes(&bytes).unwrap().info().clone();
        Self {
            dir: TestDir::new(name),
            info,
            piece,
            content,
            first: lengths[0],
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
        self.run_into(pieces, &[], stop)
    }

    /// The same, and these blocks have come of others, each given by its
    /// piece and its number in that. No state was saved after them, unless
    /// the end is a clean one.
    fn run_into(&self, pieces: &[usize], blocks: &[(usize, usize)], stop: Stop) -> Past {
        let proofs = Arc::new(Mutex::new(Proofs::new()));
        let owners = Owners::new([], {
            let proofs = proofs.clone();
            move |file, note| {
                proofs.lock().unwrap().insert(file, Proof::of(note));
            }
        });
        let storage = DiskStorage::open_among(&*self.dir, &self.info, Selection::all(), owners);
        let storage = storage.unwrap();
        let write = |piece: usize, at: usize| {
            let bytes = self.content.chunks(self.piece).nth(piece).unwrap();
            let bytes = bytes.chunks(BLOCK).nth(at).unwrap();
            let block = Block {
                index: piece as u32,
                begin: (at * BLOCK) as u32,
                length: bytes.len() as u32,
            };
            storage.write_block(block, bytes).unwrap();
        };
        let mut saved = Vec::new();
        for (at, piece) in pieces.iter().enumerate() {
            let size = storage.layout().piece_size(*piece as u32).unwrap();
            (0..(size as usize).div_ceil(BLOCK)).for_each(|at| write(*piece, at));
            assert!(storage.verify(*piece as u32).unwrap());
            if stop == Stop::Killed && at == 0 {
                saved = storage.save_state().unwrap();
            }
        }
        for (piece, at) in blocks {
            write(*piece, *at);
        }
        if stop == Stop::Clean {
            saved = storage.save_state().unwrap();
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

    fn removal(&self, past: &Past, all: bool) -> Removal {
        Removal {
            root: self.dir.to_path_buf(),
            info: self.info.clone(),
            past: past.clone(),
            is_apart: false,
            folders: Vec::new(),
            all,
        }
    }

    fn remove(&self, past: &Past, all: bool) -> Option<PathBuf> {
        self.removal(past, all).run(&NEVER)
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

/// What a [`Sight`] has cost.
#[derive(Debug, Default, PartialEq)]
struct Cost {
    /// The pieces that were held against their hashes, in order.
    verified: Vec<u32>,
    /// How often the file was opened that was opened most.
    opened: usize,
}

thread_local! {
    /// The last one of this thread.
    static COST: RefCell<Cost> = RefCell::default();
}

pub(super) fn note_sight(sight: &Sight<'_>) {
    let mut verified = sight.verified.take();
    verified.sort_unstable();
    let whole = sight.whole.borrow();
    let opened = |file| {
        // To hold its bytes against the hash the sight opens it by itself.
        sight.storage.times_opened(file) as usize + usize::from(whole.contains_key(&file))
    };
    let opened = (0..sight.info.files().len()).map(opened).max();
    let cost = Cost {
        verified,
        opened: opened.unwrap_or(0),
    };
    COST.set(cost);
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
    // Of one block each, and of four.
    for (name, piece) in [("place-written", BLOCK), ("place-written-4", 4 * BLOCK)] {
        let length = 5 * piece + 9_000;
        let stage = Stage::of(name, piece, length, 0);
        let path = stage.path(0);
        // In a piece that is missing, in one that is there and in one that is
        // on its way.
        let edited = [3, 0, 1].map(|at| {
            let mut edited = stage.right(0).to_vec();
            edited[at * piece + 9] ^= 1;
            edited
        });
        let others = [length, length / 2, 2 * length, 4].map(|length| vec![7; length]);
        let tagged = [stage.right(0), b"TAG"].concat();
        let mut last = stage.right(0).to_vec();
        last[length - 1] ^= 1;
        let cut = stage.right(0)[..length - 5].to_vec();
        let blocks: &[(usize, usize)] = match piece {
            BLOCK => &[],
            _ => &[(1, 0), (1, 2), (4, 3)],
        };
        for stop in STOPS {
            for content in edited.iter().chain(&others).chain([&tagged, &last, &cut]) {
                let past = stage.run_into(&[0, 2, 5], blocks, stop);
                fs::write(&path, content).unwrap();
                let refused = refused(stage.settle(&past, &now_at(&path)));
                assert!(refused.contains("there is a file"), "{refused}");
                assert_eq!(stage.remove(&past, false), None);
                assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
                let length = content.len();
                assert!(fs::read(&path).unwrap() == *content, "{stop:?} {length}");
                fs::remove_file(&path).unwrap();
            }
        }
    }
}

impl Stage {
    /// The app is cut off when it has noted that it makes this file, and
    /// before it has noted that it did.
    fn cut_off_making(&self, past: &mut Past, file: usize) {
        fs::create_dir_all(self.path(file).parent().unwrap()).unwrap();
        past.proofs.insert(file, Proof::Making);
        past.origins.note(&past.proofs);
        past.is_last = false;
    }
}

#[test]
fn an_empty_file_that_was_about_to_be_made_is_the_torrents() {
    // Two blocks of four files each, in one piece.
    let stage = Stage::with("place-just-made", 2 * BLOCK, &[4096; 8]);
    let next = stage.path(4);
    let begun = |stop| {
        let mut past = stage.run_into(&[], &[(0, 0)], stop);
        assert!(!next.exists());
        stage.cut_off_making(&mut past, 4);
        past
    };
    let marks = Marks::all(&stage.info);
    let files: Vec<usize> = marks.wanted().collect();
    let asks = Mending::Asks(Told::new());
    // With a state that was saved before that file, and with none.
    for stop in [Stop::Clean, Stop::KilledEarly] {
        let past = begun(stop);
        fs::write(&next, b"").unwrap();
        let settled = settle(
            &stage.dir,
            &stage.info,
            &marks,
            &files,
            &past,
            &asks,
            &NEVER,
        );
        let settled = settled.unwrap();
        let mut made = vec![Origin::Made; 5];
        made.resize(8, Origin::Unknown);
        let now: Vec<Origin> = settled.origins.iter().map(|(_, now)| *now).collect();
        assert_eq!(now, made, "{stop:?}");

        // It gets its bytes, and the app is cut off once more. From the first
        // of them on it has to be known which file it is.
        let past = Past {
            origins: settled.origins.into_iter().collect(),
            proofs: settled.proofs,
            ..past
        };
        let owners = Owners::new(past.origins.owners(), |file, _| assert!(file > 4));
        let storage = DiskStorage::open_among(&*stage.dir, &stage.info, Selection::all(), owners);
        let block = Block {
            index: 0,
            begin: BLOCK as u32,
            length: BLOCK as u32,
        };
        let storage = storage.unwrap();
        storage.write_block(block, &stage.content[BLOCK..]).unwrap();
        drop(storage);
        (5..8).for_each(|file| fs::remove_file(stage.path(file)).unwrap());
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), made);
        assert_eq!(stage.remove(&past, true), None);
        assert!(!stage.dir.join("t").exists());

        for all in [true, false] {
            let past = begun(stop);
            fs::write(&next, b"").unwrap();
            assert_eq!(stage.remove(&past, all), None);
            assert!(!stage.dir.join("t").exists(), "{stop:?} {all}");
        }
    }
}

/// Somebody has deleted a complete file while the torrent ran, and it was about
/// to make it anew.
#[test]
fn an_empty_file_in_place_of_a_complete_one_is_the_torrents() {
    let stage = Stage::new("place-made-anew", 2 * PIECE, 2 * PIECE);
    let first = stage.path(0);
    let begun = || {
        let mut past = stage.run(&[0, 1, 2], Stop::Clean);
        assert_eq!(past.origins.of(0), Origin::Whole);
        stage.cut_off_making(&mut past, 0);
        fs::write(&first, b"").unwrap();
        past
    };
    let past = begun();
    let now = stage.settle(&past, &Told::new()).unwrap();
    assert_eq!(now, [Origin::Made, Origin::Made]);
    assert_eq!(COST.take().verified, [0; 0], "there is nothing to read");
    fs::remove_dir_all(stage.dir.join("t")).unwrap();
    for all in [true, false] {
        let past = begun();
        assert_eq!(stage.remove(&past, all), None);
        assert!(!stage.dir.join("t").exists(), "{all}");
    }
}

#[test]
fn a_file_with_a_byte_in_it_is_not_the_one_that_was_about_to_be_made() {
    let stage = Stage::with("place-not-made", 2 * BLOCK, &[4096; 8]);
    let next = stage.path(4);
    for stop in [Stop::Clean, Stop::KilledEarly] {
        let mut past = stage.run_into(&[], &[(0, 0)], stop);
        stage.cut_off_making(&mut past, 4);
        fs::write(&next, b"m").unwrap();
        let refused = refused(stage.settle(&past, &Told::new()));
        assert!(refused.contains("there is a file"), "{refused}");
        assert_eq!(stage.remove(&past, true).as_ref(), Some(&next));
        assert_eq!(stage.remove(&past, false), None);
        assert_eq!(fs::read(&next).unwrap(), b"m");
        assert!(!stage.path(0).exists());
        fs::remove_file(&next).unwrap();
    }
}

#[test]
fn a_file_that_was_never_made_leaves_no_folder() {
    let stage = Stage::with("place-never-made", 2 * BLOCK, &[4096; 8]);
    for all in [true, false] {
        let mut past = Past {
            origins: Origins::default(),
            proofs: Proofs::new(),
            saved: Vec::new(),
            is_last: false,
        };
        stage.cut_off_making(&mut past, 0);
        let now = stage.settle(&past, &Told::new()).unwrap();
        assert_eq!(now, [Origin::Unknown; 8]);
        assert!(stage.dir.join("t").exists());
        assert_eq!(stage.remove(&past, all), None);
        assert!(!stage.dir.join("t").exists());

        // The torrent has run since, and got nothing: then nobody knows any
        // more that it was about to make a file.
        fs::create_dir(stage.dir.join("t")).unwrap();
        let past = Past {
            origins: now.into_iter().enumerate().collect(),
            proofs: Proofs::new(),
            saved: Vec::new(),
            is_last: true,
        };
        assert_eq!(stage.remove(&past, all), None);
        assert!(!stage.dir.join("t").exists());
    }
}

#[test]
fn a_file_that_is_to_be_empty_is_complete_once_it_is_there() {
    let stage = Stage::with("place-empty", BLOCK, &[BLOCK, 0, BLOCK]);
    let empty = stage.path(1);
    for all in [true, false] {
        let mut past = stage.run(&[0], Stop::KilledEarly);
        stage.cut_off_making(&mut past, 1);
        fs::write(&empty, b"").unwrap();
        let now = stage.settle(&past, &Told::new()).unwrap();
        assert_eq!(now, [Origin::Whole, Origin::Made, Origin::Unknown]);
        assert_eq!(stage.remove(&past, all), None);
        // As any other that is complete: it goes if the user wants that.
        assert_eq!(empty.exists(), !all);
        assert_eq!(stage.path(0).exists(), !all);
    }
}

/// The other files take long to look at, or it does itself.
#[test]
fn what_changes_between_the_look_and_the_removal_stays() {
    let stage = Stage::new("place-late", 2 * PIECE, 50_000);
    let [whole, begun] = [0, 1].map(|file| stage.path(file));
    let edit = |path: &Path| {
        let mut content = fs::read(path).unwrap();
        content[9] ^= 1;
        fs::write(path, content).unwrap();
        touch(path);
    };
    let put = |path: &Path| replace(path, &fs::read(path).unwrap());
    for change in [&edit as &dyn Fn(&Path), &put] {
        for changed in [&whole, &begun] {
            let past = stage.run(&[0, 1, 3], Stop::Killed);
            let removal = stage.removal(&past, true);
            let storage = DiskStorage::open(&*stage.dir, &stage.info, Selection::only([]));
            let own = removal.own(&storage.unwrap(), &NEVER).unwrap();
            assert_eq!(own.len(), 2);
            change(changed);
            let content = fs::read(changed).unwrap();
            assert_eq!(removal.delete(&own, None).as_ref(), Some(changed));
            assert_eq!(fs::read(changed).unwrap(), content);
            assert_eq!([&whole, &begun].iter().filter(|p| p.exists()).count(), 1);
            fs::remove_dir_all(stage.dir.join("t")).unwrap();
        }
    }
}

#[test]
fn an_unfinished_file_is_gone_on_with_also_in_the_middle_of_a_piece() {
    // The second file begins in the last block of piece 1.
    let first = 8 * BLOCK - 100;
    let stage = Stage::of("place-on-its-way", 4 * BLOCK, first, 9 * BLOCK);
    let made = [Origin::Made, Origin::Made];
    for stop in STOPS {
        for blocks in [
            &[(1, 0), (2, 1)][..],
            &[(1, 0), (1, 1), (1, 2), (3, 0)],
            &[(1, 3)],
            &[(1, 3), (1, 1), (4, 0)],
        ] {
            for all in [false, true] {
                let past = stage.run_into(&[0], blocks, stop);
                let now = stage.settle(&past, &Told::new()).unwrap();
                for (now, was) in now.iter().zip(&made) {
                    let is_there = *now != Origin::Unknown;
                    assert!(!is_there || now == was, "{stop:?} {blocks:?}");
                }
                assert_eq!(now[0], Origin::Made);
                assert_eq!(stage.remove(&past, all), None);
                assert!(!stage.dir.join("t").exists(), "{stop:?} {blocks:?} {all}");
            }
        }
    }
}

#[test]
fn what_happens_to_a_file_does_not_make_its_neighbour_the_users() {
    // They share piece 1.
    let stage = Stage::of("place-neighbour", 4 * BLOCK, 6 * BLOCK, 11 * BLOCK);
    let [first, second] = [0, 1].map(|file| stage.path(file));
    let edit = || {
        let mut content = stage.right(0).to_vec();
        content[9] ^= 1;
        content.extend(b"TAG");
        fs::write(&first, content).unwrap();
    };
    let delete = || fs::remove_file(&first).unwrap();
    for (change, now_first) in [
        (&edit as &dyn Fn(), Origin::Whole),
        (&delete, Origin::Unknown),
    ] {
        for stop in STOPS {
            let past = stage.run_into(&[1, 0, 3], &[(2, 0)], stop);
            assert_eq!(past.origins.of(0), Origin::Whole);
            change();
            let told = match now_first {
                Origin::Whole => now_at(&first),
                _ => Told::new(),
            };
            let now = stage.settle(&past, &told).unwrap();
            assert_eq!(now, [now_first, Origin::Made], "{stop:?}");
            assert_eq!(stage.remove(&past, true).is_some(), first.exists());
            assert!(!second.exists(), "{stop:?}");
            let _ = fs::remove_dir_all(stage.dir.join("t"));
        }
    }

    // With no piece that is right there is nothing to say whose it is.
    let past = stage.run_into(&[1, 0], &[], Stop::Killed);
    edit();
    fs::write(&second, vec![7; 2 * BLOCK]).unwrap();
    refused(stage.settle(&past, &now_at(&first)));
    stage.remove(&past, true);
    assert!(first.exists() && second.exists());
}

#[test]
fn a_change_to_an_unfinished_file_does_not_make_its_neighbour_the_users() {
    // They share piece 1. All of that has come, and nobody had looked at it.
    let shared = [(1, 0), (1, 1), (1, 2), (1, 3)];
    let flip = |at: usize| {
        move |content: &mut Vec<u8>| {
            content[9] ^= 1;
            content[at] ^= 1;
        }
    };
    let cut = |content: &mut Vec<u8>| {
        content[9] ^= 1;
        content.pop();
    };
    let add = |content: &mut Vec<u8>| {
        content[9] ^= 1;
        content.extend(b"TAG");
    };
    // The second has pieces of its own, or none.
    let long = 11 * BLOCK;
    let short = 2 * BLOCK;
    for (second, change, is_told) in [
        (long, &flip(3 * BLOCK) as &dyn Fn(&mut Vec<u8>), true),
        (long, &cut, true),
        (long, &add, true),
        (short, &cut, true),
        (short, &add, true),
        // Nothing says which of the two it was.
        (short, &flip(BLOCK), false),
    ] {
        let stage = Stage::of("place-both-begun", 4 * BLOCK, 6 * BLOCK, second);
        let [first, other] = [0, 1].map(|file| stage.path(file));
        for stop in [Stop::Killed, Stop::KilledEarly] {
            let pieces: &[usize] = if second == long { &[0, 2] } else { &[0] };
            let past = stage.run_into(pieces, &shared, stop);
            assert_eq!([0, 1].map(|file| past.origins.of(file)), [Origin::Made; 2]);
            let mut content = stage.right(1).to_vec();
            change(&mut content);
            fs::write(&other, &content).unwrap();
            // Only the one that was changed is in the way.
            let words = refused(stage.settle(&past, &Told::new()));
            let named = if is_told { &other } else { &first };
            assert!(words.contains(&*named.to_string_lossy()), "{words}");
            assert_eq!(stage.remove(&past, true).as_ref(), Some(named));
            assert_eq!(first.exists(), !is_told, "{stop:?}");
            assert_eq!(fs::read(&other).unwrap(), content);
            fs::remove_dir_all(stage.dir.join("t")).unwrap();

            // Another file in its place tells as much.
            let past = stage.run_into(pieces, &shared, stop);
            replace(&other, &content);
            assert_eq!(stage.remove(&past, true).as_ref(), Some(&other));
            assert!(!first.exists() && other.exists());
            fs::remove_dir_all(stage.dir.join("t")).unwrap();
        }
    }
}

#[test]
fn a_file_that_has_come_to_its_end_before_a_crash_is_no_partial_one() {
    // The last piece was written, and nobody had looked at it yet.
    let stage = Stage::of("place-all-there", 4 * BLOCK, 7 * BLOCK, 0);
    let path = stage.path(0);
    for stop in [Stop::Killed, Stop::KilledEarly] {
        let past = stage.run_into(&[0], &[(1, 0), (1, 1), (1, 2)], stop);
        assert_eq!(past.origins.of(0), Origin::Made);
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), [Origin::Made]);
        assert_eq!(stage.remove(&past, false), None);
        assert_eq!(fs::read(&path).unwrap(), stage.right(0));
        assert_eq!(stage.remove(&past, true), None);
        assert!(!path.exists());
    }
}

/// The limit that `Removal::run` tells of.
#[test]
fn what_is_written_into_a_piece_on_its_way_passes_for_the_torrents() {
    let stage = Stage::of("place-limit", 4 * BLOCK, 90_000, 0);
    let path = stage.path(0);
    let past = stage.run_into(&[], &[(0, 0), (0, 2)], Stop::KilledEarly);
    let mut content = fs::read(&path).unwrap();
    content[9] ^= 1;
    fs::write(&path, &content).unwrap();
    assert_eq!(stage.settle(&past, &Told::new()).unwrap(), [Origin::Made]);
    // With all of its blocks there, it is seen.
    content[BLOCK..2 * BLOCK].fill(7);
    content.resize(4 * BLOCK, 7);
    fs::write(&path, &content).unwrap();
    refused(stage.settle(&past, &Told::new()));
}

/// What `Removal::run` says about blocks of zeros, and about a file that is
/// shorter than a piece.
#[test]
fn what_lacks_a_block_in_each_piece_passes_for_the_torrents() {
    let piece = 4 * BLOCK;
    let stage = Stage::of("place-zeros", piece, 3 * piece, 0);
    let path = stage.path(0);
    let mut edited = stage.right(0).to_vec();
    edited[piece + 9] ^= 1;
    let full = edited.clone();
    edited[piece + BLOCK..piece + 2 * BLOCK].fill(0);
    let mut others = vec![7; 3 * piece];
    others.chunks_mut(piece).for_each(|p| p[..BLOCK].fill(0));
    let short = vec![7; piece - BLOCK];
    let has_state = [Stop::Killed, Stop::KilledEarly];
    for (content, stops, goes) in [
        (&full, &has_state[..], false),
        (&edited, &has_state, true),
        (&others, &has_state[1..], true),
        (&short, &has_state[1..], true),
        // The first piece was there when the state was saved.
        (&others, &has_state[..1], false),
        (&short, &has_state[..1], false),
        // It ends in the middle of a block.
        (&short[1..].to_vec(), &has_state, false),
    ] {
        for stop in stops {
            let past = stage.run(&[0], *stop);
            fs::write(&path, content).unwrap();
            assert_eq!(stage.settle(&past, &Told::new()).is_ok(), goes, "{stop:?}");
            assert_eq!(stage.remove(&past, true).is_none(), goes, "{stop:?}");
            assert_eq!(path.exists(), !goes);
            let _ = fs::remove_file(&path);
        }
    }
}

/// The disk may lack what has come since the state was saved, but not what
/// the state names: it is saved after that has got there.
#[test]
fn what_a_power_failure_has_taken_is_downloaded_again() {
    let piece = 4 * BLOCK;
    let stage = Stage::of("place-power", piece, 5 * piece, 0);
    let path = stage.path(0);
    let lose = |from: usize, to: usize| {
        let mut content = fs::read(&path).unwrap();
        content[from..to].fill(0);
        fs::write(&path, content).unwrap();
    };
    for stop in [Stop::Killed, Stop::KilledEarly] {
        let past = stage.run_into(&[0, 1, 2], &[(3, 0)], stop);
        // The last blocks of two pieces, and then the end of the file.
        lose(piece + BLOCK, 2 * piece);
        lose(3 * piece - BLOCK, 3 * piece);
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), [Origin::Made]);
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_len((2 * piece + BLOCK) as u64).unwrap();
        assert_eq!(stage.settle(&past, &Told::new()).unwrap(), [Origin::Made]);
        assert_eq!(stage.remove(&past, true), None);
        assert!(!path.exists());

        // The limit that `Rest` tells of.
        let past = stage.run(&[0, 1], stop);
        lose(2 * piece - 4096, 2 * piece);
        refused(stage.settle(&past, &Told::new()));
        assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
        fs::remove_file(&path).unwrap();
    }
    // Of a piece of the state nothing is lost, so somebody has written there.
    let past = stage.run(&[0, 1], Stop::Killed);
    lose(BLOCK, piece);
    refused(stage.settle(&past, &Told::new()));
    assert_eq!(stage.remove(&past, true).as_ref(), Some(&path));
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

/// To see whether it is long enough, to be hashed, and to look for a block that
/// is missing or for its own bytes, from both sides. In between it is closed:
/// only so many files are open at once.
const OPENED: usize = 4;

#[test]
fn a_piece_is_looked_at_once_however_many_files_share_it() {
    const FILES: usize = 2000;
    const LENGTH: usize = 4096;
    let blocks_of_half = FILES / 2 * LENGTH / BLOCK;
    // All files in one piece, or in two.
    for blocks in [512, 256] {
        let name = format!("place-many-{blocks}");
        let stage = Stage::with(&name, blocks * BLOCK, &[LENGTH; FILES]);
        let pieces: Vec<u32> = (0..stage.info.piece_count() as u32).collect();
        assert_eq!(pieces.len(), 512 / blocks);
        let folder = stage.dir.join("t");
        let count = || fs::read_dir(&folder).map_or(0, Iterator::count);
        // One half of each piece, so that every file that is there shares its
        // piece with one that is not.
        let half: Vec<(usize, usize)> = (0..blocks_of_half)
            .map(|at| (at % pieces.len(), at / pieces.len()))
            .collect();
        let begun = || {
            let past = stage.run_into(&[], &half, Stop::KilledEarly);
            assert_eq!((count(), past.proofs.len()), (FILES / 2, FILES / 2));
            past
        };
        let looked_once = |what: &str| {
            let cost = COST.take();
            assert_eq!(cost.verified, pieces, "{what}");
            assert!(cost.opened <= OPENED, "{what}: {}", cost.opened);
        };

        // Nobody has touched them: it goes on, or they go.
        for all in [true, false] {
            let past = begun();
            let now = stage.settle(&past, &Told::new()).unwrap();
            looked_once("a start");
            let made = now.iter().filter(|now| **now == Origin::Made).count();
            assert_eq!(made, FILES / 2);
            assert_eq!(stage.remove(&past, all), None);
            looked_once("a removal");
            assert_eq!(count(), 0);
        }

        // Nothing is missing any more, but the first and the last are not as
        // they were. Each of the others asks whether a neighbour is to blame.
        let all: Vec<(usize, usize)> = (0..FILES * LENGTH / BLOCK)
            .map(|at| (at / blocks, at % blocks))
            .collect();
        let past = stage.run_into(&[], &all, Stop::KilledEarly);
        for at in [0, FILES - 1] {
            let mut content = fs::read(stage.path(at)).unwrap();
            content.extend(b"TAG");
            fs::write(stage.path(at), content).unwrap();
        }
        refused(stage.settle(&past, &Told::new()));
        assert!(stage.remove(&past, true).is_some());
        looked_once("a removal with a changed file");
        assert!(stage.path(0).exists() && stage.path(FILES - 1).exists());
        fs::remove_dir_all(&folder).unwrap();

        // All of them were complete, and have another time by now.
        let numbers: Vec<usize> = pieces.iter().map(|piece| *piece as usize).collect();
        for stop in [Stop::Clean, Stop::KilledEarly] {
            let past = stage.run(&numbers, stop);
            (0..FILES).for_each(|at| touch(&stage.path(at)));
            let now = stage.settle(&past, &Told::new()).unwrap();
            looked_once("a start with whole files");
            assert!(now.iter().all(|now| *now == Origin::Whole));
            // The same files, of which nobody knows anything.
            let unknown = Past {
                origins: Origins::default(),
                proofs: Proofs::new(),
                saved: Vec::new(),
                is_last: true,
            };
            let now = stage.settle(&unknown, &Told::new()).unwrap();
            looked_once("a start with files of somebody else");
            assert!(now.iter().all(|now| *now == Origin::Found));
            assert_eq!(stage.remove(&past, true), None);
            looked_once("a removal of whole files");
            assert_eq!(count(), 0);
        }

        // It was stopped in the middle, and they have another time.
        let past = stage.run_into(&[], &half, Stop::Clean);
        let there = (0..FILES).map(|at| stage.path(at));
        there
            .filter(|path| path.exists())
            .for_each(|path| touch(&path));
        assert!(stage.remove(&past, true).is_some());
        let cost = COST.take();
        assert!(cost.verified.len() <= pieces.len(), "{cost:?}");
        assert!(cost.opened <= OPENED, "{cost:?}");
        fs::remove_dir_all(&folder).unwrap();
    }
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
    let removal = stage.removal(&past, true);
    assert_eq!(removal.run(&ended), Some(stage.path(0)));
    assert!(stage.path(0).exists());
}
