//! The peer protocol against the layouts in its documents (BEP 3, 5, 6, 9
//! and 10), written out byte by byte, and two peers that swap a torrent in
//! memory.

mod common;

use allmedia_torrent::bencode::Item;
use allmedia_torrent::peer::{
    BLOCK_SIZE, Bitfield, Block, Connection, DecodeError, Decoder, Event, ExtendedHandshake,
    Extensions, Handshake, HandshakeReader, Message, MetadataMessage, Reserved, Violation,
};
use allmedia_torrent::{Info, InfoHash, PeerId};
use common::Random;

const BLOCK: Block = Block {
    index: 0x0102_0304,
    begin: 0x4000,
    length: 0x4000,
};

/// Every kind of message with the bytes its document gives it: a length of
/// four bytes, the id, and the fields as big-endian numbers.
const LAYOUTS: &[(Message<'_>, &[u8])] = &[
    // BEP 3.
    (Message::KeepAlive, b"\0\0\0\0"),
    (Message::Choke, b"\0\0\0\x01\x00"),
    (Message::Unchoke, b"\0\0\0\x01\x01"),
    (Message::Interested, b"\0\0\0\x01\x02"),
    (Message::NotInterested, b"\0\0\0\x01\x03"),
    (
        Message::Have(0x0102_0304),
        b"\0\0\0\x05\x04\x01\x02\x03\x04",
    ),
    (Message::Bitfield(&[0xf0, 0x80]), b"\0\0\0\x03\x05\xf0\x80"),
    (Message::Bitfield(&[]), b"\0\0\0\x01\x05"),
    (
        Message::Request(BLOCK),
        b"\0\0\0\x0d\x06\x01\x02\x03\x04\0\0\x40\0\0\0\x40\0",
    ),
    (
        Message::Piece {
            index: 0x0102_0304,
            begin: 0x4000,
            data: b"data",
        },
        b"\0\0\0\x0d\x07\x01\x02\x03\x04\0\0\x40\0data",
    ),
    (
        Message::Cancel(BLOCK),
        b"\0\0\0\x0d\x08\x01\x02\x03\x04\0\0\x40\0\0\0\x40\0",
    ),
    // BEP 5.
    (Message::Port(6881), b"\0\0\0\x03\x09\x1a\xe1"),
    // BEP 6.
    (
        Message::Suggest(0x0102_0304),
        b"\0\0\0\x05\x0d\x01\x02\x03\x04",
    ),
    (Message::HaveAll, b"\0\0\0\x01\x0e"),
    (Message::HaveNone, b"\0\0\0\x01\x0f"),
    (
        Message::Reject(BLOCK),
        b"\0\0\0\x0d\x10\x01\x02\x03\x04\0\0\x40\0\0\0\x40\0",
    ),
    (
        Message::AllowedFast(0x0102_0304),
        b"\0\0\0\x05\x11\x01\x02\x03\x04",
    ),
    // BEP 10.
    (
        Message::Extended {
            id: 3,
            payload: b"xy",
        },
        b"\0\0\0\x04\x14\x03xy",
    ),
    // One we have not heard of.
    (
        Message::Unknown {
            id: 0xc8,
            payload: b"xyz",
        },
        b"\0\0\0\x04\xc8xyz",
    ),
];

/// Cuts `stream` where `chunk` says and returns every message as it was
/// written out again and as it prints.
fn decode_all(
    stream: &[u8],
    mut chunk: impl FnMut() -> usize,
) -> Result<(Vec<u8>, Vec<String>), DecodeError> {
    let mut decoder = Decoder::new(Some(12));
    let mut bytes = Vec::new();
    let mut names = Vec::new();
    let mut rest = stream;
    while !rest.is_empty() {
        let (mut input, after) = rest.split_at(chunk().min(rest.len()));
        while let Some(message) = decoder.decode(&mut input)? {
            message.encode_into(&mut bytes);
            names.push(format!("{message:?}"));
        }
        assert!(input.is_empty(), "a chunk is used up before the next");
        rest = after;
    }
    Ok((bytes, names))
}

#[test]
fn every_message_has_the_layout_of_its_document() {
    for (message, bytes) in LAYOUTS {
        let mut out = Vec::new();
        message.encode_into(&mut out);
        assert_eq!(out, *bytes, "{message:?}");
        assert_eq!(message.encoded_len(), bytes.len());
        assert_eq!(message.id(), bytes.get(4).copied());

        // And back, whole and byte by byte.
        let mut decoder = Decoder::new(Some(12));
        let mut input = *bytes;
        assert_eq!(decoder.decode(&mut input), Ok(Some(*message)));
        assert!(input.is_empty());
        let (last, start) = bytes.split_last().unwrap();
        for byte in start {
            assert_eq!(decoder.decode(&mut &[*byte][..]), Ok(None));
        }
        assert_eq!(decoder.decode(&mut &[*last][..]), Ok(Some(*message)));
    }
}

#[test]
fn the_handshake_has_the_layout_of_its_document() {
    let handshake = Handshake {
        reserved: Reserved::NONE
            .with_extension_protocol()
            .with_fast()
            .with_dht(),
        info_hash: InfoHash::new(*b"\xaa\xbb\xcc\xdd\xee\xff\0\x11\x22\x33hhhhhhhhhh"),
        peer_id: PeerId::with_suffix(*b"abcdefghijkl"),
    };
    let bytes = b"\x13BitTorrent protocol\
        \0\0\0\0\0\x10\0\x05\
        \xaa\xbb\xcc\xdd\xee\xff\0\x11\x22\x33hhhhhhhhhh\
        -AM0100-abcdefghijkl";
    assert_eq!(bytes.len(), 68);
    assert_eq!(&handshake.to_bytes(), bytes);
    let read = HandshakeReader::new().read(&mut &bytes[..]);
    assert_eq!(read, Ok(Some(handshake)));
}

/// What one side of a short connection sends after the handshake, written
/// down by hand from the layouts: an extended handshake, a bitfield, the
/// port of its DHT node, an unchoke, two blocks, a message from the future, a
/// keep-alive, a have, a choke and a reject.
const EXCHANGE: &[u8] = b"\
    \0\0\0\x33\x14\0d1:md11:ut_metadatai3ee1:pi6881e1:v10:Client 1.2e\
    \0\0\0\x03\x05\xff\xe0\
    \0\0\0\x03\x09\x1a\xe1\
    \0\0\0\x01\x01\
    \0\0\0\x0e\x07\0\0\0\x02\0\0\0\0hello\
    \0\0\0\x0c\x07\0\0\0\x02\0\0\0\x05\0\0\0\
    \0\0\0\x06\x15ahead\
    \0\0\0\0\
    \0\0\0\x05\x04\0\0\0\x0b\
    \0\0\0\x01\0\
    \0\0\0\x0d\x10\0\0\0\x03\0\0\0\0\0\0\x40\0";

const EXCHANGE_READS: &[&str] = &[
    "Extended { id: 0, payload: 49 bytes }",
    "Bitfield(2 bytes)",
    "Port(6881)",
    "Unchoke",
    "Piece { index: 2, begin: 0, data: 5 bytes }",
    "Piece { index: 2, begin: 5, data: 3 bytes }",
    "Unknown { id: 21, payload: 5 bytes }",
    "KeepAlive",
    "Have(11)",
    "Choke",
    "Reject(Block { index: 3, begin: 0, length: 16384 })",
];

#[test]
fn an_exchange_reads_the_same_however_it_is_cut() {
    let check = |result: Result<(Vec<u8>, Vec<String>), DecodeError>| {
        let (bytes, names) = result.unwrap();
        assert_eq!(names, EXCHANGE_READS);
        assert_eq!(bytes, EXCHANGE);
    };
    check(decode_all(EXCHANGE, || EXCHANGE.len()));
    for size in 1..EXCHANGE.len() {
        check(decode_all(EXCHANGE, || size));
    }
    let mut random = Random::new(1);
    for _ in 0..2_000 {
        let most = 1 + random.below(60);
        check(decode_all(EXCHANGE, || 1 + random.below(most)));
    }
}

/// A message of any kind with any contents that fit a torrent of 12 pieces.
fn message<'a>(random: &mut Random, data: &'a [u8]) -> Message<'a> {
    let number = random.next() as u32;
    let block = Block {
        index: number,
        begin: random.next() as u32,
        length: random.next() as u32,
    };
    let some = |random: &mut Random, most: usize| &data[..random.below(most + 1)];
    match random.below(19) {
        0 => Message::KeepAlive,
        1 => Message::Choke,
        2 => Message::Unchoke,
        3 => Message::Interested,
        4 => Message::NotInterested,
        5 => Message::Have(number),
        6 => Message::Bitfield(some(random, 2)),
        7 => Message::Request(block),
        8 | 9 => Message::Piece {
            index: number,
            begin: block.begin,
            data: some(random, BLOCK_SIZE as usize),
        },
        10 => Message::Cancel(block),
        11 => Message::Port(number as u16),
        12 => Message::Suggest(number),
        13 => Message::HaveAll,
        14 => Message::HaveNone,
        15 => Message::Reject(block),
        16 => Message::AllowedFast(number),
        17 => Message::Extended {
            id: random.byte(),
            payload: some(random, 40_000),
        },
        _ => Message::Unknown {
            id: *random.pick(&[10, 11, 12, 18, 19, 21, 22, 23, 255]),
            payload: some(random, 40_000),
        },
    }
}

