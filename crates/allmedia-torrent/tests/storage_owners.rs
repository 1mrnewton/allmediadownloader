//! A folder in which some of the files are somebody else's.

#![allow(clippy::unwrap_used)]

mod common;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use allmedia_torrent::peer::Block;
use allmedia_torrent::storage::{DiskStorage, Error, Note, Owner, Owners, Selection, Storage};
use support::{Folder, Torrent, check, left_in_part};

const KIB: usize = 1024;
/// Whatever that is, it is not what the torrent has.
const MINE: &[u8] = b"mine";

/// Pieces 0 and 1 are the first file's, with a part of the second in 1. Of
/// that one is also 2, and the third begins in 3.
fn three() -> Torrent {
    let files = [("a", 24 * KIB), ("b", 32 * KIB), ("c", 40 * KIB)];
    Torrent::new("t", 16 * KIB, &files)
}

type Made = Arc<Mutex<Vec<usize>>>;

fn open(
    torrent: &Torrent,
    folder: &Folder,
    selection: Selection,
    owners: &[Owner],
) -> (Result<DiskStorage, Error>, Made) {
    let made = Made::default();
    let root = folder.root();
    let owners = Owners::new(owners.iter().copied(), {
        let (made, root) = (made.clone(), root.clone());
        move |file, note| {
            if !matches!(note, Note::Made(_)) {
                return;
            }
            // It is there, and there is nothing in it yet.
            let path = root.join("t").join(["a", "b", "c"][file]);
            assert_eq!(fs::read(path).unwrap(), b"");
            made.lock().unwrap().push(file);
        }
    });
    let storage = DiskStorage::open_among(root, &torrent.info, selection, owners);
    (storage, made)
}

fn put(folder: &Folder, name: &str, content: &[u8]) -> PathBuf {
    let path = folder.root().join("t").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // As from a download elsewhere: another file, not other bytes in this one.
    let new = folder.outer().join("new");
    fs::write(&new, content).unwrap();
    fs::rename(new, &path).unwrap();
    path
}

fn is_in_the_way(result: Result<(), Error>, path: &PathBuf) {
    assert!(
        matches!(&result, Err(Error::InTheWay(at)) if at == path),
        "{result:?}"
    );
}

#[test]
fn a_file_is_the_torrents_once_the_storage_has_made_it() {
    let torrent = three();
    let folder = Folder::new();
    let (storage, made) = open(&torrent, &folder, Selection::all(), &[]);
    let storage = storage.unwrap();
    assert!(made.lock().unwrap().is_empty());
    torrent.fetch(&storage, 0);
    assert_eq!(*made.lock().unwrap(), [0]);

    // That one has come since the storage was opened.
    let path = put(&folder, "b", MINE);
    let block = torrent.blocks(2)[0];
    is_in_the_way(storage.write_block(block, torrent.data_of(block)), &path);
    assert_eq!(fs::read(&path).unwrap(), MINE);
    assert_eq!(*made.lock().unwrap(), [0]);
    drop(storage);

    // And here nobody knows of it.
    let owners = [Owner::Torrent, Owner::Torrent, Owner::Unknown];
    fs::remove_file(&path).unwrap();
    let (storage, made) = open(&torrent, &folder, Selection::all(), &owners);
    let storage = storage.unwrap();
    // It was not there, so this is another.
    put(&folder, "b", MINE);
    is_in_the_way(storage.write_block(block, torrent.data_of(block)), &path);
    fs::remove_file(&path).unwrap();
    torrent.fetch(&storage, 2);
    assert_eq!(*made.lock().unwrap(), [1]);
}

#[test]
fn the_owner_hears_of_a_file_before_it_is_there() {
    let torrent = three();
    let folder = Folder::new();
    let path = |name: &str| folder.root().join("t").join(name);
    // Each note, and how long the file was right then.
    let told = Arc::new(Mutex::new(Vec::new()));
    let owners = Owners::new([], {
        let (told, paths) = (told.clone(), ["a", "b", "c"].map(path));
        move |file, note| {
            let length = fs::metadata(&paths[file]).ok().map(|found| found.len());
            let what = match note {
                Note::Making => "making",
                Note::Made(_) => "made",
                Note::Whole(_) => "whole",
            };
            told.lock().unwrap().push((file, what, length));
        }
    });
    let storage =
        DiskStorage::open_among(folder.root(), &torrent.info, Selection::all(), owners).unwrap();
    let told = || std::mem::take(&mut *told.lock().unwrap());
    torrent.fetch(&storage, 0);
    assert_eq!(told(), [(0, "making", None), (0, "made", Some(0))]);

    // One that somebody else has put there is not about to be made, also if
    // there is nothing in it.
    let path = put(&folder, "b", b"");
    let block = torrent.blocks(2)[0];
    is_in_the_way(storage.write_block(block, torrent.data_of(block)), &path);
    assert_eq!(told(), []);
}

