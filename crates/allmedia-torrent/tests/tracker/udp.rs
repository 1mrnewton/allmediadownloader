//! The packets of BEP 15, byte for byte. The expected bytes are written out
//! by hand from the tables of the BEP.

use std::net::SocketAddr;

use allmedia_torrent::tracker::udp::{Family, Request, Response, UrlData};
use allmedia_torrent::tracker::{Announce, Error, Event, MAX_PEERS, Swarm};
use allmedia_torrent::{InfoHash, PeerId};

const TRANSACTION: u32 = 0xa1b2_c3d4;
const CONNECTION: u64 = 0x1122_3344_5566_7788;

fn announce() -> Announce {
    let mut announce = Announce::new(
        InfoHash::new(*b"%&\x00\xff5678901234567890"),
        PeerId::new(*b"-AM0100-abcdefghijkl"),
        0x1ae1,
    );
    announce.downloaded = 0x0102_0304_0506_0708;
    announce.left = 0x1112_1314_1516_1718;
    announce.uploaded = 0x2122_2324_2526_2728;
    announce.event = Event::Started;
    announce.key = 0xdead_beef;
    announce
}

/// The first 98 bytes of the packet that says the above.
fn announce_bytes() -> Vec<u8> {
    [
        &b"\x11\x22\x33\x44\x55\x66\x77\x88"[..], // connection id
        b"\x00\x00\x00\x01",                      // action: announce
        b"\xa1\xb2\xc3\xd4",                      // transaction id
        b"%&\x00\xff5678901234567890",            // info-hash
        b"-AM0100-abcdefghijkl",                  // peer id
        b"\x01\x02\x03\x04\x05\x06\x07\x08",      // downloaded
        b"\x11\x12\x13\x14\x15\x16\x17\x18",      // left
        b"\x21\x22\x23\x24\x25\x26\x27\x28",      // uploaded
        b"\x00\x00\x00\x02",                      // event: started
        b"\x00\x00\x00\x00",                      // IP address: the sender's
        b"\xde\xad\xbe\xef",                      // key
        b"\xff\xff\xff\xff",                      // peers wanted: -1
        b"\x1a\xe1",                              // port
    ]
    .concat()
}

fn request(announce: Announce, url_data: UrlData) -> Request {
    Request::Announce {
        connection_id: CONNECTION,
        transaction_id: TRANSACTION,
        announce,
        url_data,
    }
}

/// Checks a request in both directions.
fn check_request(request: &Request, bytes: &[u8]) {
    assert_eq!(request.to_bytes(), bytes);
    assert_eq!(Request::read(bytes).as_ref(), Ok(request));
}

/// Checks a response in both directions.
fn check_response(response: &Response, bytes: &[u8], family: Family) {
    assert_eq!(response.to_bytes(), bytes);
    assert_eq!(
        Response::read(bytes, TRANSACTION, family).as_ref(),
        Ok(response)
    );
}

#[test]
fn a_connect_request() {
    check_request(
        &Request::Connect {
            transaction_id: TRANSACTION,
        },
        b"\x00\x00\x04\x17\x27\x10\x19\x80\x00\x00\x00\x00\xa1\xb2\xc3\xd4",
    );
}

#[test]
fn a_connect_response() {
    check_response(
        &Response::Connect {
            transaction_id: TRANSACTION,
            connection_id: CONNECTION,
        },
        b"\x00\x00\x00\x00\xa1\xb2\xc3\xd4\x11\x22\x33\x44\x55\x66\x77\x88",
        Family::V4,
    );
}

#[test]
fn an_announce_request() {
    let bytes = announce_bytes();
    assert_eq!(bytes.len(), 98);
    check_request(&request(announce(), UrlData::default()), &bytes);

    for (event, number) in [
        (Event::None, 0),
        (Event::Completed, 1),
        (Event::Started, 2),
        (Event::Stopped, 3),
    ] {
        let mut announce = announce();
        announce.event = event;
        announce.num_want = Some(80);
        let mut bytes = bytes.clone();
        bytes[83] = number;
        bytes[92..96].copy_from_slice(&[0, 0, 0, 80]);
        check_request(&request(announce, UrlData::default()), &bytes);
    }
}

#[test]
fn a_number_of_peers_beyond_the_field_does_not_become_negative() {
    let mut announce = announce();
    announce.num_want = Some(u32::MAX);
    let bytes = request(announce, UrlData::default()).to_bytes();
    assert_eq!(bytes[92..96], [0x7f, 0xff, 0xff, 0xff]);
}