#[test]
fn what_is_encoded_decodes_to_the_same_messages() {
    let mut random = Random::new(2);
    let data: Vec<u8> = (0..40_000).map(|_| random.byte()).collect();
    for _ in 0..200 {
        let messages: Vec<_> = (0..20).map(|_| message(&mut random, &data)).collect();
        let mut stream = Vec::new();
        for message in &messages {
            message.encode_into(&mut stream);
        }
        let mut decoder = Decoder::new(Some(12));
        let mut expected = messages.iter();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let size = 1 + random.below(20_000);
            let (mut input, after) = rest.split_at(size.min(rest.len()));
            while let Some(message) = decoder.decode(&mut input).unwrap() {
                assert_eq!(Some(&message), expected.next());
            }
            rest = after;
        }
        assert_eq!(expected.next(), None);
    }
}

#[test]
fn four_gigabytes_are_refused_from_four_bytes() {
    let mut decoder = Decoder::new(Some(12));
    let mut input: &[u8] = &[0xff; 4];
    let error = decoder.decode(&mut input).unwrap_err();
    assert!(matches!(
        error,
        DecodeError::TooLong {
            id: None,
            length: u32::MAX,
            ..
        }
    ));
    assert_eq!(decoder.memory(), 0);
    // A block of 16 KiB and one byte is refused at the fifth.
    let mut decoder = Decoder::new(Some(12));
    assert_eq!(decoder.decode(&mut &b"\0\0\x40\x0a"[..]), Ok(None));
    assert!(decoder.decode(&mut &b"\x07"[..]).is_err());
}

