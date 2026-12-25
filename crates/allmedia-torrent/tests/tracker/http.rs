//! Links to HTTP trackers and their replies.

use allmedia_torrent::bencode::Item;
use allmedia_torrent::tracker::{Announce, Error, Event, MAX_PEERS, Reply, Swarm, http};
use allmedia_torrent::{InfoHash, PeerId};

fn announce() -> Announce {
    let id = PeerId::new(*b"-AM0100-\x00\xff~._-abcdef");
    Announce::new(InfoHash::new([b'a'; 20]), id, 51_413)
}

fn addresses(reply: &Reply) -> Vec<String> {
    let addresses = reply.peers.iter().map(|peer| peer.address.to_string());
    addresses.collect()
}

#[test]
fn an_announce_link_says_everything_there_is_to_say() {
    let mut announce = announce();
    announce.uploaded = 1;
    announce.downloaded = 2;
    announce.left = u64::MAX;
    announce.event = Event::Stopped;
    announce.num_want = Some(0);
    announce.key = 0xbeef;
    announce.tracker_id = Some(b"a&b=\x01".to_vec());
    assert_eq!(
        http::announce_url("https://t.example:8443/announce", &announce).unwrap(),
        "https://t.example:8443/announce?info_hash=aaaaaaaaaaaaaaaaaaaa\
         &peer_id=-AM0100-%00%FF~._-abcdef&port=51413&uploaded=1&downloaded=2\
         &left=18446744073709551615&compact=1&key=0000beef&event=stopped&numwant=0\
         &trackerid=a%26b%3D%01"
    );
}

#[test]
fn a_regular_announce_has_no_event_and_leaves_the_number_of_peers_open() {
    let link = http::announce_url("http://t.example/announce", &announce()).unwrap();
    assert!(!link.contains("event="), "{link}");
    assert!(!link.contains("numwant="), "{link}");
    assert!(!link.contains("trackerid="), "{link}");
}

#[test]
fn the_query_of_the_link_stays() {
    for (link, start) in [
        (
            "http://t.example/a?passkey=x%20y",
            "http://t.example/a?passkey=x%20y&info_hash=",
        ),
        (
            "http://t.example/a?passkey=x&#top",
            "http://t.example/a?passkey=x&info_hash=",
        ),
        ("http://t.example/a?", "http://t.example/a?info_hash="),
        ("http://t.example?k=1", "http://t.example/?k=1&info_hash="),
        (" http://t.example ", "http://t.example/?info_hash="),
        (
            "HTTP://me:pw@[::1]:80/a",
            "HTTP://me:pw@[::1]:80/a?info_hash=",
        ),
    ] {
        let link = http::announce_url(link, &announce()).unwrap();
        assert!(link.starts_with(start), "{link}");
    }
}

#[test]
fn links_of_another_kind_are_refused() {
    for link in [
        "udp://t.example:80/s3cret",
        "wss://t.example/s3cret",
        "s3cret",
        "",
    ] {
        let error = http::announce_url(link, &announce()).unwrap_err();
        assert!(matches!(error, Error::UnsupportedLink(_)), "{link}");
        assert!(!format!("{error} {error:?}").contains("s3cret"));
    }
}

#[test]
fn a_scrape_link_follows_the_convention() {
    let hash = InfoHash::new([b'x'; 20]);
    for (link, scrape) in [
        ("http://t.example/announce", "http://t.example/scrape?"),
        ("http://t.example/x/announce", "http://t.example/x/scrape?"),
        (
            "http://t.example/announce.php",
            "http://t.example/scrape.php?",
        ),
        (
            "http://t.example/announce?k=1/2",
            "http://t.example/scrape?k=1/2&",
        ),
        (
            "http://t.example/announce/announce",
            "http://t.example/announce/scrape?",
        ),
    ] {
        assert_eq!(
            http::scrape_url(link, &[hash]).unwrap(),
            format!("{scrape}info_hash=xxxxxxxxxxxxxxxxxxxx")
        );
    }
    for link in [
        "http://t.example/s3cret",
        "http://t.example/announce/s3cret",
        "http://t.example/x%64announce?s3cret",
        "http://t.example",
    ] {
        let error = http::scrape_url(link, &[hash]).unwrap_err();
        assert!(matches!(error, Error::NoScrape(_)), "{link}");
        assert!(!format!("{error} {error:?}").contains("s3cret"));
    }

    let two = [hash, InfoHash::new([0; 20])];
    let link = http::scrape_url("http://t.example/announce", &two).unwrap();
    assert!(
        link.ends_with(&format!("xx&info_hash={}", "%00".repeat(20))),
        "{link}"
    );
    for count in [0, 75] {
        let hashes = vec![hash; count];
        let error = http::scrape_url("http://t.example/announce", &hashes);
        assert_eq!(error, Err(Error::HashCount(count)));
    }
}

#[test]
fn a_whole_reply_is_read() {
    let body = b"d8:completei12e10:incompletei3e8:intervali1800e12:min intervali900e\
        5:peers12:\xc0\x00\x02\x01\x1a\xe1\xc6\x33\x64\x07\x00\x50\
        6:peers618:\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x1a\xe1\
        10:tracker id3:abc15:warning message9:be polite\x65";
    let reply = http::read_announce(body).unwrap();
    assert_eq!(reply.interval.as_secs(), 1_800);
    assert_eq!(reply.min_interval.map(|wait| wait.as_secs()), Some(900));
    assert_eq!((reply.complete, reply.incomplete), (Some(12), Some(3)));
    assert_eq!(
        addresses(&reply),
        ["192.0.2.1:6881", "198.51.100.7:80", "[2001:db8::1]:6881"]
    );
    assert_eq!(reply.warning.as_deref(), Some("be polite"));
    assert_eq!(reply.tracker_id.as_deref(), Some(&b"abc"[..]));
}

