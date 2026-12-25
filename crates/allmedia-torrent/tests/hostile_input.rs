//! Thousands of random and damaged inputs through the bencode decoder and
//! the torrent reader. Nothing may panic, nesting must stay within the limit,
//! and whatever is accepted must keep the promises the API makes.
//!
//! The inputs come from a generator with a fixed seed, so a failure can be
//! run again.

mod common;

use std::collections::HashSet;
use std::path::Component;

use allmedia_torrent::bencode::{self, ErrorKind, Item, Kind, MAX_DEPTH, Value};
use allmedia_torrent::{Info, InfoHash, Metainfo};
use common::Random;

/// How many lists and dictionaries deep the deepest value sits.
fn depth(value: &Value<'_>) -> usize {
    match value.kind() {
        Kind::List(items) => 1 + items.iter().map(depth).max().unwrap_or(0),
        Kind::Dict(dict) => {
            1 + dict
                .iter()
                .map(|(_, value)| depth(value))
                .max()
                .unwrap_or(0)
        }
        _ => 0,
    }
}

/// What one input turned out to be.
struct Outcome {
    /// It is bencode.
    decoded: bool,
    /// It is a torrent.
    torrent: bool,
    /// It is a torrent with more than one file to write.
    several_files: bool,
    /// It is a torrent with padding in it.
    padding: bool,
}

/// Runs one input through everything that reads bytes and checks what comes
/// back.
fn check(input: &[u8]) -> Outcome {
    let decoded = bencode::decode(input);
    if let Ok(value) = &decoded {
        assert!(depth(value) <= MAX_DEPTH);
        assert_eq!(value.raw(), input);
        // Whatever was accepted can be written again and read again.
        let item = value.to_item();
        let again = item.encode();
        assert_eq!(
            bencode::decode(&again).map(|value| value.to_item()),
            Ok(item)
        );
    }
    match bencode::decode_prefix(input) {
        Ok((value, rest)) => {
            assert!(depth(&value) <= MAX_DEPTH);
            assert_eq!(value.raw().len() + rest.len(), input.len());
            assert_eq!(decoded.is_ok(), rest.is_empty());
        }
        Err(error) => {
            assert!(error.offset() <= input.len());
            assert_eq!(decoded.as_ref().err(), Some(&error));
        }
    }

    let torrent = Metainfo::from_bytes(input);
    if let Ok(torrent) = &torrent {
        check_info(torrent.info());
        assert_eq!(torrent.info_hash(), torrent.info().info_hash());
        for tier in torrent.tracker_tiers() {
            assert!(!tier.is_empty());
            assert!(tier.iter().all(|url| !url.trim().is_empty()));
        }
        // Its magnet link must be one.
        let magnet = torrent.magnet();
        assert_eq!(magnet.to_string().parse(), Ok(magnet));
    }
    if let Ok(info) = Info::from_bytes(input) {
        check_info(&info);
        assert_eq!(info.as_bytes(), input);
    }
    let files = torrent
        .as_ref()
        .map_or(&[][..], |torrent| torrent.info().files());
    let padding = files.iter().filter(|file| file.is_padding()).count();
    Outcome {
        decoded: decoded.is_ok(),
        torrent: torrent.is_ok(),
        several_files: files.len() - padding > 1,
        padding: padding > 0,
    }
}

