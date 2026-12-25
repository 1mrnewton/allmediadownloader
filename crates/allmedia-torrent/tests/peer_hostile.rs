//! Damaged and malicious streams through everything that reads bytes from a
//! peer. Nothing may panic, and what a peer can make us hold on to must stay
//! within limits that do not depend on what it says.
//!
//! The inputs come from a generator with a fixed seed, so a failure can be
//! run again.

mod common;

use std::collections::BTreeMap;

use allmedia_torrent::bencode;
use allmedia_torrent::peer::{
    BLOCK_SIZE, Bitfield, Block, Connection, DecodeError, Decoder, Event, ExtendedHandshake,
    Extensions, Handshake, HandshakeReader, Message, MetadataMessage, Reserved, Violation,
};
use allmedia_torrent::{InfoHash, PeerId};
use common::Random;

const STREAMS: usize = 120_000;

/// Pieces of the torrent the streams are about.
const PIECES: u32 = 37;

/// The most a connection about so small a torrent may hold: 1024 requests
/// in each direction and as many late ones at 12 bytes, 4096 early haves and
/// a table of extensions, with room for vectors that grow by doubling.
const CONNECTION_LIMIT: usize = 128 * 1024;

/// Payloads an extension message might have, from good to absurd.
const PAYLOADS: &[&[u8]] = &[
    b"d1:md11:ut_metadatai3e6:ut_pexi1ee13:metadata_sizei31235e1:pi6881e4:reqqi250e1:v4:teste",
    b"d1:md11:ut_metadatai0eee",
    b"d6:yourip4:\x7f\0\0\x01e",
    b"d13:metadata_sizei-1e1:mi5e4:reqqi99999999999999999999999ee",
    b"de",
    b"d1:mllllllllllllllllllll",
    b"d99999999999999999999:",
    b"d8:msg_typei0e5:piecei0ee",
    b"d8:msg_typei1e5:piecei0e10:total_sizei5eehello",
    b"d8:msg_typei2e5:piecei4294967295ee",
    b"",
];

/// A block that is mostly within the torrent and mostly of a length that may
/// be asked for.
fn block(random: &mut Random) -> Block {
    let past_the_last = usize::from(random.one_in(50));
    let last_length = if random.one_in(30) { 0 } else { 5 };
    Block {
        index: random.below(PIECES as usize + past_the_last) as u32,
        begin: random.below(3) as u32 * BLOCK_SIZE,
        length: *random.pick(&[4, 4, 4, 16384, 131_072, last_length]),
    }
}

/// What a peer might send after its first message.
fn message(random: &mut Random, fast: bool) -> Message<'static> {
    let block = block(random);
    match random.below(if fast { 17 } else { 12 }) {
        0 => Message::KeepAlive,
        1 => Message::Choke,
        2 | 3 => Message::Unchoke,
        4 => Message::Interested,
        5 => Message::NotInterested,
        6 => Message::Have(block.index),
        7 | 8 => Message::Request(block),
        9 => Message::Cancel(block),
        10 => Message::Extended {
            id: random.below(3) as u8,
            payload: random.pick(PAYLOADS),
        },
        11 => match random.below(3) {
            0 => Message::Port(6881),
            1 => Message::Unknown {
                id: 21,
                payload: b"unheard of",
            },
            _ => Message::Piece {
                index: block.index,
                begin: block.begin,
                data: b"data",
            },
        },
        12 | 13 => Message::AllowedFast(block.index),
        14 => Message::Suggest(block.index),
        15 => Message::Reject(block),
        _ => Message::Request(block),
    }
}

/// A stream that is mostly in order: the peer's pieces, then anything.
fn stream(random: &mut Random, fast: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let bits: Vec<u8> = Bitfield::all(PIECES).as_bytes().to_vec();
    match random.below(4) {
        0 if fast => Message::HaveAll.encode_into(&mut out),
        1 if fast => Message::HaveNone.encode_into(&mut out),
        2 => {}
        _ => Message::Bitfield(&bits).encode_into(&mut out),
    }
    for _ in 0..random.below(30) {
        message(random, fast).encode_into(&mut out);
    }
    out
}