#[test]
fn the_owner_hears_of_a_file_when_its_last_piece_has_passed() {
    let torrent = three();
    let folder = Folder::new();
    let path = |name: &str| folder.root().join("t").join(name);
    // With the time of the last change that the note told.
    let whole = Arc::new(Mutex::new(Vec::new()));
    let open = |selection, owners: &[Owner]| {
        let whole = whole.clone();
        let owners = Owners::new(owners.iter().copied(), move |file, note| {
            if let Note::Whole(found) = note {
                whole
                    .lock()
                    .unwrap()
                    .push((file, found.modified().unwrap()));
            }
        });
        DiskStorage::open_among(folder.root(), &torrent.info, selection, owners).unwrap()
    };
    let told = || std::mem::take(&mut *whole.lock().unwrap());
    let changed = |name: &str| fs::metadata(path(name)).unwrap().modified().unwrap();

    let storage = open(Selection::only([0]), &[]);
    torrent.fetch(&storage, 0);
    assert_eq!(told(), []);
    torrent.fetch(&storage, 1);
    assert_eq!(told(), [(0, changed("a"))]);
    // The first bytes of the second are in the side file until it is wanted.
    storage.set_selection(Selection::only([0, 1])).unwrap();
    torrent.fetch(&storage, 2);
    assert_eq!(told(), []);
    torrent.fetch(&storage, 3);
    assert_eq!(told(), [(1, changed("b"))]);
    drop(storage);

    // After a crash a check finds them. That of the user is nobody's news.
    let owners = [Owner::Torrent, Owner::User, Owner::Torrent];
    let storage = open(Selection::all(), &owners);
    let before = changed("a");
    check(&storage);
    assert_eq!(told(), [(0, before)]);
    check(&storage);
    assert_eq!(told(), [], "once");
}

#[test]
fn a_file_nobody_wants_and_somebody_has_stays_as_it_is() {
    let torrent = three();
    let folder = Folder::new();
    // Right, but for its first byte, which is in a piece of the first file.
    let mut content = torrent.files[1].clone();
    content[0] ^= 1;
    let path = put(&folder, "b", &content);
    let (storage, made) = open(&torrent, &folder, Selection::only([0]), &[]);
    let storage = storage.unwrap();
    // What is right in it is found, and can be given to others.
    assert_eq!(support::missing(&check(&storage).0), [0, 1, 3, 4, 5]);
    assert_eq!(torrent.fetch_wanted(&storage), [0, 1]);
    for block in [torrent.blocks(1)[0], torrent.blocks(2)[0]] {
        assert_eq!(storage.read_block(block).unwrap(), torrent.data_of(block));
    }
    assert_eq!(*made.lock().unwrap(), [0]);
    assert_eq!(fs::read(&path).unwrap(), content);
    let saved = storage.save_state().unwrap();
    // Wanted, it would get its bytes out of the side file.
    is_in_the_way(storage.set_selection(Selection::all()), &path);
    assert_eq!(fs::read(&path).unwrap(), content);
    drop(storage);

    // Another one has come. What was right in the first is not in this.
    put(&folder, "b", MINE);
    let owners = [Owner::Torrent];
    let (storage, _) = open(&torrent, &folder, Selection::only([0]), &owners);
    let storage = storage.unwrap();
    let never = AtomicBool::new(false);
    let have = storage.resume(&saved, &mut |_| (), &never).unwrap();
    assert_eq!(support::missing(&have), [2, 3, 4, 5]);
}

#[test]
fn a_right_file_of_the_user_is_read_and_never_written_to() {
    let torrent = three();
    let folder = Folder::new();
    let path = put(&folder, "a", &torrent.files[0]);
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    let owners = [Owner::User];
    let (storage, made) = open(&torrent, &folder, Selection::all(), &owners);
    let storage = storage.unwrap();
    assert_eq!(support::missing(&check(&storage).0), [1, 2, 3, 4, 5]);
    // The second piece has bytes of both.
    assert_eq!(torrent.fetch_wanted(&storage), [1, 2, 3, 4, 5]);
    assert_eq!(*made.lock().unwrap(), [1, 2]);
    let after = fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(
        (fs::read(&path).unwrap(), after),
        (torrent.files[0].clone(), before)
    );

    // It changes while a piece that it is in is still to come: no peer can
    // send one that is right with this.
    fs::remove_file(folder.root().join("t/b")).unwrap();
    let (storage, _) = open(&torrent, &folder, Selection::all(), &owners);
    let storage = storage.unwrap();
    let mut content = torrent.files[0].clone();
    content.push(0);
    content[20 * KIB] ^= 1;
    fs::write(&path, &content).unwrap();
    let block = torrent.blocks(1)[0];
    storage.write_block(block, torrent.data_of(block)).unwrap();
    is_in_the_way(storage.verify(1).map(|_| ()), &path);
    assert_eq!(fs::read(&path).unwrap(), content);
}

