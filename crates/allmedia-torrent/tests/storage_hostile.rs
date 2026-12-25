//! Torrents, and folders, that try to lead the storage somewhere else.
//! Nothing may be written outside the download folder, nor into a file that
//! is not one of the torrent.

#![allow(clippy::unwrap_used)]

mod common;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;

use std::fs;

use allmedia_torrent::bencode::Item;
#[cfg(unix)]
use allmedia_torrent::storage::Storage;
use allmedia_torrent::storage::{DiskStorage, Error, MemoryStorage, Selection};
use allmedia_torrent::{Info, metainfo};
use support::{Folder, Torrent};

/// Two files, `sub/a` and `b`, in one piece.
fn plain() -> Torrent {
    Torrent::new("t", 16_384, &[("sub/a", 100), ("b", 100)])
}

fn open(folder: &Folder, info: &Info) -> Result<DiskStorage, Error> {
    DiskStorage::open(folder.root(), info, Selection::all())
}

/// A torrent of two files of one byte, with these names.
fn with_paths(name: &str, one: &[&str], other: &[&str]) -> Result<Info, metainfo::Error> {
    let file = |path: &[&str]| {
        Item::dict([
            ("length", Item::from(1)),
            (
                "path",
                Item::list(path.iter().map(|part| Item::from(*part))),
            ),
        ])
    };
    let info = Item::dict([
        ("name", Item::from(name)),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(vec![0; 20])),
        ("files", Item::list([file(one), file(other)])),
    ]);
    Info::from_bytes(&info.encode())
}

#[test]
fn paths_that_lead_out_are_refused_before_there_is_a_storage() {
    for path in [
        &["..", "x"][..],
        &["a", "..", "..", "..", "x"],
        &["..\\x"],
        &["../x"],
        &["/etc/x"],
        &["", "etc", "x"],
        &["C:", "x"],
        &["C:\\x"],
        &["\\\\server\\x"],
    ] {
        assert!(with_paths("t", &["ok"], path).is_err(), "{path:?}");
    }
    for name in ["..", ".", "", "/", "/tmp", "a/b", "..\\x", "C:"] {
        assert!(with_paths(name, &["ok"], &["x"]).is_err(), "{name:?}");
    }
}

#[test]
fn odd_names_stay_in_the_folder() {
    // Accepted, because they are only odd. What reaches the disk is plain.
    for (name, path) in [
        ("...", &["...", "x"][..]),
        ("~", &["$HOME", "%2e%2e"]),
        (".. ", &[".. ", ". ."]),
        ("C:t", &["D:x"]),
        ("t", &["a:stream"]),
    ] {
        let mut torrent = Torrent::new(name, 16_384, &[("ok", 3), (&path.join("/"), 3)]);
        torrent.files.truncate(2);
        let folder = Folder::new();
        fs::write(folder.outer().join("witness"), b"here before").unwrap();
        let storage = open(&folder, &torrent.info).unwrap();
        torrent.fetch(&storage, 0);
        assert_eq!(folder.files().len(), 2, "{name:?} {path:?}");
        let beside: Vec<String> = folder
            .everything()
            .into_keys()
            .filter(|path| !path.starts_with("root/"))
            .collect();
        assert_eq!(beside, ["root", "witness"]);
    }
}

#[test]
fn names_that_are_one_name_on_some_disks_are_refused() {
    for (one, other) in [
        (&["Read.me"][..], &["READ.ME"][..]),
        (&["sub", "a"], &["SUB", "A"]),
        (&["caf\u{e9}"], &["cafe\u{301}"]),
        (&["stra\u{df}e"], &["STRASSE"]),
        // A file that is also a folder.
        (&["a"], &["A", "b"]),
        (&["\u{e9}", "b"], &["E\u{301}"]),
    ] {
        let info = with_paths("t", one, other).unwrap();
        let folder = Folder::new();
        let before = folder.everything();
        let result = open(&folder, &info);
        assert!(
            matches!(&result, Err(Error::SamePlace { file: 1, .. })),
            "{one:?} {other:?}: {result:?}"
        );
        assert_eq!(folder.everything(), before);
    }
    // The same name, letter by letter, is refused earlier.
    assert!(with_paths("t", &["a"], &["a"]).is_err());
    assert!(with_paths("t", &["a"], &["a", "b"]).is_err());
}

#[test]
fn a_file_where_a_folder_must_be_and_the_other_way_around() {
    let torrent = plain();
    let folder = Folder::new();
    fs::create_dir(folder.root().join("t")).unwrap();
    fs::write(folder.root().join("t/sub"), b"a file").unwrap();
    let before = folder.everything();
    let result = open(&folder, &torrent.info);
    let path = folder.root().join("t").join("sub");
    assert!(
        matches!(&result, Err(Error::NotAFolder(at)) if *at == path),
        "{result:?}"
    );
    assert_eq!(folder.everything(), before);

    let folder = Folder::new();
    fs::create_dir_all(folder.root().join("t/b/c")).unwrap();
    let path = folder.root().join("t").join("b");
    let result = open(&folder, &torrent.info);
    assert!(
        matches!(&result, Err(Error::NotAFile(at)) if *at == path),
        "{result:?}"
    );

    // The download folder itself is a file.
    let folder = Folder::new();
    let root = folder.root().join("x");
    fs::write(&root, b"").unwrap();
    let result = DiskStorage::open(&root, &torrent.info, Selection::all());
    assert!(
        matches!(&result, Err(Error::NotAFolder(at)) if *at == root),
        "{result:?}"
    );
}