/// Damages `bytes` in up to three places. Often in the first bytes of a
/// message, since a random place is most likely in the middle of one.
fn damage(random: &mut Random, bytes: &mut Vec<u8>) {
    for _ in 0..random.below(4) {
        let at = random.below(bytes.len() + 1);
        match random.below(7) {
            0 => bytes.truncate(at),
            1 => bytes.insert(at, random.byte()),
            2 if at < bytes.len() => {
                bytes.remove(at);
            }
            3 if at < bytes.len() => bytes[at] = random.byte(),
            4 if at < bytes.len() => bytes[at] ^= 1 << random.below(8),
            5 => {
                let length = *random.pick(&[
                    0,
                    1,
                    2,
                    5,
                    13,
                    16393,
                    16394,
                    1 << 20,
                    (1 << 20) + 2,
                    (1 << 20) + 3,
                    i32::MAX as u32,
                    u32::MAX,
                ]);
                bytes.splice(at..at, length.to_be_bytes());
            }
            _ => {
                // Repeat a stretch of the input where it stands.
                let end = (at + random.below(40)).min(bytes.len());
                let stretch = bytes[at..end].to_vec();
                bytes.splice(at..at, stretch);
            }
        }
    }
}

/// Something we might send at this point; whether it may be sent is for the
/// connection to say.
fn answer(random: &mut Random, connection: &mut Connection) {
    let message = match random.below(8) {
        0 => Message::Unchoke,
        1 => Message::Choke,
        2 => Message::AllowedFast(random.below(PIECES as usize) as u32),
        3 => match connection.requested().first() {
            Some(open) => Message::Cancel(*open),
            None => Message::Interested,
        },
        4 => match connection.peer_requested().first() {
            Some(open) => Message::Reject(*open),
            None => Message::NotInterested,
        },
        _ => Message::Request(block(random)),
    };
    let before = format!("{connection:?}");
    if connection.send(&message).is_err() {
        assert_eq!(
            format!("{connection:?}"),
            before,
            "a refusal changes nothing"
        );
    }
}

/// How a stream ended, for the tally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    Whole,
    TooLong,
    WrongLength,
    NotFirst,
    Bitfield,
    PieceIndex,
    RequestLength,
    NotRequested,
    NotAgreed,
    Extension,
    Pieces,
}

fn end_of(violation: Violation) -> End {
    assert!(!violation.to_string().is_empty());
    match violation {
        Violation::NotFirst { .. } => End::NotFirst,
        Violation::Bitfield(_) => End::Bitfield,
        Violation::PieceIndex { .. } => End::PieceIndex,
        Violation::RequestLength(_) => End::RequestLength,
        Violation::NotRequested(_) => End::NotRequested,
        Violation::NotAgreed { .. } => End::NotAgreed,
        Violation::Extension(_) => End::Extension,
        other => panic!("a peer cannot cause {other:?} in so short a stream"),
    }
}

