//! Torrents written to memory and to disk, block by block, and found again.

#![allow(clippy::unwrap_used)]

mod common;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;

use std::fs::{self, OpenOptions};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use allmedia_torrent::peer::{Bitfield, Block};
use allmedia_torrent::storage::{DiskStorage, Error, MemoryStorage, Selection, Storage};
use common::Random;
use support::{Folder, Torrent, check, counting, left_in_part, missing};

const KIB: usize = 1024;

/// Twelve files in pieces of 64 KiB: one without bytes in the middle and one
/// at the end, several in one piece, and padding.
fn album() -> Torrent {
    Torrent::new(
        "album",
        64 * KIB,
        &[
            ("one.flac", 150 * KIB + 1),
            ("two.flac", 90 * KIB),
            ("empty.txt", 0),
            ("notes/tiny.txt", 5),
            ("notes/small.txt", 700),
            ("a.pad", 15 * KIB + 318),
            ("art/cover.jpg", 64 * KIB),
            ("art/back.jpg", 64 * KIB - 9),
            ("b.pad", 9),
            ("three.flac", 200 * KIB + 77),
            ("deep/down/here/four.flac", 31 * KIB),
            ("five.cue", 1),
            ("six.log", 16 * KIB),
            ("last.txt", 0),
        ],
    )
}

/// Every block of the torrent in random order, some of them twice, and each
/// piece checked when it is complete.
fn write_all(torrent: &Torrent, storage: &dyn Storage) {
    let mut random = Random::new(7);
    let mut blocks: Vec<Block> = torrent
        .pieces()
        .flat_map(|piece| torrent.blocks(piece))
        .collect();
    for last in (1..blocks.len()).rev() {
        blocks.swap(last, random.below(last + 1));
    }
    let mut left: Vec<usize> = torrent
        .pieces()
        .map(|piece| torrent.blocks(piece).len())
        .collect();

    assert!(storage.have().is_none());
    assert!(storage.wanted().is_all());
    for block in blocks {
        let data = torrent.data_of(block);
        storage.write_block(block, data).unwrap();
        if random.one_in(4) {
            storage.write_block(block, data).unwrap();
        }
        let left = &mut left[block.index as usize];
        *left -= 1;
        assert_eq!(storage.verify(block.index).unwrap(), *left == 0);
        assert_eq!(storage.have().get(block.index), *left == 0);
    }
    assert!(storage.have().is_all());
    for piece in torrent.pieces() {
        for block in torrent.blocks(piece) {
            assert_eq!(storage.read_block(block).unwrap(), torrent.data_of(block));
        }
    }
    assert!(check(storage).0.is_all());
}

#[test]
fn a_whole_torrent_in_memory() {
    let torrent = album();
    let storage = MemoryStorage::new(&torrent.info, Selection::all()).unwrap();
    write_all(&torrent, &storage);
    for (file, data) in torrent.files.iter().enumerate() {
        if !torrent.info.files()[file].is_padding() {
            assert_eq!(&storage.file(file).unwrap(), data, "file {file}");
        }
    }
}

#[test]
fn a_whole_torrent_on_disk() {
    let torrent = album();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    write_all(&torrent, &storage);
    storage.sync().unwrap();
    let mut written = 0;
    for (file, data) in torrent.files.iter().enumerate() {
        if let Some(path) = storage.path(file) {
            assert_eq!(&fs::read(path).unwrap(), data, "file {file}");
            written += 1;
        }
    }
    assert_eq!(written, 12);
    // No padding, no side file, nothing else.
    assert_eq!(folder.files().len(), 12);

    // Another storage finds the same pieces, and changes nothing.
    let before = folder.everything();
    let again = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let (pieces, hashed) = check(&again);
    assert!(pieces.is_all());
    assert_eq!(hashed, pieces.pieces());
    assert_eq!(folder.everything(), before);
}

#[test]
fn a_torrent_of_one_file() {
    let torrent = Torrent::single("film.mkv", 32 * KIB, 100 * KIB + 3);
    let folder = Folder::new();
    let root = folder.root().join("not").join("there yet");
    let storage = DiskStorage::open(&root, &torrent.info, Selection::all()).unwrap();
    write_all(&torrent, &storage);
    assert_eq!(fs::read(root.join("film.mkv")).unwrap(), torrent.data);
}

#[test]
fn many_threads_write_and_check_at_once() {
    // More files than may be open, several to a piece.
    let names: Vec<String> = (0..300).map(|number| format!("{number}.bin")).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (name.as_str(), 9_001)).collect();
    let torrent = Torrent::new("many", 64 * KIB, &files);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    std::thread::scope(|scope| {
        for thread in 0..8 {
            let (torrent, storage) = (&torrent, &storage);
            scope.spawn(move || {
                for piece in torrent.pieces().filter(|piece| piece % 8 == thread) {
                    torrent.fetch(storage, piece);
                }
            });
        }
    });
    assert!(storage.have().is_all());
    assert_eq!(folder.files().len(), 300);
    assert!(check(&storage).0.is_all());
}

#[test]
fn one_wrong_byte_spoils_its_piece_and_no_other() {
    let torrent = album();
    let folder = Folder::new();
    torrent.save(&folder.root());
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    assert!(check(&storage).0.is_all());

    // Byte 70 000 of the first file is in piece 1.
    let path = storage.path(0).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[70_000] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(!storage.verify(1).unwrap());
    assert_eq!(missing(&storage.have()), [1]);

    let again = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    assert_eq!(missing(&check(&again).0), [1]);
    assert!(matches!(
        again.read_block(torrent.blocks(1)[0]),
        Err(Error::NotVerified(1))
    ));
    // And it is repaired by fetching that piece.
    assert_eq!(torrent.fetch_wanted(&again), [1]);
    assert_eq!(fs::read(&path).unwrap(), torrent.files[0]);
}