#[test]
fn the_extended_handshake_of_the_document() {
    // As printed there, the length of the second name counts characters and
    // not bytes. That is not bencode, and is refused rather than misread.
    let payload = b"d1:md11:LT_metadatai1e6:\xc2\xb5T_PEXi2ee1:pi6881e1:v13:\xc2\xb5Torrent 1.2e";
    assert!(ExtendedHandshake::from_bytes(payload).is_err());

    let payload = b"d1:md11:LT_metadatai1e7:\xc2\xb5T_PEXi2ee1:pi6881e1:v13:\xc2\xb5Torrent 1.2e";
    let handshake = ExtendedHandshake {
        extensions: Extensions::from_iter([("LT_metadata", 1), ("\u{b5}T_PEX", 2)]),
        port: Some(6881),
        client: Some("\u{b5}Torrent 1.2".to_owned()),
        ..ExtendedHandshake::default()
    };
    assert_eq!(
        ExtendedHandshake::from_bytes(payload),
        Ok(handshake.clone())
    );
    assert_eq!(handshake.to_bytes(), payload);
}

/// One end of a connection in memory.
struct Peer {
    connection: Connection,
    decoder: Decoder,
    /// What it has written and the other side has not read.
    out: Vec<u8>,
}

impl Peer {
    fn new(ours: Reserved, theirs: Reserved, pieces: Option<u32>) -> Self {
        Self {
            connection: Connection::new(ours, theirs, pieces),
            decoder: Decoder::new(pieces),
            out: Vec::new(),
        }
    }