/// Runs one stream through a decoder and a connection. Returns how it ended
/// and how many messages came out of it.
fn run(random: &mut Random, bytes: &[u8], reserved: Reserved, known: bool) -> (End, usize) {
    let pieces = known.then_some(PIECES);
    let mut decoder = Decoder::new(pieces);
    let mut connection = Connection::new(reserved, reserved, pieces);
    let learn_at = random.below(20);
    let mut messages = 0;
    let mut fed = 0;
    let mut rest = bytes;
    let most = *random.pick(&[1, 7, 60, 4000]);
    while !rest.is_empty() {
        let (mut input, after) = rest.split_at((1 + random.below(most)).min(rest.len()));
        fed += input.len();
        loop {
            // The decoder holds what has arrived, whatever was announced.
            assert!(
                decoder.memory() <= 2 * fed + 16,
                "{} of {fed}",
                decoder.memory()
            );
            let message = match decoder.decode(&mut input) {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(error) => {
                    assert_eq!(decoder.decode(&mut &b"\0\0\0\0"[..]), Err(error));
                    assert_eq!(decoder.memory(), 0);
                    assert!(!error.to_string().is_empty());
                    let end = match error {
                        DecodeError::TooLong { .. } => End::TooLong,
                        _ => End::WrongLength,
                    };
                    return (end, messages);
                }
            };
            messages += 1;
            if let Message::Extended { payload, .. } = message {
                let _ = MetadataMessage::from_bytes(payload);
            }
            let open = connection.requested().len();
            match connection.receive(message) {
                Ok(Event::Block { block, data }) => {
                    assert_eq!(block.length as usize, data.len());
                    assert!(connection.requested().len() <= open);
                }
                Ok(Event::Choked { dropped }) => {
                    let kept = if reserved.has_fast() { open } else { 0 };
                    assert_eq!(connection.requested().len(), kept);
                    assert_eq!(dropped.len(), open - kept);
                }
                Ok(_) => {}
                Err(violation) => return (end_of(violation), messages),
            }
            assert!(connection.memory() <= CONNECTION_LIMIT);
            assert!(connection.peer_requested().len() <= Connection::MAX_PEER_REQUESTS);
            if let Some(pieces) = connection.peer_pieces() {
                assert_eq!(pieces.pieces(), PIECES);
                assert_eq!(pieces.iter().count(), pieces.count() as usize);
            }
            if !known && messages == learn_at {
                if let Err(violation) = connection.set_pieces(PIECES) {
                    end_of(violation);
                    return (End::Pieces, messages);
                }
                decoder.set_pieces(PIECES);
            }
            if random.one_in(3) {
                answer(random, &mut connection);
            }
        }
        rest = after;
    }
    (End::Whole, messages)
}

#[test]
fn damaged_streams_never_panic_and_never_grow() {
    let mut random = Random::new(0xbee);
    let mut ends = BTreeMap::new();
    let mut messages = 0;
    for _ in 0..STREAMS {
        let extended = Reserved::NONE.with_extension_protocol();
        let fast = random.one_in(2);
        let reserved = if fast { extended.with_fast() } else { extended };
        // Now and then a stream of the other kind.
        let speaks_fast = fast ^ random.one_in(20);
        let mut bytes = stream(&mut random, speaks_fast);
        damage(&mut random, &mut bytes);
        let known = !random.one_in(4);
        let (end, count) = run(&mut random, &bytes, reserved, known);
        *ends.entry(end).or_insert(0) += 1;
        messages += count;
    }
    // The streams are worth something only if they get past the first bytes
    // and end in every way there is.
    assert!(messages > 4 * STREAMS, "{messages}");
    assert_eq!(ends.len(), 11, "{ends:?}");
    assert!(ends.values().all(|count| *count > 50), "{ends:?}");
}

#[test]
fn noise_never_panics() {
    let mut random = Random::new(0xcafe);
    for _ in 0..20_000 {
        let mut bytes: Vec<u8> = (0..random.below(200)).map(|_| random.byte()).collect();
        // Small lengths, or nothing would get past the first four bytes.
        for at in (0..bytes.len()).step_by(1 + random.below(20)) {
            bytes[at] = 0;
        }
        let reserved = Reserved::new([random.byte(); 8]);
        let known = random.one_in(2);
        run(&mut random, &bytes, reserved, known);
    }
}