/// Makes a link at `link` that leads to `target`.
#[cfg(unix)]
fn link(target: impl AsRef<std::path::Path>, link: impl AsRef<std::path::Path>) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(unix)]
#[test]
fn a_link_in_the_folder_is_not_followed() {
    let torrent = plain();
    // At the folder of the torrent, at a folder in it, at a file, at a file
    // that nobody selected, and at a name nothing is behind.
    for (at, target) in [
        ("t", "outside"),
        ("t/sub", "outside"),
        ("t/b", "outside/witness"),
        ("t/sub/a", "outside/witness"),
        ("t/b", "outside/not there"),
        ("t/sub", "root/t"),
        (".t.parts", "outside/witness"),
    ] {
        let folder = Folder::new();
        fs::create_dir(folder.outer().join("outside")).unwrap();
        fs::write(folder.outer().join("outside/witness"), b"untouched").unwrap();
        let at = folder.root().join(at);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        link(folder.outer().join(target), &at);
        let before = folder.everything();
        for selection in [Selection::all(), Selection::only([1])] {
            let result = DiskStorage::open(folder.root(), &torrent.info, selection);
            assert!(
                matches!(&result, Err(Error::Symlink(path)) if *path == at),
                "{result:?}"
            );
        }
        assert_eq!(folder.everything(), before);
    }
}

#[cfg(unix)]
#[test]
fn a_link_that_appears_later_is_not_followed() {
    let torrent = plain();
    let folder = Folder::new();
    let outside = folder.outer().join("outside");
    fs::create_dir(&outside).unwrap();
    let storage = open(&folder, &torrent.info).unwrap();
    fs::create_dir(folder.root().join("t")).unwrap();
    let at = folder.root().join("t").join("sub");
    link(&outside, &at);
    let block = torrent.blocks(0)[0];
    let result = storage.write_block(block, torrent.data_of(block));
    assert!(
        matches!(&result, Err(Error::Symlink(path)) if *path == at),
        "{result:?}"
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    // The same for reading: a file that was good and is a link now.
    fs::remove_file(&at).unwrap();
    torrent.fetch(&storage, 0);
    let file = storage.path(0).unwrap();
    fs::rename(&file, outside.join("a")).unwrap();
    link(outside.join("a"), &file);
    let result = storage.check(&mut |_| {}, &false.into());
    assert!(
        matches!(&result, Err(Error::Symlink(path)) if *path == file),
        "{result:?}"
    );
}

#[cfg(unix)]
#[test]
fn the_download_folder_itself_may_be_a_link() {
    let torrent = plain();
    let folder = Folder::new();
    let root = folder.outer().join("to root");
    link(folder.root(), &root);
    let storage = DiskStorage::open(&root, &torrent.info, Selection::all()).unwrap();
    torrent.fetch(&storage, 0);
    assert_eq!(folder.files(), ["t/b", "t/sub/a"]);
}

#[cfg(unix)]
#[test]
fn something_that_is_neither_file_nor_folder_is_refused() {
    let torrent = plain();
    // A socket; opening a pipe would wait for its other end. The path of a
    // socket must be short, so it is made from within the folder.
    let folder = Folder::new();
    fs::create_dir(folder.root().join("t")).unwrap();
    let at = folder.root().join("t").join("b");
    let Ok(_socket) = std::os::unix::net::UnixListener::bind(&at) else {
        // The path to the target folder is too long for one here.
        return;
    };
    let result = open(&folder, &torrent.info);
    assert!(
        matches!(&result, Err(Error::NotAFile(path)) if *path == at),
        "{result:?}"
    );
}

#[test]
fn a_piece_nobody_can_ask_for_is_refused() {
    let info = Item::dict([
        ("name", Item::from("t")),
        ("piece length", Item::from(i64::MAX)),
        ("pieces", Item::from(vec![0; 20])),
        ("length", Item::from(1i64 << 40)),
    ]);
    let info = Info::from_bytes(&info.encode()).unwrap();
    let folder = Folder::new();
    let memory = MemoryStorage::new(&info, Selection::all());
    assert!(matches!(memory, Err(Error::PieceTooLong(length)) if length == 1 << 40));
    assert!(matches!(open(&folder, &info), Err(Error::PieceTooLong(_))));
    assert!(folder.files().is_empty());
}

#[test]
fn a_name_that_is_as_long_as_can_be_still_has_a_side_file() {
    let name = "n".repeat(255);
    let torrent = Torrent::new(&name, 16_384, &[("a", 100), ("b", 100)]);
    let folder = Folder::new();
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::only([1])).unwrap();
    torrent.fetch(&storage, 0);
    let side_file = format!(".{}.parts", torrent.info.info_hash());
    assert_eq!(folder.files(), [side_file, format!("{name}/b")]);
}
