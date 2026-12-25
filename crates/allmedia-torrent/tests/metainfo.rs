//! Whole `.torrent` files through the public API: hand-written ones, to pin
//! the info-hash to the bytes in the file, and ones built with the crate's
//! own encoder and read back.

use std::path::PathBuf;

use allmedia_torrent::InfoHash;
use allmedia_torrent::bencode::{self, Item};
use allmedia_torrent::metainfo::{Error, Info, Metainfo, PathProblem};

/// SHA-1 computed here, apart from the crate's own hashing.
fn sha1(bytes: &[u8]) -> [u8; 20] {
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
    let mut hash = [0; 20];
    hash.copy_from_slice(digest.as_ref());
    hash
}

/// An info dictionary written by hand, keys in sorted order.
const INFO: &[u8] =
    b"d6:lengthi11e4:name9:hello.txt12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe";
/// `shasum` of `INFO`, run outside the tests.
const INFO_SHA1: &str = "b3cd00ea942d9ec8ce9beb89f4f6e7718b553703";

/// The same keys and values, written in an order BEP 3 does not allow. Files
/// like this exist, and their hash is that of these bytes.
const UNSORTED_INFO: &[u8] =
    b"d4:name9:hello.txt6:lengthi11e6:pieces20:AAAAAAAAAAAAAAAAAAAA12:piece lengthi16384ee";
/// `shasum` of `UNSORTED_INFO`, run outside the tests.
const UNSORTED_INFO_SHA1: &str = "0848ac094e5d457892f212ce67193983aae384c2";

/// A torrent file around `info`, written by hand.
fn hand_written(info: &[u8]) -> Vec<u8> {
    [
        &b"d8:announce22:http://t.example/a/ann"[..],
        b"7:comment4:note",
        b"4:info",
        info,
        b"e",
    ]
    .concat()
}

#[test]
fn the_info_hash_is_sha1_over_the_raw_info_bytes() {
    let torrent = Metainfo::from_bytes(&hand_written(INFO)).unwrap();
    assert_eq!(torrent.info_hash().as_bytes(), &sha1(INFO));
    assert_eq!(torrent.info_hash().to_string(), INFO_SHA1);
    assert_eq!(torrent.info().as_bytes(), INFO);
    assert_eq!(torrent.info().name(), "hello.txt");
    assert_eq!(torrent.info().total_length(), 11);
    assert_eq!(torrent.info().piece_length(), 16384);
    assert_eq!(torrent.info().pieces(), [*b"AAAAAAAAAAAAAAAAAAAA"]);
    assert_eq!(torrent.announce(), Some("http://t.example/a/ann"));
    assert_eq!(torrent.comment(), Some("note"));
}

#[test]
fn the_info_hash_follows_the_file_when_its_keys_are_unsorted() {
    let torrent = Metainfo::from_bytes(&hand_written(UNSORTED_INFO)).unwrap();
    assert_eq!(torrent.info_hash().as_bytes(), &sha1(UNSORTED_INFO));
    assert_eq!(torrent.info_hash().to_string(), UNSORTED_INFO_SHA1);
    assert_eq!(torrent.info().as_bytes(), UNSORTED_INFO);

    // Encoding the dictionary again would sort the keys and name a different
    // torrent: the hash must not come from a re-encoding.
    let reencoded = bencode::decode(UNSORTED_INFO).unwrap().to_item().encode();
    assert_eq!(reencoded, INFO);
    assert_ne!(torrent.info_hash().as_bytes(), &sha1(&reencoded));

    // Apart from the hash it reads the same as the sorted file.
    let sorted = Metainfo::from_bytes(&hand_written(INFO)).unwrap();
    assert_eq!(torrent.info().name(), sorted.info().name());
    assert_eq!(torrent.info().files(), sorted.info().files());
    assert_eq!(torrent.info().pieces(), sorted.info().pieces());
}