/// A peer that never breaks a rule and never stops, for tens of megabytes.
#[test]
fn a_connection_that_goes_on_for_ever_does_not_grow() {
    let mut random = Random::new(7);
    let data = vec![1; BLOCK_SIZE as usize];
    let table: Vec<(String, u8)> = (0..200).map(|n| (format!("x{n}"), 1)).collect();
    let table = table.iter().map(|(name, id)| (name.as_str(), *id));
    let table = ExtendedHandshake {
        extensions: Extensions::from_iter(table),
        ..ExtendedHandshake::default()
    }
    .to_bytes();
    for fast in [false, true] {
        let mut reserved = Reserved::NONE.with_extension_protocol();
        if fast {
            reserved = reserved.with_fast();
        }
        let mut decoder = Decoder::new(None);
        let mut connection = Connection::new(reserved, reserved, None);
        connection.send(&Message::Unchoke).unwrap();
        let mut out = Vec::new();
        for round in 0..1_500u32 {
            out.clear();
            Message::Unchoke.encode_into(&mut out);
            let asked = Block {
                index: round,
                begin: 0,
                length: BLOCK_SIZE,
            };
            if round > 0 {
                Message::Piece {
                    index: round - 1,
                    begin: 0,
                    data: &data,
                }
                .encode_into(&mut out);
            }
            for _ in 0..3 {
                Message::Have(random.below(1 << 21) as u32).encode_into(&mut out);
                Message::Request(asked).encode_into(&mut out);
                Message::Cancel(asked).encode_into(&mut out);
            }
            if fast {
                Message::AllowedFast(round).encode_into(&mut out);
            }
            Message::Extended {
                id: 0,
                payload: &table,
            }
            .encode_into(&mut out);
            Message::Unknown {
                id: 99,
                payload: &data,
            }
            .encode_into(&mut out);
            for mut input in out.chunks(1 + random.below(9_000)) {
                while let Some(message) = decoder.decode(&mut input).unwrap() {
                    connection.receive(message).unwrap();
                }
                assert!(decoder.memory() <= 2 * (BLOCK_SIZE as usize + 13));
            }
            for open in connection.peer_requested().to_vec() {
                connection.send(&Message::Reject(open)).unwrap();
            }
            connection.send(&Message::Request(asked)).unwrap();
            assert!(
                connection.memory() <= CONNECTION_LIMIT,
                "{}",
                connection.memory()
            );
        }
    }
}

#[test]
fn damaged_extension_payloads_never_panic() {
    let mut random = Random::new(0xd1c7);
    let mut read = 0;
    for _ in 0..60_000 {
        let mut payload = random.pick(PAYLOADS).to_vec();
        damage(&mut random, &mut payload);
        let handshake = ExtendedHandshake::from_bytes(&payload);
        // Whatever is a dictionary to the strict decoder is one here.
        if bencode::decode_prefix(&payload).is_ok_and(|(value, _)| value.as_dict().is_some()) {
            assert!(handshake.is_ok(), "{}", payload.escape_ascii());
        }
        if let Ok(handshake) = handshake {
            read += 1;
            assert!(handshake.port != Some(0));
            assert!(handshake.request_queue != Some(0) && handshake.metadata_size != Some(0));
            // What was kept can be sent on and says the same.
            let again = ExtendedHandshake::from_bytes(&handshake.to_bytes());
            assert_eq!(again, Ok(handshake));
        }
        if let Ok(Some(message)) = MetadataMessage::from_bytes(&payload) {
            let bytes = message.to_bytes();
            assert_eq!(MetadataMessage::from_bytes(&bytes), Ok(Some(message)));
        }
    }
    // Four of the eleven payloads are no dictionary even before the damage.
    assert!(read > 10_000, "{read}");
}

#[test]
fn damaged_handshakes_never_panic() {
    let mut random = Random::new(0x13);
    let handshake = Handshake {
        reserved: Reserved::NONE.with_fast(),
        info_hash: InfoHash::new([7; 20]),
        peer_id: PeerId::with_suffix(*b"abcdefghijkl"),
    };
    for _ in 0..20_000 {
        let mut bytes = handshake.to_bytes().to_vec();
        damage(&mut random, &mut bytes);
        let mut reader = HandshakeReader::new();
        let mut result = Ok(None);
        let mut taken = 0;
        for mut input in bytes.chunks(1 + random.below(80)) {
            let before = input.len();
            result = reader.read(&mut input);
            taken += before - input.len();
            if result.is_err() {
                break;
            }
        }
        assert!(taken <= Handshake::LEN);
        if let Ok(read) = result {
            assert_eq!(read.is_some(), bytes.len() >= Handshake::LEN);
            if let Some(read) = read {
                assert_eq!(read.to_bytes(), bytes[..Handshake::LEN]);
            }
        }
    }
}
