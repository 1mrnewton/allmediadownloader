//! Torrents with file names that hide their ending: what is on the disk has
//! the name it shows, no file takes the place of another, and a download that
//! is resumed finds its files.

#![allow(clippy::unwrap_used)]

mod common;
#[path = "storage/support.rs"]
#[allow(dead_code, reason = "each test file uses its own part of this")]
mod support;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use allmedia_torrent::bencode::Item;
use allmedia_torrent::storage::{DiskStorage, Error, Selection};
use allmedia_torrent::{Info, metainfo};
use support::{Folder, Torrent, counting};

/// The invisible characters that set the direction of text.
const DIRECTION: [char; 12] = [
    '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
];

/// A torrent named `name` of files of one byte at `paths`, whose parts are
/// parted by `/`.
fn info(name: &str, paths: &[&str]) -> Result<Info, metainfo::Error> {
    let file = |path: &&str| {
        Item::dict([
            ("length", Item::from(1)),
            ("path", Item::list(path.split('/').map(Item::from))),
        ])
    };
    let info = Item::dict([
        ("name", Item::from(name)),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(vec![0; 20])),
        ("files", Item::list(paths.iter().map(file))),
    ]);
    Info::from_bytes(&info.encode())
}

/// The places on disk of the files of such a torrent.
fn places(name: &str, paths: &[&str]) -> Vec<PathBuf> {
    let info = info(name, paths).unwrap();
    (0..paths.len())
        .map(|file| info.safe_path(file).unwrap())
        .collect()
}

#[test]
fn a_name_on_the_disk_has_the_ending_it_shows() {
    for c in DIRECTION {
        let given = [
            format!("photo{c}gpj.exe"),
            format!("{c}front.exe"),
            format!("end.exe{c}"),
            format!("sub{c}/deep.exe"),
            format!("whole/{c}"),
        ];
        let paths = given.each_ref().map(String::as_str);
        let expected = [
            "al bum/photogpj.exe",
            "al bum/front.exe",
            "al bum/end.exe",
            "al bum/sub/deep.exe",
            "al bum/whole/_",
        ];
        let name = format!("al {c}bum{c}");
        let on_disk = places(&name, &paths);
        assert_eq!(on_disk, expected.map(PathBuf::from), "{:x}", u32::from(c));
        // The same every time, because only the torrent decides it.
        assert_eq!(on_disk, places(&name, &paths));
        // What the torrent said is still there to show.
        let info = info(&name, &paths).unwrap();
        assert_eq!(
            (info.name(), &info.files()[1].path()[0]),
            (&*name, &given[1])
        );

        // The name of a single file is that of the torrent.
        let single = Torrent::single(&given[0], 16_384, 1).info;
        assert_eq!(single.safe_path(0), Some(PathBuf::from("photogpj.exe")));
        let single = Torrent::single(&c.to_string(), 16_384, 1).info;
        assert_eq!(single.safe_path(0), Some(PathBuf::from("_")));
    }
}

#[test]
fn a_torrent_whose_names_become_equal_is_refused() {
    for c in DIRECTION {
        let hidden = |path: &str| path.replace('^', &c.to_string());
        for (one, other) in [
            ("a.exe", "a^.exe"),
            ("^a.exe", "a.exe^"),
            ("^", "_"),
            ("^", "^^"),
            ("sub/a", "s^ub/a"),
            // A file where another needs a folder.
            ("sub/a", "sub^"),
            ("s^ub", "sub/a"),
        ] {
            let paths = [&*hidden(one), &*hidden(other)];
            assert_eq!(
                info("t", &paths),
                Err(metainfo::Error::PathConflict(1)),
                "{one} {other} {:x}",
                u32::from(c)
            );
        }
        // One folder under two names holds the files of both.
        let paths = [&*hidden("sub/a"), &*hidden("s^ub/b")];
        assert_eq!(
            places("t", &paths),
            ["t/sub/a", "t/sub/b"].map(PathBuf::from)
        );
        // Letter case is the storage's to compare, and it sees the same names.
        let folder = Folder::new();
        let info = info("t", &["a.exe", &hidden("A^.EXE")]).unwrap();
        let opened = DiskStorage::open(folder.root(), &info, Selection::all());
        assert!(matches!(opened, Err(Error::SamePlace { file: 1, .. })));
        assert!(folder.files().is_empty());
    }
}

#[test]
fn a_download_with_hidden_names_is_resumed() {
    const PIECE: usize = 16_384;
    let files = [
        ("photo\u{202E}gpj.exe", 2 * PIECE),
        ("\u{200F}", PIECE + 5),
        ("\u{2066}notes\u{2069}/read.me\u{200E}", 3 * PIECE),
    ];
    let torrent = Torrent::new("al\u{202D}bum", PIECE, &files);
    let folder = Folder::new();
    let open = || DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    let storage = open();
    for piece in [0, 1, 2, 4] {
        torrent.fetch(&storage, piece);
    }
    let saved = storage.save_state().unwrap();
    drop(storage);

    // After a restart nothing has to be read, and the rest goes to the same
    // files.
    let storage = open();
    let (pieces, hashed) =
        counting(|progress| storage.resume(&saved, progress, &AtomicBool::new(false)));
    assert_eq!(
        (pieces.iter().collect::<Vec<_>>(), hashed),
        (vec![0, 1, 2, 4], 0)
    );
    torrent.fetch_wanted(&storage);
    let content = folder.everything();
    for (path, data) in ["photogpj.exe", "_", "notes/read.me"]
        .iter()
        .zip(&torrent.files)
    {
        assert_eq!(content[&format!("root/album/{path}")].as_ref(), Some(data));
    }
    drop(storage);
    // The side file with the borders of pieces is not one of them.
    let names = folder.files();
    let of_torrent = names.iter().filter(|name| name.starts_with("album/"));
    assert_eq!(of_torrent.count(), files.len());
}