#[test]
fn unsorted_keys_around_info_do_not_change_the_hash() {
    let bytes = [&b"d4:info"[..], INFO, b"7:comment4:note8:announce3:x:ye"].concat();
    let torrent = Metainfo::from_bytes(&bytes).unwrap();
    assert_eq!(torrent.info_hash().to_string(), INFO_SHA1);
    assert_eq!(torrent.comment(), Some("note"));
    assert_eq!(torrent.announce(), Some("x:y"));
}

#[test]
fn an_info_dictionary_reads_on_its_own_with_the_same_hash() {
    let info = Info::from_bytes(UNSORTED_INFO).unwrap();
    assert_eq!(info.info_hash().to_string(), UNSORTED_INFO_SHA1);
    assert_eq!(info.info_hash(), InfoHash::of(UNSORTED_INFO));
}

#[test]
fn a_duplicate_key_in_info_is_not_a_torrent() {
    let info =
        b"d6:lengthi11e6:lengthi12e4:name1:x12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAAe";
    assert!(matches!(
        Metainfo::from_bytes(&hand_written(info)),
        Err(Error::Bencode(_))
    ));
}

/// `count` piece hashes that differ from each other.
fn hashes(count: usize) -> Vec<u8> {
    (0..count)
        .flat_map(|index| sha1(&index.to_be_bytes()))
        .collect()
}

fn file(length: i64, path: &[&str]) -> Item {
    Item::dict([
        ("length", Item::from(length)),
        (
            "path",
            Item::list(path.iter().map(|part| Item::from(*part))),
        ),
    ])
}

#[test]
fn a_single_file_torrent_built_with_the_encoder_reads_back() {
    let info = Item::dict([
        ("name", Item::from("disk.iso")),
        ("piece length", Item::from(262_144)),
        ("pieces", Item::from(hashes(4))),
        ("length", Item::from(1_000_000)),
    ]);
    let bytes = Item::dict([
        ("announce", Item::from("http://tracker.example/announce")),
        ("info", info.clone()),
    ])
    .encode();

    let torrent = Metainfo::from_bytes(&bytes).unwrap();
    let read = torrent.info();
    assert_eq!(torrent.info_hash().as_bytes(), &sha1(&info.encode()));
    assert_eq!(read.as_bytes(), info.encode());
    assert!(read.is_single_file());
    assert_eq!(read.name(), "disk.iso");
    assert_eq!(read.piece_length(), 262_144);
    assert_eq!(read.total_length(), 1_000_000);
    assert_eq!(read.piece_count(), 4);
    assert_eq!(read.pieces().as_flattened(), hashes(4));
    assert_eq!(read.piece_size(3), Some(1_000_000 - 3 * 262_144));
    assert_eq!(read.files().len(), 1);
    assert_eq!(read.files()[0].path(), ["disk.iso"]);
    assert_eq!(read.files()[0].length(), 1_000_000);
    assert_eq!(read.safe_path(0), Some(PathBuf::from("disk.iso")));
    assert!(!read.is_private());
    assert_eq!(
        torrent.tracker_tiers(),
        [["http://tracker.example/announce"]]
    );
}

#[test]
fn a_multi_file_torrent_built_with_the_encoder_reads_back() {
    let info = Item::dict([
        ("name", Item::from("album")),
        ("piece length", Item::from(32_768)),
        ("pieces", Item::from(hashes(3))),
        ("private", Item::from(1)),
        (
            "files",
            Item::list([
                file(40_000, &["01 - first.flac"]),
                file(30_000, &["02 - second.flac"]),
                file(1_234, &["art", "cover.jpg"]),
            ]),
        ),
    ]);
    let bytes = Item::dict([("info", info.clone())]).encode();

    let torrent = Metainfo::from_bytes(&bytes).unwrap();
    let read = torrent.info();
    assert_eq!(torrent.info_hash().as_bytes(), &sha1(&info.encode()));
    assert!(!read.is_single_file());
    assert!(read.is_private());
    assert_eq!(read.name(), "album");
    assert_eq!(read.total_length(), 71_234);
    assert_eq!(read.piece_count(), 3);
    assert_eq!(read.piece_size(2), Some(71_234 - 2 * 32_768));

    let files = read.files();
    let lengths: Vec<u64> = files.iter().map(|file| file.length()).collect();
    let offsets: Vec<u64> = files.iter().map(|file| file.offset()).collect();
    assert_eq!(lengths, [40_000, 30_000, 1_234]);
    assert_eq!(offsets, [0, 40_000, 70_000]);
    assert_eq!(files[2].path(), ["art", "cover.jpg"]);
    assert_eq!(
        read.safe_path(0),
        Some(PathBuf::from("album").join("01 - first.flac"))
    );
    assert_eq!(
        read.safe_path(2),
        Some(PathBuf::from("album").join("art").join("cover.jpg"))
    );
    assert!(torrent.tracker_tiers().is_empty());
}