fn dictionary(ip: &str, port: i64) -> Item {
    Item::dict([
        ("ip", Item::from(ip)),
        ("peer id", Item::from("-XX0000-abcdefghijkl")),
        ("port", Item::from(port)),
    ])
}

#[test]
fn the_old_list_of_dictionaries_is_read() {
    let peers = [
        dictionary("192.0.2.1", 6_881),
        dictionary("2001:db8::1", 6_882),
        // None of these can be a peer.
        dictionary("192.0.2.2", 0),
        dictionary("192.0.2.3", 65_536),
        dictionary("192.0.2.4", -1),
        dictionary("peer.example", 6_881),
        Item::from("192.0.2.5"),
        Item::dict([("ip", Item::from("192.0.2.6"))]),
        // This one has no id, which is not needed.
        Item::dict([("ip", Item::from("192.0.2.7")), ("port", Item::from(1))]),
    ];
    let body = Item::dict([
        ("interval", Item::from(1_800)),
        ("peers", Item::list(peers)),
    ]);
    let reply = http::read_announce(&body.encode()).unwrap();
    assert_eq!(
        addresses(&reply),
        ["192.0.2.1:6881", "[2001:db8::1]:6882", "192.0.2.7:1"]
    );
    assert_eq!(
        reply.peers[0].id,
        Some(PeerId::new(*b"-XX0000-abcdefghijkl"))
    );
    assert_eq!(reply.peers[2].id, None);
}

#[test]
fn every_form_of_peer_list_is_cut_at_the_limit() {
    let many = 3 * MAX_PEERS as i64;
    let dictionaries = (1..=many).map(|port| dictionary("192.0.2.1", port));
    let body = Item::dict([("peers", Item::list(dictionaries))]).encode();
    assert_eq!(http::read_announce(&body).unwrap().peers.len(), MAX_PEERS);

    let ports = 1..=many as u16;
    let v6: Vec<u8> = ports
        .flat_map(|port| [&[0x20; 16][..], &port.to_be_bytes()].concat())
        .collect();
    let body = Item::dict([("peers6", Item::from(v6))]).encode();
    assert_eq!(http::read_announce(&body).unwrap().peers.len(), MAX_PEERS);
}

#[test]
fn a_compact_list_of_odd_length_is_an_error() {
    for (key, length, entry) in [("peers", 7, 6), ("peers", 5, 6), ("peers6", 24, 18)] {
        let body = Item::dict([(key, Item::from(vec![1; length]))]).encode();
        assert_eq!(
            http::read_announce(&body),
            Err(Error::CompactLength { length, entry })
        );
    }
}

#[test]
fn a_refusal_is_an_error_with_the_reason() {
    for (body, reason) in [
        (&b"d14:failure reason12:unregisterede"[..], "unregistered"),
        // As BEP 48 writes it.
        (b"d14:failure_reason2:noe", "no"),
        (b"d14:failure reason0:e", "no reason given"),
        (b"d14:failure reasoni1ee", "no reason given"),
        // Whatever else there is.
        (b"d14:failure reason2:no8:intervali1800e5:peers0:e", "no"),
    ] {
        let failure = Error::Failure(reason.to_owned());
        assert_eq!(http::read_announce(body), Err(failure.clone()));
        assert_eq!(http::read_scrape(body), Err(failure));
    }
}

#[test]
fn what_is_missing_or_strange_does_not_spoil_a_reply() {
    // The answer to `stopped` often has no peers.
    let reply = http::read_announce(b"de").unwrap();
    assert_eq!(reply.interval.as_secs(), 1_800);
    assert_eq!((reply.complete, reply.peers.len()), (None, 0));

    let body = b"d8:completei-1e10:incomplete1:x8:interval2:606:peers600:15:warning message0:e";
    let body = String::from_utf8_lossy(body).replace("6:peers600:", "6:peers60:");
    let reply = http::read_announce(body.as_bytes()).unwrap();
    assert_eq!((reply.complete, reply.incomplete), (None, None));
    assert_eq!(reply.interval.as_secs(), 1_800);
    assert_eq!(reply.warning, None);
}

#[test]
fn what_is_no_reply_is_an_error() {
    for body in [&b""[..], b"<html>", b"d5:peers", b"d5:peers6:abcdefe "] {
        assert!(matches!(http::read_announce(body), Err(Error::Bencode(_))));
    }
    for body in [&b"le"[..], b"i1e", b"d5:peersi1ee", b"d6:peers6lee"] {
        assert!(matches!(
            http::read_announce(body),
            Err(Error::Malformed(_))
        ));
    }
    for body in [&b"de"[..], b"d5:filesle"] {
        assert!(http::read_scrape(body).is_err());
    }
}

#[test]
fn a_scrape_is_read() {
    // The example of BEP 48, and a key that is no info-hash.
    let body = b"d5:filesd2:hid8:completei1ee\
        20:xxxxxxxxxxxxxxxxxxxxd8:completei11e10:downloadedi13772e10:incompletei19ee\
        20:yyyyyyyyyyyyyyyyyyyyd8:completei21e10:downloadedi206e10:incompletei20eeee";
    let swarm = |complete, downloaded, incomplete| Swarm {
        complete,
        incomplete,
        downloaded,
    };
    assert_eq!(
        http::read_scrape(body).unwrap(),
        [
            (InfoHash::new([b'x'; 20]), swarm(11, 13_772, 19)),
            (InfoHash::new([b'y'; 20]), swarm(21, 206, 20)),
        ]
    );
}
