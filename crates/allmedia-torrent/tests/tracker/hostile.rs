//! Damaged replies and packets through every reader. Nothing may panic, and
//! what is accepted must keep the promises the API makes.
//!
//! The inputs come from a generator with a fixed seed, so a failure can be
//! run again.

use allmedia_torrent::InfoHash;
use allmedia_torrent::tracker::udp::{Family, Request, Response};
use allmedia_torrent::tracker::{
    MAX_INTERVAL, MAX_PEERS, MAX_SCRAPE_HASHES, MIN_INTERVAL, Reply, TrackerName, http,
};

use crate::common::Random;

const REPLIES: &[&[u8]] = &[
    b"d8:completei12e10:incompletei3e8:intervali1800e12:min intervali900e\
      5:peers12:\xc0\x00\x02\x01\x1a\xe1\xc6\x33\x64\x07\x00\x50\
      6:peers618:\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\x1a\xe1\
      10:tracker id3:abc15:warning message9:be politee",
    b"d8:intervali60e5:peersld2:ip9:192.0.2.17:peer id20:-XX0000-abcdefghijkl4:porti80ee\
      d2:ip11:2001:db8::14:porti6881eeee",
    b"d14:failure reason20:unregistered torrente",
    b"d5:filesd20:xxxxxxxxxxxxxxxxxxxxd8:completei11e10:downloadedi13772e10:incompletei19eeee",
];

const PACKETS: &[&[u8]] = &[
    // Responses to transaction 7: connect, announce, announce over IPv6 with
    // an IPv4 peer, scrape, error.
    b"\0\0\0\0\0\0\0\x07\x11\x22\x33\x44\x55\x66\x77\x88",
    b"\0\0\0\x01\0\0\0\x07\0\0\x07\x08\0\0\0\x03\0\0\x01\x02\
      \xc0\0\x02\x01\x1a\xe1\xc6\x33\x64\x07\0\x50\xc6\x33\x64\x07\0\x51",
    b"\0\0\0\x01\0\0\0\x07\0\0\x07\x08\0\0\0\x03\0\0\x01\x02\
      \0\0\0\0\0\0\0\0\0\0\xff\xff\xc0\0\x02\x01\x1a\xe1\
      \x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\0\x50",
    b"\0\0\0\x02\0\0\0\x07\0\0\0\x01\0\0\0\x02\0\0\0\x03",
    b"\0\0\0\x03\0\0\0\x07unregistered torrent",
    // Requests: connect, announce with an option, scrape.
    b"\0\0\x04\x17\x27\x10\x19\x80\0\0\0\0\0\0\0\x07",
    b"\x11\x22\x33\x44\x55\x66\x77\x88\0\0\0\x01\0\0\0\x07\
      aaaaaaaaaaaaaaaaaaaa-AM0100-abcdefghijkl\
      \0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\x02\0\0\0\0\0\0\0\x03\
      \0\0\0\x02\0\0\0\0\xde\xad\xbe\xef\xff\xff\xff\xff\x1a\xe1\x02\x05/path\x01\0",
    b"\x11\x22\x33\x44\x55\x66\x77\x88\0\0\0\x02\0\0\0\x07aaaaaaaaaaaaaaaaaaaa",
];

/// One to four changes: bytes replaced, taken out, put in, repeated, or the
/// end cut off.
fn damaged(random: &mut Random, sample: &[u8]) -> Vec<u8> {
    let mut input = sample.to_vec();
    for _ in 0..=random.below(4) {
        if input.is_empty() {
            break;
        }
        let at = random.below(input.len());
        let end = (at + 1 + random.below(24)).min(input.len());
        match random.below(7) {
            0 => input[at] = random.byte(),
            1 => input[at] ^= 1 << random.below(8),
            2 => input[at] = *random.pick(b"0123456789:ilde-\0\xff"),
            3 => drop(input.drain(at..end)),
            4 => {
                let piece = input[at..end].to_vec();
                input.splice(at..at, piece.repeat(1 + random.below(3)));
            }
            5 => input.insert(at, random.byte()),
            _ => input.truncate(at),
        }
    }
    input
}

fn check_reply(reply: &Reply) {
    let bounds = MIN_INTERVAL..=MAX_INTERVAL;
    assert!(bounds.contains(&reply.interval));
    if let Some(least) = reply.min_interval {
        assert!(bounds.contains(&least) && least <= reply.interval);
    }
    assert!(reply.peers.len() <= MAX_PEERS);
    assert!(reply.peers.iter().all(|peer| peer.address.port() != 0));
}

/// Runs one input through all that reads bytes from a tracker or a client.
/// Says whether anything accepted it.
fn check(input: &[u8]) -> bool {
    let mut accepted = false;
    if let Ok(reply) = http::read_announce(input) {
        check_reply(&reply);
        accepted = true;
    }
    if let Ok(swarms) = http::read_scrape(input) {
        assert!(swarms.len() <= MAX_SCRAPE_HASHES);
        accepted = true;
    }
    for family in [Family::V4, Family::V6] {
        if let Ok(response) = Response::read(input, 7, family) {
            assert_eq!(response.transaction_id(), 7);
            // What was kept can be written and read again.
            let again = Response::read(&response.to_bytes(), 7, family);
            assert_eq!(again.as_ref(), Ok(&response));
            if let Ok(reply) = response.into_reply() {
                check_reply(&reply);
            }
            accepted = true;
        }
    }
    if let Ok(request) = Request::read(input) {
        assert_eq!(Request::read(&request.to_bytes()), Ok(request));
        accepted = true;
    }
    accepted
}

#[test]
fn damaged_replies_and_packets_never_panic() {
    for sample in REPLIES.iter().chain(PACKETS) {
        assert!(check(sample) || sample.starts_with(b"d14:failure"));
    }
    let mut random = Random::new(0x7eac_4e12);
    let mut accepted = 0;
    for _ in 0..75_000 {
        for samples in [REPLIES, PACKETS] {
            let sample = *random.pick(samples);
            accepted += u32::from(check(&damaged(&mut random, sample)));
        }
    }
    // Damage that is always noticed, or never, would test little.
    assert!((15_000..135_000).contains(&accepted), "{accepted}");
}

#[test]
fn damaged_links_never_panic_and_never_show_their_path() {
    const LINKS: &[&[u8]] = &[
        b"http://me:pass@tracker.example:8080/s3cret/announce?key=s3cret#s3cret",
        b"udp://[2001:db8::1]:6969/s3cret?s3cret",
    ];
    let mut random = Random::new(0x11_4b5);
    for _ in 0..20_000 {
        let sample = *random.pick(LINKS);
        let link = String::from_utf8_lossy(&damaged(&mut random, sample)).into_owned();
        let name = TrackerName::of(&link).to_string();
        // Up to the slash after the host everything can be the host, if the
        // damage took that slash away.
        let host = link.split("://").nth(1).unwrap_or_default();
        let host = host.split(['/', '?', '#']).next().unwrap_or_default();
        assert!(
            !name.contains("s3cret") || host.contains("s3cret"),
            "{link}"
        );
        let _ = http::scrape_url(&link, &[InfoHash::new([0; 20])]);
    }
}