#[test]
fn the_path_of_the_link_follows_an_announce() {
    // The example of BEP 41.
    let data = UrlData::of_link("udp://tracker.example.com:80/dir?a=b&c=d");
    let mut bytes = announce_bytes();
    bytes.extend_from_slice(b"\x02\x0c/dir?a=b&c=d");
    check_request(&request(announce(), data.clone()), &bytes);
    // Padding, an option nobody knows, and what comes after the end.
    let mut padded = announce_bytes();
    padded
        .extend_from_slice(b"\x01\x02\x04/dir\x07\x02xx\x02\x00\x02\x08?a=b&c=d\x01\x00\x02\x01!");
    assert_eq!(Request::read(&padded), Ok(request(announce(), data)));

    // More than one option holds.
    let long = format!("/{}", "k".repeat(299));
    let data = UrlData::of_link(&format!("udp://t.example:80{long}"));
    let mut bytes = announce_bytes();
    bytes.extend_from_slice(b"\x02\xff");
    bytes.extend_from_slice(&long.as_bytes()[..255]);
    bytes.extend_from_slice(b"\x02\x2d");
    bytes.extend_from_slice(&long.as_bytes()[255..]);
    check_request(&request(announce(), data), &bytes);

    for link in ["udp://t.example:80", "udp://t.example:80/", "nonsense"] {
        assert_eq!(UrlData::of_link(link), UrlData::default(), "{link}");
    }
    assert_eq!(UrlData::of_link("udp://t.example:80?k").as_bytes(), b"?k");
}