/// The promises an accepted info dictionary makes.
fn check_info(info: &Info) {
    assert_eq!(info.info_hash(), InfoHash::of(info.as_bytes()));
    assert!(info.piece_length() > 0);
    assert!(!info.files().is_empty());
    assert_eq!(info.pieces().len(), info.piece_count());
    assert_eq!(
        info.piece_count() as u64,
        info.total_length().div_ceil(info.piece_length())
    );

    let mut offset = 0u64;
    for file in info.files() {
        assert_eq!(file.offset(), offset);
        offset = offset
            .checked_add(file.length())
            .expect("lengths were checked");
        // Only padding may come without a path.
        assert!(file.is_padding() || !file.path().is_empty());
    }
    assert_eq!(offset, info.total_length());
    if let Some(last) = info.piece_count().checked_sub(1) {
        let size = info.piece_size(last).expect("the last piece exists");
        assert!(size > 0 && size <= info.piece_length());
    }
    assert_eq!(info.piece_size(info.piece_count()), None);

    // No file may land outside the folder its path is joined onto, and no
    // two files on the same path. Padding has no path on disk at all.
    let mut seen = HashSet::new();
    for (index, file) in info.files().iter().enumerate() {
        let Some(path) = info.safe_path(index) else {
            assert!(file.is_padding());
            continue;
        };
        assert!(!file.is_padding());
        assert!(path.is_relative(), "{path:?}");
        assert!(path.components().count() >= 1);
        assert!(
            path.components()
                .all(|part| matches!(part, Component::Normal(_))),
            "{path:?}"
        );
        assert!(seen.insert(path));
    }
    assert_eq!(info.safe_path(info.files().len()), None);
}

/// The bytes bencode is made of, and a few it is not.
const ALPHABET: &[u8] = b"ilde0123456789:-ilde0:1:a4:spam\xff\0 .";

fn soup(random: &mut Random, alphabet: &[u8]) -> Vec<u8> {
    let length = random.below(48);
    (0..length).map(|_| *random.pick(alphabet)).collect()
}

fn noise(random: &mut Random) -> Vec<u8> {
    let length = random.below(64);
    (0..length).map(|_| random.byte()).collect()
}

/// A random value, at most `levels` containers deep.
fn item(random: &mut Random, levels: usize) -> Item {
    const NUMBERS: &[i64] = &[0, 1, -1, 7, 20, 16384, i64::MAX, i64::MIN, 1 << 40];
    const STRINGS: &[&[u8]] = &[b"", b"a", b"spam", b"info", b"..", b"/", b"\xff\xfe", b"0:"];
    let kinds = if levels == 0 { 2 } else { 4 };
    match random.below(kinds) {
        0 => Item::Int(*random.pick(NUMBERS)),
        1 => Item::Bytes(random.pick(STRINGS).to_vec()),
        2 => Item::list(
            (0..random.below(4))
                .map(|_| item(random, levels - 1))
                .collect::<Vec<_>>(),
        ),
        _ => Item::dict(
            (0..random.below(4))
                .map(|_| (random.pick(STRINGS).to_vec(), item(random, levels - 1)))
                .collect::<Vec<_>>(),
        ),
    }
}

/// Damages `bytes` in one to three places.
fn damage(random: &mut Random, bytes: &mut Vec<u8>) {
    for _ in 0..=random.below(3) {
        let at = random.below(bytes.len() + 1);
        match random.below(7) {
            0 => bytes.truncate(at),
            1 => bytes.insert(at, *random.pick(ALPHABET)),
            2 => bytes.insert(at, random.byte()),
            3 if at < bytes.len() => {
                bytes.remove(at);
            }
            4 if at < bytes.len() => bytes[at] = *random.pick(ALPHABET),
            5 if at < bytes.len() => bytes[at] = bytes[at].wrapping_add(1),
            _ => {
                // Repeat a stretch of the input where it stands.
                let end = (at + random.below(12)).min(bytes.len());
                let stretch = bytes[at..end].to_vec();
                bytes.splice(at..at, stretch);
            }
        }
    }
}

fn hashes(count: u64) -> Vec<u8> {
    vec![0x5a; 20 * count as usize]
}