    fn send(&mut self, message: Message<'_>) {
        self.connection.send(&message).expect("it may be sent now");
        message.encode_into(&mut self.out);
    }
}

/// The number each side gives `ut_metadata`; different on purpose.
const SEED_METADATA: u8 = 3;
const LEECH_METADATA: u8 = 9;

fn extended_handshake(id: u8, metadata_size: Option<u32>) -> Vec<u8> {
    ExtendedHandshake {
        extensions: Extensions::from_iter([(MetadataMessage::NAME, id)]),
        metadata_size,
        ..ExtendedHandshake::default()
    }
    .to_bytes()
}

/// A seed and a peer that knows only the info-hash, connected by two
/// buffers that are cut at random: the info dictionary first, then every
/// block.
#[test]
fn two_peers_swap_a_torrent_from_its_hash_alone() {
    const PIECE: usize = 40_000;
    let mut random = Random::new(3);
    let content: Vec<u8> = (0..3 * PIECE + 1234).map(|_| random.byte()).collect();
    let hashes = content
        .chunks(PIECE)
        .flat_map(|piece| *InfoHash::of(piece).as_bytes());
    let info = Item::dict([
        ("length", Item::from(content.len() as i64)),
        ("name", Item::from("file")),
        ("piece length", Item::from(PIECE as i64)),
        ("pieces", Item::from(hashes.collect::<Vec<u8>>())),
        // Makes the dictionary span two pieces of metadata.
        ("padding", Item::from(vec![b'x'; 20_000])),
    ])
    .encode();
    let info_hash = InfoHash::of(&info);

    let both = Reserved::NONE.with_extension_protocol();
    for reserved in [both, both.with_fast()] {
        let mut seed = Peer::new(reserved, reserved, Some(4));
        let mut leech = Peer::new(reserved, reserved, None);
        let payload = &extended_handshake(SEED_METADATA, Some(info.len() as u32));
        seed.send(Message::Extended { id: 0, payload });
        if reserved.has_fast() {
            seed.send(Message::HaveAll);
        } else {
            seed.send(Message::Bitfield(Bitfield::all(4).as_bytes()));
        }
        let payload = &extended_handshake(LEECH_METADATA, None);
        leech.send(Message::Extended { id: 0, payload });

        let mut metadata = Vec::new();
        let mut got = vec![0; content.len()];
        let mut missing = content.len();
        while missing > 0 {
            assert!(!seed.out.is_empty() || !leech.out.is_empty(), "stuck");
            let written = std::mem::take(&mut leech.out);
            for mut input in written.chunks(1 + random.below(100)) {
                while let Some(message) = seed.decoder.decode(&mut input).unwrap() {
                    match seed.connection.receive(message).unwrap() {
                        Event::Extended {
                            id: SEED_METADATA,
                            payload,
                        } => {
                            let request = MetadataMessage::from_bytes(payload);
                            let Ok(Some(MetadataMessage::Request { piece })) = request else {
                                panic!("{request:?}");
                            };
                            let start = (piece * MetadataMessage::PIECE_SIZE) as usize;
                            let total = info.len() as u32;
                            let length = MetadataMessage::piece_len(total, piece).unwrap();
                            let answer = MetadataMessage::Data {
                                piece,
                                total_size: Some(total),
                                data: &info[start..start + length as usize],
                            };
                            let extensions = seed.connection.peer_extensions();
                            let id = extensions.id(MetadataMessage::NAME).unwrap();
                            assert_eq!(id, LEECH_METADATA);
                            let payload = &answer.to_bytes();
                            seed.send(Message::Extended { id, payload });
                        }
                        Event::Interested => seed.send(Message::Unchoke),
                        Event::Requested(block) => {
                            let start = block.index as usize * PIECE + block.begin as usize;
                            seed.send(Message::Piece {
                                index: block.index,
                                begin: block.begin,
                                data: &content[start..start + block.length as usize],
                            });
                        }
                        Event::ExtendedHandshake(_) => {}
                        other => panic!("{other:?}"),
                    }
                }
            }

            let written = std::mem::take(&mut seed.out);
            for mut input in written.chunks(1 + random.below(30_000)) {
                while let Some(message) = leech.decoder.decode(&mut input).unwrap() {
                    let event = leech.connection.receive(message).unwrap();
                    let mut metadata_wanted = None;
                    match event {
                        Event::Pieces => {}
                        Event::ExtendedHandshake(handshake) => {
                            assert_eq!(handshake.metadata_size, Some(info.len() as u32));
                            metadata_wanted = Some(0);
                        }
                        Event::Extended {
                            id: LEECH_METADATA,
                            payload,
                        } => {
                            let message = MetadataMessage::from_bytes(payload);
                            let Ok(Some(MetadataMessage::Data { piece, data, .. })) = message
                            else {
                                panic!("{message:?}");
                            };
                            metadata.extend_from_slice(data);
                            if metadata.len() < info.len() {
                                metadata_wanted = Some(piece + 1);
                            } else {
                                assert_eq!(InfoHash::of(&metadata), info_hash);
                                let info = Info::from_bytes(&metadata).unwrap();
                                let pieces = info.piece_count() as u32;
                                leech.decoder.set_pieces(pieces);
                                leech.connection.set_pieces(pieces).unwrap();
                                assert!(leech.connection.peer_pieces().unwrap().is_all());
                                leech.send(Message::Interested);
                            }
                        }
                        Event::Unchoked => {
                            for (index, piece) in content.chunks(PIECE).enumerate() {
                                for begin in (0..piece.len()).step_by(BLOCK_SIZE as usize) {
                                    let left = piece.len() - begin;
                                    leech.send(Message::Request(Block {
                                        index: index as u32,
                                        begin: begin as u32,
                                        length: left.min(BLOCK_SIZE as usize) as u32,
                                    }));
                                }
                            }
                        }
                        Event::Block { block, data } => {
                            let start = block.index as usize * PIECE + block.begin as usize;
                            got[start..start + data.len()].copy_from_slice(data);
                            missing -= data.len();
                        }
                        other => panic!("{other:?}"),
                    }
                    if let Some(piece) = metadata_wanted {
                        let extensions = leech.connection.peer_extensions();
                        let id = extensions.id(MetadataMessage::NAME).unwrap();
                        assert_eq!(id, SEED_METADATA);
                        let payload = &MetadataMessage::Request { piece }.to_bytes();
                        leech.send(Message::Extended { id, payload });
                    }
                }
            }
        }
        assert!(got == content);
        assert!(leech.connection.requested().is_empty());
        assert!(seed.connection.peer_requested().is_empty());
    }
}