#[test]
fn a_wrong_block_from_a_peer_can_be_replaced() {
    let torrent = album();
    for storage in both(&torrent, &Folder::new()) {
        let blocks = torrent.blocks(0);
        for block in &blocks {
            storage
                .write_block(*block, torrent.data_of(*block))
                .unwrap();
        }
        let mut wrong = torrent.data_of(blocks[2]).to_vec();
        wrong[100] = !wrong[100];
        storage.write_block(blocks[2], &wrong).unwrap();
        assert!(!storage.verify(0).unwrap());
        assert!(storage.have().is_none());
        torrent.fetch(&*storage, 0);

        // Now it is there, and a late wrong block does not harm it.
        assert!(matches!(
            storage.write_block(blocks[2], &wrong),
            Err(Error::AlreadyVerified(0))
        ));
        assert!(storage.verify(0).unwrap());
    }
}

/// An empty storage of each kind.
fn both(torrent: &Torrent, folder: &Folder) -> [Box<dyn Storage>; 2] {
    [
        Box::new(MemoryStorage::new(&torrent.info, Selection::all()).unwrap()),
        Box::new(DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap()),
    ]
}

#[test]
fn a_file_cut_short_loses_its_last_pieces() {
    let torrent = Torrent::single("film.mkv", 32 * KIB, 200 * KIB);
    let folder = Folder::new();
    torrent.save(&folder.root());
    let path = folder.root().join("film.mkv");
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    // The first 3 pieces and a bit of the fourth.
    file.set_len(97 * KIB as u64).unwrap();

    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let (pieces, hashed) = check(&storage);
    assert_eq!(missing(&pieces), [3, 4, 5, 6]);
    assert_eq!(hashed, 3);
    assert_eq!(torrent.fetch_wanted(&storage), [3, 4, 5, 6]);
    assert_eq!(fs::read(path).unwrap(), torrent.data);
}

#[test]
fn a_file_that_is_too_long_is_cut_when_it_is_written() {
    let torrent = Torrent::new("t", 32 * KIB, &[("a", 40 * KIB), ("b", 40 * KIB), ("c", 0)]);
    let folder = Folder::new();
    torrent.save(&folder.root());
    let path = folder.root().join("t").join("a");
    let mut long = torrent.files[0].clone();
    long.extend_from_slice(b"what an older version had here");
    fs::write(&path, &long).unwrap();

    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    // The piece in which the file ends.
    assert_eq!(missing(&check(&storage).0), [1]);
    assert_eq!(fs::read(&path).unwrap(), long);
    torrent.fetch_wanted(&storage);
    assert_eq!(fs::read(&path).unwrap(), torrent.files[0]);
}

#[test]
fn a_block_that_does_not_fit_is_refused_and_not_written() {
    let torrent = Torrent::new("t", 32 * KIB, &[("a", 40 * KIB), ("b", 10 * KIB)]);
    let folder = Folder::new();
    let storages = both(&torrent, &folder);
    let data = vec![1; 64 * KIB];
    let block = |index, begin, length| Block {
        index,
        begin,
        length,
    };
    for storage in &storages {
        let write = |block: Block, given: usize| storage.write_block(block, &data[..given]);
        for (outside, size) in [
            (block(0, 20_000, 16_384), 32 * KIB),
            (block(0, 32_768, 1), 32 * KIB),
            (block(0, 0, 0), 32 * KIB),
            (block(1, 0, 18 * 1024 + 1), 18 * KIB),
            (block(1, 18 * 1024, 100), 18 * KIB),
        ] {
            let result = write(outside, outside.length as usize);
            assert!(
                matches!(&result, Err(Error::OutsidePiece { piece_size, .. }) if *piece_size == size as u64),
                "{outside:?}: {result:?}"
            );
            assert!(matches!(
                storage.read_block(outside),
                Err(Error::OutsidePiece { .. })
            ));
        }
        for given in [0, 16_383, 16_385] {
            let result = write(block(0, 0, 16_384), given);
            assert!(
                matches!(&result, Err(Error::WrongLength { actual, .. }) if *actual == given),
                "{result:?}"
            );
        }
        for index in [2, u32::MAX] {
            assert!(matches!(
                write(block(index, 0, 16), 16),
                Err(Error::NoSuchPiece(_))
            ));
            assert!(matches!(storage.verify(index), Err(Error::NoSuchPiece(_))));
        }
        assert!(matches!(
            write(block(0, u32::MAX, u32::MAX), 9),
            Err(Error::OutsidePiece { .. })
        ));
        assert!(check(&**storage).0.is_none());
    }
    assert!(folder.files().is_empty());
}

#[test]
fn a_check_of_an_empty_folder_creates_nothing() {
    let torrent = album();
    let folder = Folder::new();
    let before = folder.everything();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let (pieces, hashed) = check(&storage);
    assert!(pieces.is_none());
    assert_eq!(hashed, 0);
    assert!(!storage.verify(0).unwrap());
    storage.save_state().unwrap();
    storage.sync().unwrap();
    assert_eq!(folder.everything(), before);

    // Nor does one where not even the folder is there.
    let root = folder.root().join("later");
    let storage = DiskStorage::open(&root, &torrent.info, Selection::only([1])).unwrap();
    assert!(check(&storage).0.is_none());
    assert!(!root.exists());
}