/// A torrent that is valid, or wrong in one of the ways torrents are wrong:
/// every field is drawn from good and bad candidates.
fn torrent(random: &mut Random) -> Vec<u8> {
    const NAMES: &[&[u8]] = &[
        b"name", b"a b.iso", b"", b".", b"..", b"/abs", b"a/b", b"a\\b", b"C:", b"nul", b"x.",
        b"caf\xe9", b"\0", b"\x95\\",
    ];
    const PARTS: &[&[u8]] = &[
        b"a",
        b"b",
        b"c",
        b"dir",
        b"sub",
        b"file.txt",
        b"",
        b".",
        b"..",
        b"/",
        b"/etc",
        b"a/b",
        b"..\\x",
        b"C:",
        b"con",
        b"a:b",
        b"a_b",
        b"x ",
        b"\xff",
        b"\xfe",
        b"%FF",
        b"\x95\\",
        b"\x95/",
        b"a\0",
        b"README",
        b"readme",
    ];
    const LENGTHS: &[i64] = &[0, 1, 5, 100, 16384, 40000, -1, i64::MAX];
    const PIECE_LENGTHS: &[i64] = &[16384, 16384, 16384, 1, 7, 0, -1, i64::MAX];

    let mut info: Vec<(&str, Item)> = Vec::new();
    if !random.one_in(20) {
        info.push(("name", Item::from(*random.pick(NAMES))));
    }
    if random.one_in(6) {
        info.push(("name.utf-8", item(random, 1)));
    }
    let piece_length = *random.pick(PIECE_LENGTHS);
    if !random.one_in(20) {
        info.push(("piece length", Item::from(piece_length)));
    }

    let mut total: u128 = 0;
    if random.one_in(2) || random.one_in(10) {
        let length = *random.pick(LENGTHS);
        total += u128::try_from(length).unwrap_or(0);
        info.push(("length", Item::from(length)));
    }
    if info.iter().all(|(key, _)| *key != "length") || random.one_in(10) {
        let mut files = Vec::new();
        for _ in 0..random.below(5) {
            let length = *random.pick(LENGTHS);
            total += u128::try_from(length).unwrap_or(0);
            let mut file = vec![("length", Item::from(length))];
            if !random.one_in(12) {
                let path = (0..random.below(4)).map(|_| Item::from(*random.pick(PARTS)));
                file.push(("path", Item::list(path)));
            }
            if random.one_in(8) {
                file.push(("path.utf-8", item(random, 2)));
            }
            if random.one_in(8) {
                file.push(("attr", Item::from("p")));
            }
            files.push(Item::dict(file));
        }
        info.push(("files", Item::list(files)));
    }

    // Mostly the right number of hashes, so that the checks after it run.
    let needed = u64::try_from(total)
        .ok()
        .and_then(|total| {
            u64::try_from(piece_length)
                .ok()
                .filter(|l| *l > 0)
                .map(|l| total.div_ceil(l))
        })
        .filter(|count| *count <= 5000);
    match needed {
        Some(count) if !random.one_in(8) => info.push(("pieces", Item::from(hashes(count)))),
        _ => match random.below(4) {
            0 => {}
            1 => info.push(("pieces", Item::from(vec![1; random.below(70)]))),
            2 => info.push(("pieces", Item::from(hashes(random.below(4) as u64)))),
            _ => info.push(("pieces", item(random, 1))),
        },
    }
    if random.one_in(6) {
        info.push(("private", item(random, 0)));
    }
    if random.one_in(12) {
        info.push(("meta version", Item::from(2)));
    }
    if random.one_in(12) {
        info.push(("file tree", item(random, 2)));
    }

    let mut top: Vec<(&str, Item)> = Vec::new();
    if !random.one_in(30) {
        top.push(("info", Item::dict(info)));
    }
    for key in [
        "announce",
        "announce-list",
        "url-list",
        "creation date",
        "comment",
        "created by",
    ] {
        match random.below(4) {
            0 => {}
            1 => top.push((key, Item::from("http://tracker.example/announce"))),
            2 => top.push((
                key,
                Item::list([
                    Item::list([Item::from("udp://one.example:6969"), Item::from(" ")]),
                    Item::from("http://two.example/a"),
                ]),
            )),
            _ => top.push((key, item(random, 3))),
        }
    }
    Item::dict(top).encode()
}

