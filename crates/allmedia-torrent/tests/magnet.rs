//! Magnet links through the public API.

mod common;

use allmedia_torrent::magnet::{Error, Magnet};
use allmedia_torrent::metainfo::Unsupported;
use allmedia_torrent::{InfoHash, Metainfo};
use common::Random;

#[test]
fn a_link_as_sites_publish_them() {
    let link = "magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c\
        &dn=Big+Buck+Bunny\
        &tr=udp%3A%2F%2Ftracker.example.org%3A6969\
        &tr=wss%3A%2F%2Ftracker.example.com\
        &ws=https%3A%2F%2Fseed.example.net%2Fbig-buck-bunny.mp4\
        &xl=276445467";
    let magnet: Magnet = link.parse().unwrap();
    assert_eq!(
        magnet.info_hash().to_string(),
        "dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c"
    );
    assert_eq!(magnet.name(), Some("Big Buck Bunny"));
    assert_eq!(
        magnet.trackers(),
        [
            "udp://tracker.example.org:6969",
            "wss://tracker.example.com"
        ]
    );
    assert_eq!(
        magnet.web_seeds(),
        ["https://seed.example.net/big-buck-bunny.mp4"]
    );
    assert_eq!(magnet.length(), Some(276_445_467));
}

#[test]
fn hex_and_base32_links_name_the_same_torrent() {
    // The 20 bytes "12345678901234567890", written both ways.
    let hex: Magnet = "magnet:?xt=urn:btih:3132333435363738393031323334353637383930"
        .parse()
        .unwrap();
    let base32: Magnet = "magnet:?xt=urn:btih:GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        .parse()
        .unwrap();
    assert_eq!(hex.info_hash(), base32.info_hash());
    assert_eq!(hex.info_hash().as_bytes(), b"12345678901234567890");
    // A base32 link is printed in hex.
    assert_eq!(
        base32.to_string(),
        "magnet:?xt=urn:btih:3132333435363738393031323334353637383930"
    );
}

#[test]
fn a_version_2_only_link_is_unsupported() {
    let link = "magnet:?xt=urn:btmh:1220caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e\
        &dn=only+v2&tr=http%3A%2F%2Ft.example%2Fa";
    assert_eq!(
        link.parse::<Magnet>(),
        Err(Error::Unsupported(Unsupported::V2Only))
    );
}

#[test]
fn a_link_made_from_a_torrent_file_names_that_torrent() {
    let bytes = b"d8:announce20:http://t.example/ann4:infod6:lengthi5e4:name5:a b.c\
        12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let torrent = Metainfo::from_bytes(bytes).unwrap();
    let link = torrent.magnet().to_string();
    assert_eq!(
        link,
        format!(
            "magnet:?xt=urn:btih:{}&dn=a%20b.c&xl=5&tr=http%3A%2F%2Ft.example%2Fann",
            torrent.info_hash()
        )
    );
    let magnet: Magnet = link.parse().unwrap();
    assert_eq!(magnet.info_hash(), torrent.info_hash());
    assert_eq!(magnet.name(), Some(torrent.info().name()));
    assert_eq!(magnet.length(), Some(torrent.info().total_length()));
}

/// Text made of the characters that are hard for a link: its own
/// punctuation, spaces, escapes, and characters of two, three and four bytes.
fn text(random: &mut Random) -> String {
    const ALPHABET: &[char] = &[
        'a',
        'Z',
        '0',
        '9',
        ' ',
        '+',
        '%',
        '&',
        '=',
        '?',
        '#',
        '/',
        ':',
        '.',
        '-',
        '_',
        '~',
        '[',
        ']',
        '"',
        '\'',
        '\\',
        '\t',
        '\n',
        '\0',
        'é',
        'ß',
        '文',
        '件',
        '\u{1f600}',
        '\u{fffd}',
    ];
    let length = random.below(24);
    (0..length).map(|_| *random.pick(ALPHABET)).collect()
}

/// A link with a random number of every part, built through the API.
fn built(random: &mut Random) -> Magnet {
    let mut hash = [0; 20];
    hash.fill_with(|| random.byte());
    let mut magnet = Magnet::new(InfoHash::new(hash));
    if random.one_in(2) {
        magnet = magnet.with_name(text(random));
    }
    if random.one_in(2) {
        magnet = magnet.with_length(random.next());
    }
    for _ in 0..random.below(4) {
        magnet = magnet.with_tracker(&text(random));
    }
    for _ in 0..random.below(3) {
        magnet = magnet.with_web_seed(&text(random));
    }
    for _ in 0..random.below(3) {
        magnet = magnet.with_peer(&text(random));
    }
    magnet
}

#[test]
fn printing_then_parsing_gives_the_same_link_for_any_content() {
    let mut random = Random::new(0x6d61_676e_6574);
    for _ in 0..3000 {
        let magnet = built(&mut random);
        let link = magnet.to_string();
        assert_eq!(link.parse::<Magnet>(), Ok(magnet), "{link}");
    }
}

#[test]
fn any_link_that_parses_survives_printing() {
    // Links assembled from raw text, unknown parameters included: whatever
    // parses must print to a link that parses to the same value.
    const KEYS: &[&str] = &[
        "xt", "xt.1", "dn", "xl", "tr", "tr.1", "ws", "x.pe", "so", "kt", "as", "xs", "x.y", "",
        "tr.x", "XT", "%74r", "a%3Db",
    ];
    const TOPICS: &[&str] = &[
        "urn:btih:a9993e364706816aba3e25717850c26c9cd0d89d",
        "urn:btih:VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5",
        "urn:btih:GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
        "urn:btih:short",
        "urn:btmh:1220caf1e1c30e81",
        "urn:sha1:VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5",
        "URN:BTIH:A9993E364706816ABA3E25717850C26C9CD0D89D",
    ];
    let mut random = Random::new(0x726f_756e_6474);
    let mut parsed = 0;
    for _ in 0..3000 {
        let mut link = String::from("magnet:?");
        for index in 0..random.below(8) {
            if index > 0 {
                link.push('&');
            }
            let key = *random.pick(KEYS);
            link.push_str(key);
            if !random.one_in(10) {
                link.push('=');
            }
            if key.to_ascii_lowercase().starts_with("xt") && !random.one_in(4) {
                link.push_str(random.pick(TOPICS));
            } else {
                link.push_str(&text(&mut random).replace('&', "%26"));
            }
        }
        // No error is wrong here; a panic would be.
        if let Ok(magnet) = link.parse::<Magnet>() {
            parsed += 1;
            let printed = magnet.to_string();
            assert_eq!(
                printed.parse::<Magnet>(),
                Ok(magnet),
                "{link:?} -> {printed:?}"
            );
        }
    }
    assert!(parsed > 500, "only {parsed} links parsed");
}