#[test]
fn a_check_can_be_called_off() {
    let torrent = album();
    let folder = Folder::new();
    torrent.save(&folder.root());
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let cancel = AtomicBool::new(false);
    let result = storage.check(
        &mut |progress| {
            if progress.done == 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(storage.have().iter().collect::<Vec<_>>(), [0, 1, 2]);
}

/// Three files in pieces of 32 KiB. The middle one starts within piece 1 and
/// ends within piece 4, and the pieces 2 and 3 are its own.
fn three() -> Torrent {
    Torrent::new(
        "three",
        32 * KIB,
        &[
            ("first", 50 * KIB),
            ("second", 90 * KIB),
            ("third", 60 * KIB),
        ],
    )
}

const SIDE_FILE: &str = ".three.parts";

#[test]
fn only_the_selected_file_appears() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    assert_eq!(storage.side_file(), None);
    assert_eq!(torrent.fetch_wanted(&storage), [1, 2, 3, 4]);
    assert_eq!(folder.files(), [SIDE_FILE, "three/second"]);
    assert_eq!(storage.side_file(), Some(folder.root().join(SIDE_FILE)));
    assert_eq!(
        fs::read(storage.path(1).unwrap()).unwrap(),
        torrent.files[1]
    );
    // All of a piece at the border can be given to others, and is found
    // again.
    for block in torrent.blocks(1).into_iter().chain(torrent.blocks(4)) {
        assert_eq!(storage.read_block(block).unwrap(), torrent.data_of(block));
    }
    let again = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    assert_eq!(missing(&check(&again).0), [0, 5, 6]);

    // A piece of the others is not taken.
    let block = torrent.blocks(0)[0];
    assert!(matches!(
        storage.write_block(block, torrent.data_of(block)),
        Err(Error::NotWanted(0))
    ));
    assert_eq!(folder.files(), [SIDE_FILE, "three/second"]);
}

#[test]
fn a_neighbour_selected_later_has_its_border_already() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    torrent.fetch_wanted(&storage);

    storage.set_selection(Selection::only([1, 2])).unwrap();
    // Piece 4 has the start of the third file and is not asked for again.
    assert_eq!(torrent.fetch_wanted(&storage), [5, 6]);
    assert_eq!(
        fs::read(storage.path(2).unwrap()).unwrap(),
        torrent.files[2]
    );
    // The first file is still parked.
    assert_eq!(folder.files(), [SIDE_FILE, "three/second", "three/third"]);

    storage.set_selection(Selection::all()).unwrap();
    assert_eq!(torrent.fetch_wanted(&storage), [0]);
    assert_eq!(
        folder.files(),
        ["three/first", "three/second", "three/third"]
    );
    assert!(check(&storage).0.is_all());
    storage.sync().unwrap();
}

#[test]
fn a_neighbour_can_be_selected_across_a_restart() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    torrent.fetch_wanted(&storage);
    let saved = storage.save_state().unwrap();
    drop(storage);

    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let (pieces, hashed) =
        counting(|progress| storage.resume(&saved, progress, &AtomicBool::new(false)));
    assert_eq!(missing(&pieces), [0, 5, 6]);
    // The two pieces with bytes that moved were read again, and piece 0, which
    // is a hole in the file in front of them. Pieces 2 and 3 were not.
    assert_eq!(hashed, 3);
    assert_eq!(torrent.fetch_wanted(&storage), [0, 5, 6]);
    assert_eq!(
        folder.files(),
        ["three/first", "three/second", "three/third"]
    );
}

#[test]
fn a_move_out_of_the_side_file_that_was_cut_off_is_done_again() {
    let torrent = three();
    let folder = Folder::new();
    let side_file = folder.root().join(SIDE_FILE);
    let open = |selection| DiskStorage::open(folder.root(), &torrent.info, selection).unwrap();
    torrent.fetch_wanted(&open(Selection::only([1])));
    let parked = fs::read(&side_file).unwrap();
    // The bytes are in both places, and the side file still says they are its
    // own: as after a crash just before it was deleted.
    drop(open(Selection::all()));
    assert!(!side_file.exists());
    fs::write(&side_file, &parked).unwrap();
    fs::write(folder.root().join("three/third"), b"half").unwrap();

    let storage = open(Selection::only([1]));
    assert_eq!(missing(&check(&storage).0), [0, 5, 6]);
    let storage = open(Selection::all());
    assert_eq!(missing(&check(&storage).0), [0, 5, 6]);
    assert!(!side_file.exists());
    torrent.fetch_wanted(&storage);
    assert_eq!(
        fs::read(storage.path(2).unwrap()).unwrap(),
        torrent.files[2]
    );
}

#[test]
fn a_block_that_came_before_the_selection_changed_counts() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    // The start of piece 1 has the end of the first file. No more of the
    // piece is there when the first file is selected.
    let blocks = torrent.blocks(1);
    storage
        .write_block(blocks[0], torrent.data_of(blocks[0]))
        .unwrap();
    storage.set_selection(Selection::all()).unwrap();
    storage
        .write_block(blocks[1], torrent.data_of(blocks[1]))
        .unwrap();
    assert!(storage.verify(1).unwrap());
}

#[test]
fn the_selection_can_change_while_blocks_are_written() {
    let torrent = three();
    for _ in 0..20 {
        let folder = Folder::new();
        let storage =
            DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
        std::thread::scope(|scope| {
            // The pieces of the middle file, which stays selected.
            for piece in 1..5 {
                let (torrent, storage) = (&torrent, &storage);
                scope.spawn(move || torrent.fetch(storage, piece));
            }
            for files in [&[0, 1][..], &[1, 2], &[1], &[0, 1, 2]] {
                let selection = Selection::only(files.iter().copied());
                storage.set_selection(selection).unwrap();
            }
        });
        assert_eq!(missing(&check(&storage).0), [0, 5, 6]);
        assert_eq!(torrent.fetch_wanted(&storage), [0, 5, 6]);
        assert!(check(&storage).0.is_all());
        assert_eq!(folder.files().len(), 3);
    }
}

#[test]
fn files_can_be_flushed_while_the_selection_changes() {
    /// Ends the other threads, also when this one fails.
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    // Each file shares a piece with the next. Selecting them one after the
    // other deletes the side file and makes a new one, every time.
    let names: Vec<String> = (0..60).map(|number| format!("{number:02}")).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (name.as_str(), 20_000)).collect();
    let torrent = Torrent::new("row", 16 * KIB, &files);
    let folder = Folder::new();
    let mut selection = Selection::only([]);
    let storage = DiskStorage::open(folder.root(), &torrent.info, selection.clone()).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let _done = Done(&done);
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    storage.sync().unwrap();
                }
            });
        }
        for file in 0..names.len() {
            selection.set(file, true);
            storage.set_selection(selection.clone()).unwrap();
            torrent.fetch_wanted(&storage);
        }
    });
    storage.sync().unwrap();
    assert!(check(&storage).0.is_all());
    assert_eq!(folder.files().len(), names.len());
}