#[test]
fn a_bitfield_that_is_wrong_has_an_error_of_its_own() {
    let refused = |stream: &[u8]| {
        let mut decoder = Decoder::new(Some(12));
        let mut connection = Connection::new(Reserved::NONE, Reserved::NONE, Some(12));
        let mut input = stream;
        loop {
            match decoder.decode(&mut input) {
                Ok(Some(message)) => {
                    if let Err(violation) = connection.receive(message) {
                        break violation.to_string();
                    }
                }
                Ok(None) => panic!("nothing was refused"),
                Err(error) => break error.to_string(),
            }
        }
    };
    let errors = [
        // A spare bit, too short, too long, second, after a "have".
        refused(b"\0\0\0\x03\x05\xff\xf1"),
        refused(b"\0\0\0\x02\x05\xff"),
        refused(b"\0\0\0\x04\x05\xff\xf0\0"),
        refused(b"\0\0\0\x03\x05\xff\xf0\0\0\0\x03\x05\xff\xf0"),
    ];
    assert_eq!(
        errors,
        [
            "a bitfield has a bit set after the last piece",
            "a bitfield is 1 bytes long, and the torrent's is 2",
            "a peer announced a message of kind 5 with 4 bytes, and it may have 3",
            "message 5 lists all pieces and may only come first",
        ]
    );
    let mut connection = Connection::new(Reserved::NONE, Reserved::NONE, Some(12));
    connection.receive(Message::Have(1)).unwrap();
    assert_eq!(
        connection.receive(Message::Bitfield(&[0, 0])),
        Err(Violation::NotFirst { id: 5 })
    );
}
