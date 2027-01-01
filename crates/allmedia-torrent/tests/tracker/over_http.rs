//! HTTP trackers.

use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::time::Duration;

use allmedia_torrent::tracker::{Error, Swarm};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};

use crate::servers::{HttpTracker, parameter, read_target};
use crate::{INFO_HASH, LIMIT, PEER_ID, UNFINISHED, announcer};

/// Undoes percent-encoding, and insists that all of it was needed.
fn unescaped(value: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut rest = value.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        if byte == b'%' {
            let digits = std::str::from_utf8(&after[..2]).unwrap();
            bytes.push(u8::from_str_radix(digits, 16).unwrap());
            rest = &after[2..];
        } else {
            assert!(byte.is_ascii_alphanumeric() || b"-._~".contains(&byte));
            bytes.push(byte);
            rest = after;
        }
    }
    bytes
}

#[tokio::test]
async fn the_tracker_sees_the_exact_bytes_of_hash_and_id() {
    let tracker = HttpTracker::saying(
        b"d8:completei1e8:intervali900e5:peers6:\xc0\0\x02\x01\x1a\xe1\
          6:peers618:\x20\x01\x0d\xb8\0\0\0\0\0\0\0\0\0\0\0\x01\0\x50e",
    )
    .await;
    let mut announcer = announcer(&[&[tracker.link("/x/announce?user=a%20b")]]);
    let announced = announcer.announce(UNFINISHED, LIMIT).await.unwrap();

    let asked = tracker.asked();
    let [target] = &asked[..] else {
        panic!("one request, not {asked:?}");
    };
    assert!(
        target.starts_with("/x/announce?user=a%20b&info_hash="),
        "{target}"
    );
    let info_hash = unescaped(parameter(target, "info_hash").unwrap());
    assert_eq!(info_hash, b"%&\x00\xff +#?=/abc\r\n\x7f\x80~yz");
    assert_eq!(info_hash, INFO_HASH.as_bytes());
    assert_eq!(
        unescaped(parameter(target, "peer_id").unwrap()),
        PEER_ID.as_bytes()
    );
    for (name, value) in [("port", "6881"), ("uploaded", "1"), ("downloaded", "2")] {
        assert_eq!(parameter(target, name), Some(value));
    }

    let peers = announced
        .reply
        .peers
        .iter()
        .map(|peer| peer.address.to_string());
    let peers: Vec<String> = peers.collect();
    assert_eq!(peers, ["192.0.2.1:6881", "[2001:db8::1]:80"]);
    assert_eq!(announced.reply.complete, Some(1));
}

#[tokio::test]
async fn a_scrape_asks_the_scrape_link_and_keeps_what_was_asked_for() {
    let mut body = b"d5:filesd20:".to_vec();
    body.extend_from_slice(INFO_HASH.as_bytes());
    body.extend_from_slice(b"d8:completei11e10:downloadedi13772e10:incompletei19ee");
    body.extend_from_slice(b"20:yyyyyyyyyyyyyyyyyyyyd8:completei1eeee");
    let tracker = HttpTracker::saying(body.leak()).await;
    let announcer = announcer(&[&[tracker.link("/other"), tracker.link("/announce?k=1")]]);
    let swarms = announcer.scrape(&[INFO_HASH], LIMIT).await.unwrap();
    let swarm = Swarm {
        complete: 11,
        incomplete: 19,
        downloaded: 13_772,
    };
    assert_eq!(swarms, [(INFO_HASH, swarm)]);
    assert!(tracker.asked()[0].starts_with("/scrape?k=1&info_hash=%25%26%00"));
    let error = announcer.scrape(&[], LIMIT).await;
    assert_eq!(error, Err(Error::HashCount(0)));
}