#[test]
fn a_file_taken_out_keeps_what_it_has() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    torrent.fetch(&storage, 0);
    storage.set_selection(Selection::only([1])).unwrap();
    assert_eq!(torrent.fetch_wanted(&storage), [1, 2, 3, 4]);
    // The first file was there and goes on; the third never was.
    assert_eq!(folder.files(), [SIDE_FILE, "three/first", "three/second"]);
    let again = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    assert_eq!(missing(&check(&again).0), [5, 6]);
    assert_eq!(fs::read(again.path(0).unwrap()).unwrap(), torrent.files[0]);
}

#[test]
fn files_smaller_than_a_piece_move_out_of_the_side_file_one_by_one() {
    let names: Vec<String> = (0..40).map(|number| format!("{number:02}")).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (name.as_str(), 3_000)).collect();
    let torrent = Torrent::new("small", 16 * KIB, &files);
    let folder = Folder::new();
    let mut selection = Selection::only([20]);
    let storage = DiskStorage::open(folder.root(), &torrent.info, selection.clone()).unwrap();
    torrent.fetch_wanted(&storage);
    let mut random = Random::new(3);
    let mut order: Vec<usize> = (0..40).filter(|file| *file != 20).collect();
    while !order.is_empty() {
        let file = order.swap_remove(random.below(order.len()));
        selection.set(file, true);
        storage.set_selection(selection.clone()).unwrap();
        torrent.fetch_wanted(&storage);
        for file in (0..40).filter(|file| selection.is_selected(*file)) {
            assert_eq!(
                fs::read(storage.path(file).unwrap()).unwrap(),
                torrent.files[file]
            );
        }
        let selected = 40 - order.len();
        let side_file = folder.files().len() - selected;
        assert!(side_file <= 1);
        // What a restart finds is what is known here.
        let again = DiskStorage::open(folder.root(), &torrent.info, selection.clone()).unwrap();
        assert_eq!(check(&again).0, storage.have());
    }
    assert_eq!(
        folder.files(),
        names
            .iter()
            .map(|name| format!("small/{name}"))
            .collect::<Vec<_>>()
    );
}

/// The name the side file has if the other one is taken.
fn second_side_file(torrent: &Torrent) -> String {
    format!(".{}.parts", torrent.info.info_hash())
}

#[test]
fn a_side_file_of_something_else_is_left_alone() {
    const NOTES: &[u8] = b"the notes of somebody";
    let torrent = three();
    let folder = Folder::new();
    let second = second_side_file(&torrent);
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    // It may be there before the storage is opened, or come afterwards.
    for is_first in [true, false] {
        let write = || fs::write(folder.root().join(SIDE_FILE), NOTES).unwrap();
        if is_first {
            write();
        }
        let storage = open();
        write();
        torrent.fetch_wanted(&storage);
        assert_eq!(
            folder.files(),
            [&second, SIDE_FILE, "three/second"].map(String::from)
        );
        assert_eq!(missing(&check(&open()).0), [0, 5, 6]);
        storage.set_selection(Selection::all()).unwrap();
        torrent.fetch_wanted(&storage);
        assert!(check(&storage).0.is_all());
        assert_eq!(folder.files().len(), 4);
        assert_eq!(fs::read(folder.root().join(SIDE_FILE)).unwrap(), NOTES);
        fs::remove_dir_all(folder.root()).unwrap();
        fs::create_dir(folder.root()).unwrap();
    }

    // Both names are taken.
    let paths = [SIDE_FILE, &second].map(|name| folder.root().join(name));
    for path in &paths {
        fs::write(path, NOTES).unwrap();
    }
    let storage = open();
    let block = torrent.blocks(1)[0];
    let result = storage.write_block(block, torrent.data_of(block));
    assert!(
        matches!(&result, Err(Error::NotOurs(at)) if *at == paths[1]),
        "{result:?}"
    );
    // Without a border there is no need for it.
    storage.set_selection(Selection::all()).unwrap();
    torrent.fetch_wanted(&storage);
    assert!(storage.have().is_all());
    for path in &paths {
        assert_eq!(fs::read(path).unwrap(), NOTES);
    }
}

/// Two torrents of one name, with no file in common.
fn two_seasons() -> [Torrent; 2] {
    [["s1a", "s1b", "s1c"], ["s2a", "s2b", "s2c"]].map(|names| {
        let sizes = [50 * KIB, 90 * KIB, 60 * KIB];
        let files: Vec<_> = names.into_iter().zip(sizes).collect();
        Torrent::new("Show", 32 * KIB, &files)
    })
}

/// Fetches what is wanted of both, then the rest, and looks at every byte.
fn finish_both(folder: &Folder, torrents: &[Torrent; 2], storages: &[DiskStorage; 2]) {
    let each = || torrents.iter().zip(storages);
    for (torrent, storage) in each() {
        assert_eq!(torrent.fetch_wanted(storage), [1, 2, 3, 4]);
    }
    let second = second_side_file(&torrents[1]);
    let mut files = vec![".Show.parts", &second, "Show/s1b", "Show/s2b"];
    files.sort_unstable();
    assert_eq!(folder.files(), files);
    for (torrent, storage) in each() {
        for block in (1..5).flat_map(|piece| torrent.blocks(piece)) {
            assert_eq!(storage.read_block(block).unwrap(), torrent.data_of(block));
        }
        // And each finds its own again.
        let again = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
        assert_eq!(missing(&check(&again).0), [0, 5, 6]);
    }
    // The first name is free again when the second torrent is looked for.
    for (torrent, storage) in each() {
        let again = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
        assert_eq!(missing(&check(&again).0), [0, 5, 6]);
        storage.set_selection(Selection::all()).unwrap();
        assert_eq!(torrent.fetch_wanted(storage), [0, 5, 6]);
        assert!(check(storage).0.is_all());
        for (file, data) in torrent.files.iter().enumerate() {
            assert_eq!(&fs::read(storage.path(file).unwrap()).unwrap(), data);
        }
    }
    assert_eq!(folder.files().len(), 6);
}