#[test]
fn a_torrent_with_announce_list_and_url_list_reads_back() {
    let info = Item::dict([
        ("name", Item::from("data.bin")),
        ("piece length", Item::from(16_384)),
        ("pieces", Item::from(hashes(1))),
        ("length", Item::from(100)),
    ]);
    let tier = |urls: &[&str]| Item::list(urls.iter().map(|url| Item::from(*url)));
    let bytes = Item::dict([
        ("announce", Item::from("http://one.example/announce")),
        (
            "announce-list",
            Item::list([
                tier(&[
                    "http://one.example/announce",
                    "udp://one.example:6969/announce",
                ]),
                tier(&["https://two.example/announce"]),
            ]),
        ),
        (
            "url-list",
            tier(&[
                "https://mirror.example/pub/",
                "http://other.example/data.bin",
            ]),
        ),
        ("creation date", Item::from(1_766_620_800)),
        ("comment", Item::from("made for a test")),
        ("created by", Item::from("allmedia-torrent tests")),
        ("info", info.clone()),
    ])
    .encode();

    let torrent = Metainfo::from_bytes(&bytes).unwrap();
    assert_eq!(torrent.info_hash().as_bytes(), &sha1(&info.encode()));
    assert_eq!(torrent.announce(), Some("http://one.example/announce"));
    assert_eq!(
        torrent.announce_list(),
        [
            vec![
                "http://one.example/announce",
                "udp://one.example:6969/announce"
            ],
            vec!["https://two.example/announce"],
        ]
    );
    assert_eq!(
        torrent.tracker_tiers(),
        [
            vec![
                "http://one.example/announce",
                "udp://one.example:6969/announce"
            ],
            vec!["https://two.example/announce"],
        ]
    );
    assert_eq!(
        torrent.web_seeds(),
        [
            "https://mirror.example/pub/",
            "http://other.example/data.bin"
        ]
    );
    assert_eq!(torrent.creation_date(), Some(1_766_620_800));
    assert_eq!(torrent.comment(), Some("made for a test"));
    assert_eq!(torrent.created_by(), Some("allmedia-torrent tests"));
}

#[test]
fn a_torrent_that_reaches_outside_its_folder_is_refused() {
    let hostile = |path: &[&str]| {
        let info = Item::dict([
            ("name", Item::from("innocent")),
            ("piece length", Item::from(16_384)),
            ("pieces", Item::from(hashes(1))),
            ("files", Item::list([file(100, path)])),
        ]);
        Metainfo::from_bytes(&Item::dict([("info", info)]).encode())
    };
    let refused = |problem| Err(Error::UnsafePath { file: 0, problem });
    assert_eq!(
        hostile(&["..", "..", "etc", "passwd"]),
        refused(PathProblem::ParentDir)
    );
    assert_eq!(
        hostile(&["", "etc", "passwd"]),
        refused(PathProblem::Absolute)
    );
    assert_eq!(hostile(&["/etc/passwd"]), refused(PathProblem::Absolute));
    assert_eq!(hostile(&["a", "", "b"]), refused(PathProblem::Empty));
    assert_eq!(hostile(&["a/../../b"]), refused(PathProblem::Separator));
    assert!(hostile(&["a", "b"]).is_ok());
}