/// A torrent of several files that is right in everything but, now and then,
/// its paths: names in older encodings, some of them the same once shown,
/// names that are one name on disk, and padding with and without a path.
fn file_list(random: &mut Random) -> Vec<u8> {
    const NAMES: &[&[u8]] = &[b"name", b"caf\xe9", b"\x95\\\x8e\x86"];
    const PARTS: &[&[u8]] = &[
        b"a",
        b"b",
        b"dir",
        b"file.txt",
        b"con",
        b"a:b",
        b"a_b",
        b"x ",
        b"%FF",
        // Not UTF-8: Latin-1, Windows-1251 and Shift-JIS.
        b"\xff",
        b"\xfe",
        b"caf\xe9",
        b"\xcf\xe5",
        b"\xd1\xeb",
        b"\x95\\",
        b"\x95|",
        b"\x95_",
    ];
    const LENGTHS: &[u64] = &[0, 1, 5, 100, 16384, 40000];
    const PIECE_LENGTH: u64 = 16384;

    let mut files = Vec::new();
    let mut total = 0;
    for _ in 0..2 + random.below(5) {
        // Padding runs up to the next piece, as in a hybrid torrent.
        let short = total % PIECE_LENGTH;
        let padding = short != 0 && random.one_in(3);
        let length = if padding {
            PIECE_LENGTH - short
        } else {
            *random.pick(LENGTHS)
        };
        total += length;
        let mut file = vec![("length", Item::from(length as i64))];
        if padding {
            file.push(("attr", Item::from("p")));
            if !random.one_in(3) {
                let path = [Item::from(".pad"), Item::from(length.to_string())];
                file.push(("path", Item::list(path)));
            }
        } else {
            let parts = 1 + usize::from(random.one_in(3));
            let path = (0..parts).map(|_| Item::from(*random.pick(PARTS)));
            file.push(("path", Item::list(path)));
        }
        files.push(Item::dict(file));
    }
    let info = Item::dict([
        ("name", Item::from(*random.pick(NAMES))),
        ("piece length", Item::from(PIECE_LENGTH as i64)),
        ("pieces", Item::from(hashes(total.div_ceil(PIECE_LENGTH)))),
        ("files", Item::list(files)),
    ]);
    Item::dict([("info", info)]).encode()
}

#[test]
fn random_and_damaged_input_never_panics() {
    let mut random = Random::new(0x0068_6f73_7469_6c65);
    let mut inputs = 0;
    let mut decoded = 0;
    let mut torrents = 0;
    let mut several_files = 0;
    let mut padded = 0;
    let mut run = |input: &[u8]| {
        let outcome = check(input);
        inputs += 1;
        decoded += usize::from(outcome.decoded);
        torrents += usize::from(outcome.torrent);
        several_files += usize::from(outcome.several_files);
        padded += usize::from(outcome.padding);
    };

    for _ in 0..3000 {
        run(&noise(&mut random));
        run(&soup(&mut random, ALPHABET));
        run(&soup(&mut random, b"lde"));
    }
    for _ in 0..3000 {
        let mut bytes = item(&mut random, 5).encode();
        run(&bytes);
        damage(&mut random, &mut bytes);
        run(&bytes);
    }
    for _ in 0..3000 {
        let mut bytes = torrent(&mut random);
        run(&bytes);
        damage(&mut random, &mut bytes);
        run(&bytes);
    }
    for _ in 0..1000 {
        let mut bytes = file_list(&mut random);
        run(&bytes);
        damage(&mut random, &mut bytes);
        run(&bytes);
    }

    assert_eq!(inputs, 23_000);
    // The generators must reach both sides of every check.
    assert!(decoded > 5000, "{decoded} inputs decoded");
    assert!(decoded < inputs - 5000, "{decoded} inputs decoded");
    assert!(torrents > 300, "{torrents} torrents accepted");
    assert!(several_files > 300, "{several_files} with several files");
    assert!(padded > 100, "{padded} with padding");
}

#[test]
fn nesting_of_any_depth_is_bounded() {
    let mut random = Random::new(0x6e65_7374);
    for _ in 0..300 {
        // A run of opening brackets, then a value, then closed properly:
        // valid bencode at any depth, so only the limit can refuse it.
        let levels = random.below(3 * MAX_DEPTH);
        let mut input = Vec::new();
        let mut closers = 0;
        for _ in 0..levels {
            if random.one_in(2) {
                input.push(b'l');
            } else {
                input.extend_from_slice(b"d1:k");
            }
            closers += 1;
        }
        input.extend_from_slice(b"i1e");
        input.resize(input.len() + closers, b'e');

        match bencode::decode(&input) {
            Ok(value) => {
                assert!(levels <= MAX_DEPTH);
                assert_eq!(depth(&value), levels);
            }
            Err(error) => {
                assert!(levels > MAX_DEPTH);
                assert_eq!(error.kind(), ErrorKind::TooDeep);
            }
        }
        // The same bytes as a torrent, and as the info of a torrent.
        assert!(Metainfo::from_bytes(&input).is_err());
        let wrapped = [&b"d4:info"[..], &input, b"e"].concat();
        assert!(Metainfo::from_bytes(&wrapped).is_err());
    }
}