#[test]
fn a_file_that_takes_the_place_of_the_torrents_is_not_written_to() {
    let torrent = three();
    let folder = Folder::new();
    let (storage, _) = open(&torrent, &folder, Selection::all(), &[]);
    let storage = storage.unwrap();
    torrent.fetch(&storage, 0);
    torrent.fetch(&storage, 3);
    let state = storage.save_state().unwrap();
    let left = |saved: &[u8]| {
        let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([]));
        left_in_part(&storage.unwrap(), saved)
    };
    assert_eq!(left(&state), [0, 1, 2]);

    // While the storage has it open, and when it opens it again.
    torrent.fetch(&storage, 4);
    let path = put(&folder, "c", MINE);
    let state = storage.save_state().unwrap();
    assert_eq!(left(&state), [0, 1], "that one is not from the torrent");
    let block = torrent.blocks(5)[0];
    is_in_the_way(storage.write_block(block, torrent.data_of(block)), &path);
    assert_eq!(fs::read(&path).unwrap(), MINE);
    // The others go on.
    torrent.fetch(&storage, 1);

    // It is open here, so the bytes go to the one that is gone.
    #[cfg(unix)]
    {
        let path = put(&folder, "b", MINE);
        let block = torrent.blocks(2)[0];
        storage.write_block(block, torrent.data_of(block)).unwrap();
        is_in_the_way(storage.verify(2).map(|_| ()), &path);
        assert_eq!(fs::read(&path).unwrap(), MINE);
    }
}

#[test]
fn what_somebody_has_put_into_an_empty_file_stays() {
    let torrent = Torrent::new("t", 16 * KIB, &[("a", 9), ("b", 0)]);
    let folder = Folder::new();
    let (storage, made) = open(&torrent, &folder, Selection::all(), &[]);
    torrent.fetch(&storage.unwrap(), 0);
    assert_eq!(*made.lock().unwrap(), [0, 1]);
    let path = folder.root().join("t/b");
    fs::write(&path, MINE).unwrap();
    for (owner, is_refused) in [
        (Owner::Torrent, false),
        (Owner::User, false),
        (Owner::Unknown, true),
    ] {
        let owners = [Owner::Torrent, owner];
        let (storage, _) = open(&torrent, &folder, Selection::all(), &owners);
        let result = storage.unwrap().create_empty_files();
        if is_refused {
            is_in_the_way(result, &path);
        } else {
            result.unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), MINE);
    }
}

/// The files that are not as they were in this state. `None` if it is none.
fn changed(storage: &DiskStorage, state: &[u8]) -> Option<Vec<usize>> {
    let since = storage.since(state).unwrap()?;
    let files = 0..storage.layout().file_count();
    Some(files.filter(|file| since.is_changed(*file)).collect())
}

fn still_has(storage: &DiskStorage, state: &[u8], file: usize) -> bool {
    let since = storage.since(state).unwrap().unwrap();
    let still_has = since.still_has(file, |piece| storage.verify(piece));
    still_has.unwrap()
}

#[test]
fn a_file_that_has_changed_is_told_from_the_one_that_was_left() {
    let torrent = three();
    let folder = Folder::new();
    let (storage, _) = open(&torrent, &folder, Selection::all(), &[]);
    let storage = storage.unwrap();
    for piece in [0, 1, 3] {
        torrent.fetch(&storage, piece);
    }
    let state = storage.save_state().unwrap();
    drop(storage);
    let plain = || DiskStorage::open(folder.root(), &torrent.info, Selection::only([])).unwrap();
    assert_eq!(changed(&plain(), &state), Some(vec![]));
    assert_eq!(changed(&plain(), b""), None);

    // The same bytes, others in what was there, and one that is longer.
    let path = |name: &str| folder.root().join("t").join(name);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    let change = |name: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let mut content = fs::read(path(name)).unwrap();
        change(&mut content);
        fs::write(path(name), content).unwrap();
        let file = fs::File::options().write(true).open(path(name)).unwrap();
        file.set_modified(later).unwrap();
    };
    change("a", &|_| ());
    assert_eq!(changed(&plain(), &state), Some(vec![0]));
    assert!(still_has(&plain(), &state, 0));
    change("b", &|content| content[0] ^= 1);
    change("c", &|content| content.push(0));
    assert_eq!(changed(&plain(), &state), Some(vec![0, 1, 2]));
    for file in [1, 2] {
        assert!(!still_has(&plain(), &state, file));
    }
    // It has gone, which is no other file at its place.
    fs::remove_file(path("a")).unwrap();
    assert_eq!(changed(&plain(), &state), Some(vec![1, 2]));
}