#[test]
fn two_torrents_of_one_name_opened_before_either_writes() {
    let torrents = two_seasons();
    let folder = Folder::new();
    let storages = torrents.each_ref().map(|torrent| {
        DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap()
    });
    finish_both(&folder, &torrents, &storages);
}

#[test]
fn two_torrents_of_one_name_opened_one_after_the_other() {
    let torrents = two_seasons();
    let folder = Folder::new();
    let open = |torrent: &Torrent| {
        DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap()
    };
    let first = open(&torrents[0]);
    // The start of piece 1 is the end of a file nobody wants.
    let block = torrents[0].blocks(1)[0];
    let data = torrents[0].data_of(block);
    first.write_block(block, data).unwrap();
    assert_eq!(folder.files(), [".Show.parts"]);
    let second = open(&torrents[1]);
    finish_both(&folder, &torrents, &[first, second]);
}

#[test]
fn torrents_of_one_name_write_at_the_same_moment() {
    let torrents = two_seasons();
    for _ in 0..10 {
        let folder = Folder::new();
        let storages = torrents.each_ref().map(|torrent| {
            DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap()
        });
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for (torrent, storage) in torrents.iter().zip(&storages) {
                scope.spawn(|| {
                    barrier.wait();
                    torrent.fetch_wanted(storage);
                });
            }
        });
        for (torrent, storage) in torrents.iter().zip(&storages) {
            assert_eq!(missing(&check(storage).0), [0, 5, 6]);
            storage.set_selection(Selection::all()).unwrap();
            assert_eq!(torrent.fetch_wanted(storage), [0, 5, 6]);
            assert!(check(storage).0.is_all());
        }
        assert_eq!(folder.files().len(), 6);
    }
}

#[test]
fn a_side_file_that_was_deleted_can_be_that_of_another_torrent_now() {
    let torrents = two_seasons();
    // With our file closed, and with it still open.
    for is_closed in [true, false] {
        let folder = Folder::new();
        let [first, second] = torrents.each_ref().map(|torrent| {
            DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap()
        });
        torrents[0].fetch_wanted(&first);
        if is_closed {
            first.save_state().unwrap();
        }
        let path = folder.root().join(".Show.parts");
        fs::remove_file(&path).unwrap();
        torrents[1].fetch_wanted(&second);
        let theirs = fs::read(&path).unwrap();

        let block = torrents[0].blocks(1)[0];
        let result = first.read_block(block);
        if is_closed {
            assert!(
                matches!(&result, Err(Error::Missing(at)) if *at == path),
                "{result:?}"
            );
            assert!(!first.verify(1).unwrap());
            assert!(
                first
                    .write_block(block, torrents[0].data_of(block))
                    .is_err()
            );
            assert!(first.set_selection(Selection::all()).is_err());
        } else {
            assert_eq!(result.unwrap(), torrents[0].data_of(block));
            first.set_selection(Selection::all()).unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), theirs);
        assert_eq!(missing(&check(&second).0), [0, 5, 6]);
    }
}

#[test]
fn a_torrent_named_like_an_info_hash_leaves_that_name_alone() {
    let folder = Folder::new();
    let torrent = three();
    let name = torrent.info.info_hash().to_string();
    let other = Torrent::new(&name, 16 * KIB, &[("a", 100), ("b", 100)]);
    let storage = DiskStorage::open(folder.root(), &other.info, Selection::only([1])).unwrap();
    other.fetch_wanted(&storage);
    let mut files = [second_side_file(&other), format!("{name}/b")];
    files.sort_unstable();
    assert_eq!(folder.files(), files);
}

#[test]
fn a_side_file_that_was_only_begun_is_made_again() {
    let torrent = three();
    let folder = Folder::new();
    let first = folder.root().join(SIDE_FILE);
    let second = folder.root().join(second_side_file(&torrent));
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    torrent.fetch_wanted(&open());
    let whole = fs::read(&first).unwrap();
    fs::remove_file(&first).unwrap();
    // From 36 bytes on it has all of the info-hash. Before that only the
    // second name tells that it is ours, and at the first it is left alone.
    for (path, length) in [
        (&first, 36),
        (&first, 38),
        (&second, 0),
        (&second, 5),
        (&second, 38),
        (&first, 0),
        (&first, 5),
        (&first, 35),
    ] {
        fs::write(path, &whole[..length]).unwrap();
        if path == &second {
            fs::write(&first, b"another").unwrap();
        }
        let storage = open();
        assert_eq!(missing(&check(&storage).0), [0, 1, 4, 5, 6]);
        torrent.fetch_wanted(&storage);
        assert_eq!(missing(&check(&open()).0), [0, 5, 6]);
        let is_left_alone = path == &first && length < 36;
        assert_eq!(second.exists(), path == &second || is_left_alone);
        if is_left_alone {
            assert_eq!(fs::read(path).unwrap(), &whole[..length]);
        }
        fs::remove_file(&first).unwrap();
        let _ = fs::remove_file(&second);
    }
    // Cut off in a slot: only the piece there is lost.
    fs::write(&first, &whole[..whole.len() - 100]).unwrap();
    let storage = open();
    assert_eq!(missing(&check(&storage).0), [0, 4, 5, 6]);
    assert_eq!(torrent.fetch_wanted(&storage), [4]);
}

#[test]
fn files_without_bytes_are_made_when_they_are_wanted() {
    let torrent = Torrent::new("t", 32 * KIB, &[("a", 0), ("b", 0), ("c", 20), ("d", 0)]);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1, 2])).unwrap();
    assert!(folder.files().is_empty());
    torrent.fetch_wanted(&storage);
    assert_eq!(folder.files(), ["t/b", "t/c"]);
    storage.set_selection(Selection::all()).unwrap();
    assert_eq!(folder.files(), ["t/a", "t/b", "t/c", "t/d"]);

    // A torrent without a single piece.
    let torrent = Torrent::new("nothing", 32 * KIB, &[("a", 0), ("b", 0)]);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    assert!(check(&storage).0.is_all());
    assert!(folder.files().is_empty());
    storage.create_empty_files().unwrap();
    assert_eq!(folder.files(), ["nothing/a", "nothing/b"]);
}