#[test]
fn the_deepest_input_allowed_fits_a_small_stack() {
    // Decoding calls itself once per level, and so does everything that
    // walks the result. At the limit all of it must fit a stack far smaller
    // than the 2 MiB a thread gets by default.
    let walk = || {
        for open in [&b"l"[..], b"d1:k"] {
            let mut input = open.repeat(MAX_DEPTH);
            input.extend_from_slice(b"i1e");
            input.resize(input.len() + MAX_DEPTH, b'e');

            let value = bencode::decode(&input).expect("nesting at the limit is allowed");
            assert_eq!(depth(&value), MAX_DEPTH);
            let item = value.to_item();
            assert_eq!(item.encode(), input);
            assert!(!format!("{value:?}{item:?}").is_empty());
        }
    };
    let thread = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(walk)
        .expect("a thread can be started");
    assert!(thread.join().is_ok());
}

#[test]
fn a_megabyte_of_open_brackets_is_refused_at_once() {
    for open in [&b"l"[..], b"d1:k", b"d"] {
        let input = open.repeat(1_000_000);
        assert!(bencode::decode(&input).is_err());
        assert!(Metainfo::from_bytes(&input).is_err());
        assert!(Info::from_bytes(&input).is_err());
    }
}

#[test]
fn many_small_items_cost_memory_in_step_with_the_input() {
    // 200 000 empty strings in a list, and as many keys in a dictionary:
    // large, flat and valid. Both decode, in time and memory that follow the
    // input size.
    let list = [&b"l"[..], &b"0:".repeat(200_000), b"e"].concat();
    assert_eq!(
        bencode::decode(&list).unwrap().as_list().map(<[_]>::len),
        Some(200_000)
    );

    let mut dict = b"d".to_vec();
    for key in (0..200_000).rev() {
        dict.extend_from_slice(format!("6:{key:06}le").as_bytes());
    }
    dict.push(b'e');
    let value = bencode::decode(&dict).unwrap();
    let decoded = value.as_dict().unwrap();
    assert_eq!(decoded.len(), 200_000);
    assert!(!decoded.is_sorted());
    assert!(decoded.get("123456").is_some());
    // One repeated key among them is still found.
    dict.pop();
    dict.extend_from_slice(b"6:000000lee");
    assert_eq!(
        bencode::decode(&dict).unwrap_err().kind(),
        ErrorKind::DuplicateKey
    );
}

#[test]
fn a_file_list_with_very_deep_paths_stays_cheap() {
    // One file whose path has 20 000 parts, and 300 files in one folder
    // 2000 deep: the conflict check must not copy a path per level.
    let part = Item::from("d");
    let deep = Item::dict([
        ("length", Item::from(1)),
        ("path", Item::list(vec![part; 20_000])),
    ]);
    let mut files = vec![deep];
    for index in 0..300 {
        let mut path = vec![Item::from("e"); 2000];
        path.push(Item::from(format!("{index}")));
        files.push(Item::dict([
            ("length", Item::from(1)),
            ("path", Item::list(path)),
        ]));
    }
    let info = Item::dict([
        ("name", Item::from("deep")),
        ("piece length", Item::from(16384)),
        ("pieces", Item::from(hashes(1))),
        ("files", Item::list(files)),
    ]);
    let torrent = Metainfo::from_bytes(&Item::dict([("info", info)]).encode()).unwrap();
    assert_eq!(torrent.info().files().len(), 301);
    assert_eq!(torrent.info().files()[0].path().len(), 20_000);
    assert_eq!(
        torrent.info().safe_path(300).unwrap().components().count(),
        2002
    );
}