#[test]
fn a_file_that_was_written_over_is_told_from_the_one_that_was_left() {
    let torrent = three();
    let folder = Folder::new();
    let (storage, _) = open(&torrent, &folder, Selection::all(), &[]);
    let storage = storage.unwrap();
    // The last piece gives the third file its full length. One is missing.
    torrent.fetch(&storage, 3);
    torrent.fetch(&storage, 5);
    let state = storage.save_state().unwrap();
    drop(storage);
    let path = folder.root().join("t/c");
    let as_left = fs::read(&path).unwrap();
    let right = &torrent.files[2];
    assert_eq!(as_left.len(), right.len());
    let in_the_missing = 20 * KIB;
    let mut edited = right.clone();
    edited[in_the_missing] ^= 1;
    let mut spoilt = as_left.clone();
    spoilt[39 * KIB] ^= 1;
    let others = vec![7; right.len()];
    for (content, is_the_same) in [
        (&as_left, true),
        (right, true),
        (&edited, false),
        (&spoilt, false),
        (&others, false),
        (&MINE.to_vec(), false),
    ] {
        // Into the same file: nothing but the bytes can tell.
        fs::write(&path, content).unwrap();
        let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([]));
        let storage = storage.unwrap();
        assert_eq!(still_has(&storage, &state, 2), is_the_same);
        // What the caller can't say ends it.
        if content.len() == right.len() {
            let since = storage.since(&state).unwrap().unwrap();
            let result = since.still_has(2, |_| Err(Error::Cancelled));
            assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        }
    }
}

#[test]
fn a_piece_that_is_on_its_way_lacks_a_block() {
    // Of four blocks each. The last of the first piece is that of both files.
    let block = 16 * KIB;
    let files = [("a", 3 * block + 9), ("b", 5 * block)];
    let torrent = Torrent::new("t", 4 * block, &files);
    let content = torrent.files.concat();
    let folder = Folder::new();
    let storage = || DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let write = |piece: usize, at: usize| {
        let start = (4 * piece + at) * block;
        let bytes = &content[start..content.len().min(start + block)];
        let block = Block {
            index: piece as u32,
            begin: (at * block) as u32,
            length: bytes.len() as u32,
        };
        storage().write_block(block, bytes).unwrap();
    };
    let lacks = |piece: u32| storage().lacks_a_block(piece).unwrap();
    assert!(lacks(0) && lacks(1));
    // A hole in the first file, and nothing at all of the second.
    write(0, 2);
    write(0, 0);
    assert!(lacks(0));
    write(0, 1);
    assert!(lacks(0));
    write(0, 3);
    assert!(!lacks(0) && lacks(1));

    // Cut in the middle of a block is not the same as before it.
    let path = |name: &str| folder.root().join("t").join(name);
    let whole = fs::read(path("a")).unwrap();
    fs::write(path("a"), &whole[..3 * block + 8]).unwrap();
    assert!(!lacks(0));
    fs::write(path("a"), &whole[..3 * block]).unwrap();
    assert!(lacks(0));
    // A few zeros are what a file can have.
    let mut zeros = whole.clone();
    zeros[3 * block..].fill(0);
    fs::write(path("a"), &zeros).unwrap();
    assert!(!lacks(0));
    zeros[block..2 * block].fill(0);
    fs::write(path("a"), &zeros).unwrap();
    assert!(lacks(0));

    // What was there then, whatever is now.
    fs::write(path("a"), &whole).unwrap();
    write(1, 0);
    let before = storage();
    assert!(before.verify(0).unwrap() && !before.verify(1).unwrap());
    let state = before.save_state().unwrap();
    fs::remove_file(path("a")).unwrap();
    let storage = storage();
    let since = storage.since(&state).unwrap().unwrap();
    assert!(since.had().get(0) && !since.had().get(1));
    assert!(storage.since(b"").unwrap().is_none());
}