#[test]
fn a_piece_of_padding_only_needs_no_file() {
    let torrent = Torrent::new(
        "t",
        16 * KIB,
        &[("a", 16 * KIB), ("p.pad", 16 * KIB), ("b", 9)],
    );
    let folder = Folder::new();
    for storage in both(&torrent, &folder) {
        assert_eq!(check(&*storage).0.iter().collect::<Vec<_>>(), [1]);
        storage.set_selection(Selection::only([])).unwrap();
        assert_eq!(storage.wanted().iter().collect::<Vec<_>>(), [1]);
        assert_eq!(
            storage.read_block(torrent.blocks(1)[0]).unwrap(),
            vec![0; 16 * KIB]
        );
    }
    assert!(folder.files().is_empty());
    // Whatever a peer sends for padding, it is zeros.
    let torrent = Torrent::new("t", 16 * KIB, &[("a", 100), ("p.pad", 16 * KIB - 100)]);
    for storage in both(&torrent, &folder) {
        let block = torrent.blocks(0)[0];
        let mut data = torrent.data_of(block).to_vec();
        data[100..].fill(7);
        storage.write_block(block, &data).unwrap();
        assert!(storage.verify(0).unwrap());
        assert_eq!(storage.read_block(block).unwrap(), torrent.data_of(block));
    }
    assert_eq!(folder.files(), ["t/a"]);
}

#[test]
fn a_restart_reads_only_what_changed() {
    let torrent = album();
    let folder = Folder::new();
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let resume = |saved: &[u8]| {
        let storage = open();
        let found = counting(|progress| storage.resume(saved, progress, &AtomicBool::new(false)));
        assert_eq!(found.0, storage.have());
        found
    };
    let storage = open();
    for piece in torrent.pieces().filter(|piece| *piece != 2) {
        torrent.fetch(&storage, piece);
    }
    let saved = storage.save_state().unwrap();
    drop(storage);

    // Nothing changed: nothing is read.
    let (pieces, hashed) = resume(&saved);
    assert_eq!((missing(&pieces), hashed), (vec![2], 0));

    // `art/cover.jpg` is piece 4 and nothing else is in there. Another byte,
    // the same length, and a time that is certainly another one.
    let path = open().path(6).unwrap();
    assert_eq!(open().layout().pieces_of(6), 4..5);
    let mut bytes = fs::read(&path).unwrap();
    bytes[9] ^= 0x20;
    fs::write(&path, &bytes).unwrap();
    let later = SystemTime::now() + Duration::from_secs(5);
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(later).unwrap();
    let (pieces, hashed) = resume(&saved);
    assert_eq!((missing(&pieces), hashed), (vec![2, 4], 1));

    // A file that is gone, with a state from before and one from after.
    fs::remove_file(&path).unwrap();
    assert_eq!(resume(&saved), (without(&torrent, &[2, 4]), 0));
    let storage = open();
    check(&storage);
    let after = storage.save_state().unwrap();
    assert_eq!(resume(&after), (without(&torrent, &[2, 4]), 0));

    // No state of this torrent, or a damaged one: everything is read.
    let count = torrent.pieces().end;
    let other = Torrent::single("other", 16 * KIB, 9);
    let other = DiskStorage::open(folder.root(), &other.info, Selection::all())
        .unwrap()
        .save_state()
        .unwrap();
    let mut damaged = saved.clone();
    let middle = damaged.len() - 21;
    damaged[middle] ^= 0xff;
    for state in [&[][..], &other, &damaged, &saved[1..], &saved[..90]] {
        assert_eq!(resume(state), (without(&torrent, &[2, 4]), count - 2));
    }
}

/// All pieces of a torrent but these.
fn without(torrent: &Torrent, left_out: &[u32]) -> Bitfield {
    let mut pieces = Bitfield::none(torrent.pieces().end);
    for piece in torrent.pieces().filter(|piece| !left_out.contains(piece)) {
        pieces.set(piece);
    }
    pieces
}

/// A complete download that no storage has looked at, of 40 pieces in the
/// first file and 24 in the second.
fn complete() -> (Torrent, Folder) {
    let files = [("a", 640 * KIB), ("b", 384 * KIB)];
    let torrent = Torrent::new("complete", 16 * KIB, &files);
    let folder = Folder::new();
    torrent.save(&folder.root());
    (torrent, folder)
}

/// A new storage, as after a restart.
fn restart(torrent: &Torrent, folder: &Folder) -> DiskStorage {
    DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap()
}

/// Resumes from a state to the end.
fn resume(storage: &DiskStorage, saved: &[u8]) -> (Bitfield, u32) {
    counting(|progress| storage.resume(saved, progress, &AtomicBool::new(false)))
}

/// Resumes from a state, calls it off after `pieces` more pieces, and gives
/// the state saved then.
fn resume_a_bit(storage: &DiskStorage, saved: &[u8], pieces: u32) -> Vec<u8> {
    let cancel = AtomicBool::new(false);
    let mut end = None;
    let result = storage.resume(
        saved,
        &mut |progress| {
            let end = *end.get_or_insert(progress.done + pieces);
            cancel.store(progress.done == end, Ordering::Relaxed);
        },
        &cancel,
    );
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    storage.save_state().unwrap()
}

#[test]
fn a_check_that_was_called_off_goes_on_after_a_restart() {
    let (torrent, folder) = complete();
    let saved = resume_a_bit(&restart(&torrent, &folder), &[], 3);
    // Called off once more: what the first one found is not lost.
    let storage = restart(&torrent, &folder);
    let saved = resume_a_bit(&storage, &saved, 10);
    assert_eq!(storage.have().count(), 13);
    let (pieces, hashed) = resume(&restart(&torrent, &folder), &saved);
    assert!(pieces.is_all());
    assert_eq!(hashed, 64 - 13);

    // The same if only one file has to be checked again.
    let storage = restart(&torrent, &folder);
    resume(&storage, &saved);
    let saved = storage.save_state().unwrap();
    let file = OpenOptions::new()
        .write(true)
        .open(storage.path(0).unwrap())
        .unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    let saved = resume_a_bit(&restart(&torrent, &folder), &saved, 8);
    let (pieces, hashed) = resume(&restart(&torrent, &folder), &saved);
    assert!(pieces.is_all());
    assert_eq!(hashed, 40 - 8);
}