#[test]
fn the_path_does_not_show_in_debug_output() {
    let data = UrlData::of_link("udp://t.example:80/s3cret");
    let request = request(announce(), data);
    let shown = format!("{request:?}");
    assert!(shown.contains("UrlData(7 bytes)"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

#[test]
fn an_announce_response_with_ipv4_peers() {
    check_response(
        &Response::Announce {
            transaction_id: TRANSACTION,
            interval: 1_800,
            leechers: 3,
            seeders: 258,
            peers: ["192.0.2.1:6881", "198.51.100.7:80"]
                .map(|peer| peer.parse().unwrap())
                .to_vec(),
        },
        b"\x00\x00\x00\x01\xa1\xb2\xc3\xd4\x00\x00\x07\x08\x00\x00\x00\x03\x00\x00\x01\x02\
          \xc0\x00\x02\x01\x1a\xe1\
          \xc6\x33\x64\x07\x00\x50",
        Family::V4,
    );
}

#[test]
fn an_announce_response_with_ipv6_peers() {
    check_response(
        &Response::Announce {
            transaction_id: TRANSACTION,
            interval: 1_800,
            leechers: 3,
            seeders: 258,
            peers: ["[2001:db8::1]:6881", "[2001:db8:1:2:3:4:5:6]:80"]
                .map(|peer| peer.parse().unwrap())
                .to_vec(),
        },
        b"\x00\x00\x00\x01\xa1\xb2\xc3\xd4\x00\x00\x07\x08\x00\x00\x00\x03\x00\x00\x01\x02\
          \x20\x01\x0d\xb8\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x1a\xe1\
          \x20\x01\x0d\xb8\x00\x01\x00\x02\x00\x03\x00\x04\x00\x05\x00\x06\x00\x50",
        Family::V6,
    );
}

#[test]
fn an_ipv4_peer_among_ipv6_peers() {
    let response = Response::Announce {
        transaction_id: TRANSACTION,
        interval: 1_800,
        leechers: 3,
        seeders: 258,
        peers: ["[::ffff:192.0.2.1]:6881", "[2001:db8::1]:80"]
            .map(|peer| peer.parse().unwrap())
            .to_vec(),
    };
    check_response(
        &response,
        b"\x00\x00\x00\x01\xa1\xb2\xc3\xd4\x00\x00\x07\x08\x00\x00\x00\x03\x00\x00\x01\x02\
          \x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\xff\xff\xc0\x00\x02\x01\x1a\xe1\
          \x20\x01\x0d\xb8\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x50",
        Family::V6,
    );
    // Whoever connects gets the plain address.
    let peers = response.into_reply().unwrap().peers;
    let expected: SocketAddr = "192.0.2.1:6881".parse().unwrap();
    assert_eq!(peers[0].address, expected);
    assert!(peers[1].address.is_ipv6());
}

#[test]
fn a_scrape_request() {
    let bytes = [
        &b"\x11\x22\x33\x44\x55\x66\x77\x88\x00\x00\x00\x02\xa1\xb2\xc3\xd4"[..],
        b"aaaaaaaaaaaaaaaaaaaa",
        b"bbbbbbbbbbbbbbbbbbbb",
    ]
    .concat();
    check_request(
        &Request::Scrape {
            connection_id: CONNECTION,
            transaction_id: TRANSACTION,
            info_hashes: vec![InfoHash::new([b'a'; 20]), InfoHash::new([b'b'; 20])],
        },
        &bytes,
    );
}

#[test]
fn a_scrape_response() {
    check_response(
        &Response::Scrape {
            transaction_id: TRANSACTION,
            swarms: vec![
                Swarm {
                    complete: 1,
                    incomplete: 3,
                    downloaded: 2,
                },
                Swarm {
                    complete: 0x0102_0304,
                    incomplete: 0,
                    downloaded: 0xffff_ffff,
                },
            ],
        },
        b"\x00\x00\x00\x02\xa1\xb2\xc3\xd4\
          \x00\x00\x00\x01\x00\x00\x00\x02\x00\x00\x00\x03\
          \x01\x02\x03\x04\xff\xff\xff\xff\x00\x00\x00\x00",
        Family::V4,
    );
}

#[test]
fn an_error_response() {
    let response = Response::Error {
        transaction_id: TRANSACTION,
        message: "unregistered torrent".to_owned(),
    };
    let bytes = b"\x00\x00\x00\x03\xa1\xb2\xc3\xd4unregistered torrent";
    check_response(&response, bytes, Family::V6);
    assert_eq!(
        response.into_reply(),
        Err(Error::Failure("unregistered torrent".to_owned()))
    );
}

#[test]
fn a_response_to_another_request_is_told_apart_first() {
    // Too short for a connect response, and with an unknown action: neither
    // matters when the packet is not for this request.
    for action in [0, 9] {
        let packet = [0, 0, 0, action, 0, 0, 0, 1];
        assert_eq!(
            Response::read(&packet, TRANSACTION, Family::V4),
            Err(Error::TransactionId {
                expected: TRANSACTION,
                found: 1
            })
        );
    }
}

#[test]
fn packets_that_are_too_short_are_errors() {
    let truncated = |needed, found| Err(Error::Truncated { needed, found });
    let full = b"\x00\x00\x00\x00\xa1\xb2\xc3\xd4\x00\x00\x07\x08\x00\x00\x00\x03\x00\x00\x01";
    let read = |packet: &[u8]| Response::read(packet, TRANSACTION, Family::V4);
    assert_eq!(read(&[]), truncated(8, 0));
    assert_eq!(read(&full[..7]), truncated(8, 7));
    assert_eq!(read(&full[..15]), truncated(16, 15));
    let mut announce = full.to_vec();
    announce[3] = 1;
    assert_eq!(read(&announce), truncated(20, 19));

    let bytes = announce_bytes();
    for (length, needed) in [(0, 16), (15, 16), (16, 98), (97, 98)] {
        let result = Request::read(&bytes[..length]);
        assert_eq!(
            result,
            Err(Error::Truncated {
                needed,
                found: length
            })
        );
    }
}

#[test]
fn packets_that_make_no_sense_are_errors() {
    let mut bytes = announce_bytes();
    bytes[83] = 4;
    assert!(matches!(Request::read(&bytes), Err(Error::Malformed(_))));
    bytes[11] = 3;
    assert_eq!(Request::read(&bytes), Err(Error::Action(3)));
    bytes[11] = 0;
    assert_eq!(Request::read(&bytes), Err(Error::ProtocolId(CONNECTION)));
    bytes.truncate(16);
    bytes[11] = 2;
    assert_eq!(Request::read(&bytes), Err(Error::HashCount(0)));

    let response = b"\x00\x00\x00\x04\xa1\xb2\xc3\xd4";
    let error = Response::read(response, TRANSACTION, Family::V4);
    assert_eq!(error, Err(Error::Action(4)));
}

#[test]
fn a_peer_list_of_odd_length_is_an_error() {
    let mut packet = b"\x00\x00\x00\x01\xa1\xb2\xc3\xd4".to_vec();
    packet.resize(20 + 19, 1);
    for (family, entry) in [(Family::V4, 6), (Family::V6, 18)] {
        assert_eq!(
            Response::read(&packet, TRANSACTION, family),
            Err(Error::CompactLength { length: 19, entry })
        );
    }
}

#[test]
fn a_reply_keeps_useful_peers_and_sane_numbers() {
    let mut packet = b"\x00\x00\x00\x01\xa1\xb2\xc3\xd4\xff\xff\xff\xff".to_vec();
    packet.resize(20, 0);
    // Port 0, then more peers than are kept.
    packet.extend_from_slice(&[192, 0, 2, 1, 0, 0]);
    for port in 1..=2 * MAX_PEERS as u16 {
        packet.extend_from_slice(&[192, 0, 2, 1]);
        packet.extend_from_slice(&port.to_be_bytes());
    }
    let response = Response::read(&packet, TRANSACTION, Family::V4).unwrap();
    let reply = response.into_reply().unwrap();
    assert_eq!(reply.interval.as_secs(), 6 * 60 * 60);
    assert_eq!(reply.min_interval, None);
    assert_eq!(reply.peers.len(), MAX_PEERS);
    let first: SocketAddr = "192.0.2.1:1".parse().unwrap();
    assert_eq!(reply.peers[0].address, first);
}

#[test]
fn the_family_is_that_of_the_wire() {
    for (address, family) in [
        ("192.0.2.1:80", Family::V4),
        ("[::ffff:192.0.2.1]:80", Family::V4),
        ("[2001:db8::1]:80", Family::V6),
    ] {
        assert_eq!(Family::of(&address.parse().unwrap()), family);
    }
}