/// Starts a server that sends `head` and then `piece` up to `times` times,
/// but never ends the reply. The notice comes when nobody listens any more.
async fn endless(head: &'static [u8], piece: Vec<u8>, times: usize) -> (String, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = format!("http://{}/announce", listener.local_addr().unwrap());
    let gone = Arc::new(Notify::new());
    let notice = gone.clone();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_target(&mut socket).await;
        socket.write_all(head).await.unwrap();
        for _ in 0..times {
            if socket.write_all(&piece).await.is_err() {
                break;
            }
        }
        // Nothing more is asked, so this ends when the client hangs up.
        let _ = socket.read_u8().await;
        notice.notify_one();
    });
    (link, gone)
}

async fn assert_cut_off(head: &'static [u8], piece: Vec<u8>, times: usize) {
    let (link, gone) = endless(head, piece, times).await;
    let mut announcer = announcer(&[&[link]]);
    let Err(Error::AllFailed(errors)) = announcer.announce(UNFINISHED, LIMIT).await else {
        panic!("this is no reply");
    };
    assert_eq!(errors[0].1, Error::TooLarge(1024 * 1024));
    // The connection is given up, not read to its end somewhere else.
    timeout(LIMIT, gone.notified()).await.unwrap();
}

#[tokio::test]
async fn a_reply_that_never_ends_is_cut_off() {
    let mut chunk = Vec::new();
    write!(chunk, "10000\r\n").unwrap();
    chunk.extend_from_slice(&[b'l'; 0x1_0000]);
    chunk.extend_from_slice(b"\r\n");
    let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    assert_cut_off(head, chunk, usize::MAX).await;
}

#[tokio::test]
async fn a_small_reply_that_unpacks_to_a_huge_one_is_cut_off() {
    // Deflate with its fixed codes, by hand: a zero byte, then "the last
    // byte 258 times more" (13 bits) over and over. The bits go in from the
    // low end of each byte.
    let mut bits = String::from("110" /* last block, fixed codes */);
    bits.push_str("00110000");
    // Eight times makes whole bytes, so the piece can be repeated.
    let repeat = "1100010100000".repeat(8);
    // 3 + 8 bits so far: fill up to a byte with a part of the first repeat.
    let start: String = bits.chars().chain(repeat.chars().take(5)).collect();
    let piece: String = repeat[5..].chars().chain(repeat[..5].chars()).collect();
    let pack = |bits: &str| -> Vec<u8> {
        let bits = bits.as_bytes().chunks(8);
        bits.map(|byte| (0..8).fold(0, |sum, bit| sum | (byte[bit] - b'0') << bit))
            .collect()
    };
    let head = [
        &b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\n"[..],
        b"\x1f\x8b\x08\0\0\0\0\0\0\xff",
        &pack(&start),
    ]
    .concat();
    // 13 000 bytes that unpack to two million.
    assert_cut_off(head.leak(), pack(&piece), 1_000).await;
}

/// The clock stands still until the tracker has been asked: it never moves by
/// itself while a thread of the runtime is at work. Then nothing is left to
/// wait for but time, and it goes on to where the next timer ends.
#[tokio::test(start_paused = true)]
async fn a_tracker_that_says_nothing_is_left_in_time() {
    let limit = Duration::from_millis(200);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = format!("http://{}/announce", listener.local_addr().unwrap());
    let asked = spawn_blocking(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut lines = BufReader::new(socket.try_clone().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
        while !lines.next().unwrap().unwrap().is_empty() {}
        // The connection stays open.
        (first, socket)
    });

    let started = Instant::now();
    let mut announcer = announcer(&[&[silent]]);
    let (result, asked) = tokio::join!(announcer.announce(UNFINISHED, limit), asked);
    let took = started.elapsed();
    let (request, _open) = asked.unwrap();
    assert!(request.starts_with("GET /announce?"), "{request}");
    let Err(Error::AllFailed(errors)) = result else {
        panic!("nobody answered");
    };
    assert_eq!(errors[0].1, Error::TimedOut);
    // A timer ends on a whole millisecond.
    assert_eq!(took.as_millis(), limit.as_millis());
}