#[test]
fn a_state_saved_before_a_check_claims_nothing() {
    let (torrent, folder) = complete();
    let saved = restart(&torrent, &folder).save_state().unwrap();
    let (pieces, hashed) = resume(&restart(&torrent, &folder), &saved);
    assert!(pieces.is_all());
    assert_eq!(hashed, 64);
}

#[test]
fn a_state_can_be_saved_during_a_check() {
    let (torrent, folder) = complete();
    // Of a piece that is wrong it is known as well.
    let path = restart(&torrent, &folder).path(0).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[5 * 16 * KIB] ^= 1;
    fs::write(&path, &bytes).unwrap();

    let storage = restart(&torrent, &folder);
    // The second time every piece is known already, and in doubt again.
    for _ in 0..2 {
        let mut states = Vec::new();
        let mut save = |_| states.push(storage.save_state().unwrap());
        storage.check(&mut save, &AtomicBool::new(false)).unwrap();
        assert_eq!(states.len(), 65);
        for (done, saved) in (0..).zip(&states) {
            let (pieces, hashed) = resume(&restart(&torrent, &folder), saved);
            assert_eq!((missing(&pieces), hashed), (vec![5], 64 - done));
        }
    }
}

#[test]
fn a_piece_written_to_since_it_was_checked_is_checked_again() {
    let (torrent, folder) = complete();
    let path = restart(&torrent, &folder).path(0).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[5 * 16 * KIB] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let storage = restart(&torrent, &folder);
    assert_eq!(missing(&check(&storage).0), [5]);

    // The right bytes come, and the app is stopped before they are checked.
    let block = torrent.blocks(5)[0];
    storage.write_block(block, torrent.data_of(block)).unwrap();
    let saved = storage.save_state().unwrap();
    let (pieces, hashed) = resume(&restart(&torrent, &folder), &saved);
    assert!(pieces.is_all());
    assert_eq!(hashed, 1);
}

#[test]
fn a_state_saved_after_a_file_was_cut_short_is_not_believed() {
    let torrent = Torrent::single("film.mkv", 32 * KIB, 200 * KIB);
    let folder = Folder::new();
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let storage = open();
    torrent.fetch_wanted(&storage);
    // Somebody cuts the file while the app runs. The storage does not know.
    let path = storage.path(0).unwrap();
    let file = OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(100 * KIB as u64).unwrap();
    assert!(storage.have().is_all());
    let last = torrent.blocks(6)[0];
    let result = storage.read_block(last);
    assert!(
        matches!(&result, Err(Error::Missing(at)) if *at == path),
        "{result:?}"
    );
    let saved = storage.save_state().unwrap();

    let storage = open();
    let (pieces, hashed) =
        counting(|progress| storage.resume(&saved, progress, &AtomicBool::new(false)));
    assert_eq!((missing(&pieces), hashed), (vec![3, 4, 5, 6], 0));
}

#[test]
fn a_file_is_flushed_only_if_it_was_written_to() {
    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    torrent.fetch_wanted(&storage);
    storage.sync().unwrap();
    // Saving a state closes the files, so flushing one again would open it.
    // Somebody moved one that is finished, and nobody needs to care.
    storage.save_state().unwrap();
    fs::remove_file(storage.path(0).unwrap()).unwrap();
    storage.sync().unwrap();

    // Written to again, it is flushed again.
    assert!(!storage.verify(0).unwrap());
    torrent.fetch(&storage, 0);
    storage.save_state().unwrap();
    let path = storage.path(0).unwrap();
    fs::remove_file(&path).unwrap();
    let result = storage.sync();
    assert!(
        matches!(&result, Err(Error::Missing(at)) if *at == path),
        "{result:?}"
    );
}

#[test]
fn a_file_that_is_gone_does_not_keep_the_others_from_the_disk() {
    let names: Vec<String> = (0..200).map(|number| format!("{number}.bin")).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (name.as_str(), 16_384)).collect();
    let torrent = Torrent::new("many", 16 * KIB, &files);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    torrent.fetch_wanted(&storage);
    // Nobody has the file open any more when it goes.
    storage.save_state().unwrap();
    let gone = storage.path(0).unwrap();
    fs::remove_file(&gone).unwrap();
    let result = storage.sync();
    assert!(
        matches!(&result, Err(Error::Missing(at)) if *at == gone),
        "{result:?}"
    );
    // It is said once. The rest was flushed: were one of them still to be, it
    // would be missed now.
    fs::remove_dir_all(folder.root().join("many")).unwrap();
    storage.save_state().unwrap();
    storage.sync().unwrap();
}

/// Runs as an ordinary user only: nothing is forbidden to the root user.
#[cfg(unix)]
#[test]
fn a_file_that_could_not_be_flushed_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;

    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    torrent.fetch_wanted(&storage);
    storage.save_state().unwrap();
    let path = storage.path(1).unwrap();
    let set_mode = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o444);
    if OpenOptions::new().write(true).open(&path).is_ok() {
        return;
    }
    for _ in 0..2 {
        let result = storage.sync();
        assert!(
            matches!(&result, Err(Error::NoPermission(at)) if *at == path),
            "{result:?}"
        );
        storage.save_state().unwrap();
    }
    set_mode(0o644);
    storage.sync().unwrap();
}

#[test]
fn a_state_covers_the_side_file() {
    let torrent = three();
    let folder = Folder::new();
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    let storage = open();
    torrent.fetch_wanted(&storage);
    let saved = storage.save_state().unwrap();
    let resume = || {
        let storage = open();
        counting(|progress| storage.resume(&saved, progress, &AtomicBool::new(false)))
    };
    assert_eq!(resume(), (without(&torrent, &[0, 5, 6]), 0));
    fs::remove_file(folder.root().join(SIDE_FILE)).unwrap();
    assert_eq!(resume(), (without(&torrent, &[0, 1, 4, 5, 6]), 0));
}

/// Runs as an ordinary user only: nothing is forbidden to the root user.
#[cfg(unix)]
#[test]
fn a_selection_that_cannot_be_made_is_not_taken() {
    use std::os::unix::fs::PermissionsExt;

    // No piece has bytes of two files, so the empty one is all there is to do.
    let files = [("a", 32 * KIB), ("x/empty", 0), ("b", 20 * KIB)];
    let torrent = Torrent::new("t", 16 * KIB, &files);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([0])).unwrap();
    torrent.fetch_wanted(&storage);
    let before = (storage.wanted(), folder.files());
    assert_eq!(before.0.count(), 2);

    let inner = folder.root().join("t");
    let set_mode = |mode| fs::set_permissions(&inner, fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    let may_write_anyway = fs::create_dir(inner.join("probe")).is_ok();
    let result = storage.set_selection(Selection::all());
    set_mode(0o755);
    if !may_write_anyway {
        assert!(matches!(&result, Err(Error::NoPermission(_))), "{result:?}");
        assert_eq!((storage.wanted(), folder.files()), before);
    }

    // It works once the folder can be written to.
    storage.set_selection(Selection::all()).unwrap();
    assert_eq!(torrent.fetch_wanted(&storage), [2, 3]);
    assert_eq!(folder.files(), ["t/a", "t/b", "t/x/empty"]);
}

/// Runs as an ordinary user only: nothing is forbidden to the root user.
#[cfg(unix)]
#[test]
fn a_folder_without_permission_is_named() {
    use std::os::unix::fs::PermissionsExt;

    let torrent = three();
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let set_mode = |mode| {
        fs::set_permissions(folder.root(), fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o555);
    let may_write_anyway = fs::write(folder.root().join("probe"), b"").is_ok();
    let block = torrent.blocks(0)[0];
    let result = storage.write_block(block, torrent.data_of(block));
    set_mode(0o755);
    if !may_write_anyway {
        let path = folder.root().join("three");
        assert!(
            matches!(&result, Err(Error::NoPermission(at)) if *at == path),
            "{result:?}"
        );
        assert!(result.unwrap_err().to_string().contains("no permission"));
    }

    // A file that may only be read can still be given to others.
    torrent.save(&folder.root());
    let path = storage.path(0).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let again = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    assert!(check(&again).0.is_all());
    assert!(again.read_block(block).is_ok());
}

#[test]
fn only_files_left_unfinished_and_untouched_are_named_as_such() {
    // The files share pieces: 0 and 1 the third, 1 and 2 the fifth.
    let files = [("a", 40 * KIB), ("b", 32 * KIB), ("c", 40 * KIB)];
    let torrent = Torrent::new("part", 16 * KIB, &files);
    let folder = Folder::new();
    let storage = restart(&torrent, &folder);
    check(&storage);
    // All of `a`, and of `b` and `c` what is in the pieces they share.
    for piece in 0..3 {
        torrent.fetch(&storage, piece);
    }
    // The last piece is half there when the app stops, and nobody has checked
    // it.
    let half = torrent.blocks(6)[0];
    storage.write_block(half, torrent.data_of(half)).unwrap();
    let saved = storage.save_state().unwrap();
    let path = |file: usize| storage.path(file).unwrap();
    let left = |saved: &[u8]| {
        let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([]));
        left_in_part(&storage.unwrap(), saved)
    };
    assert_eq!(left(&saved), [1, 2]);
    assert_eq!(left(&[]), [0; 0], "nothing is known");

    // The neighbour of a complete file changes, and an unfinished file does.
    let later = SystemTime::now() + Duration::from_secs(5);
    let touch = |file: usize| {
        let file = OpenOptions::new().write(true).open(path(file)).unwrap();
        file.set_modified(later).unwrap();
    };
    touch(1);
    assert_eq!(left(&saved), [2]);
    fs::remove_file(path(2)).unwrap();
    assert_eq!(left(&saved), [0; 0]);
}

#[test]
fn a_piece_of_many_files_is_asked_about_once() {
    // More files than are open at once, and two pieces.
    let names: Vec<String> = (0..300).map(|at| format!("{at}")).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (&**name, KIB)).collect();
    let torrent = Torrent::new("many", 256 * KIB, &files);
    let folder = Folder::new();
    let storage = restart(&torrent, &folder);
    for block in &torrent.blocks(0)[..5] {
        storage
            .write_block(*block, torrent.data_of(*block))
            .unwrap();
    }
    let saved = storage.save_state().unwrap();
    drop(storage);
    let storage = restart(&torrent, &folder);
    let mut asked = Vec::new();
    let since = storage.since(&saved).unwrap().unwrap();
    let left = since.left_in_part(|piece| {
        asked.push(piece);
        storage.verify(piece)
    });
    assert_eq!(left.unwrap(), (0..5 * 16).collect::<Vec<_>>());
    assert_eq!(asked, [0]);
    let opened = (0..300).map(|file| storage.times_opened(file)).max();
    assert!(opened <= Some(2), "{opened:?}");
}

#[test]
fn a_small_file_in_a_piece_that_was_being_written_is_unfinished() {
    let torrent = Torrent::new("small", 64 * KIB, &[("a", 20 * KIB), ("b", 30 * KIB)]);
    let folder = Folder::new();
    let storage = restart(&torrent, &folder);
    let first = torrent.blocks(0)[0];
    storage.write_block(first, torrent.data_of(first)).unwrap();
    let saved = storage.save_state().unwrap();
    drop(storage);
    let left = |saved: &[u8]| left_in_part(&restart(&torrent, &folder), saved);
    assert_eq!(left(&saved), [0], "there is nothing of the other yet");
    // Somebody has put the right bytes there since.
    torrent.save(&folder.root());
    assert_eq!(left(&saved), [0; 0]);
    let storage = restart(&torrent, &folder);
    assert_eq!(left(&storage.save_state().unwrap()), [0; 0]);
}
