//! Streams under ordinary AES-128 encryption, fetched and decrypted: the
//! keys, the padding, the faults, and a fetch that is dropped half-way.
//!
//! The streams are encrypted here, by a small encrypter that is checked
//! against the published vectors.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use allmedia_net::{Net, NetConfig, ProxyFailure, RetryPolicy};
use allmedia_stream::{
    BoxFuture, Cancel, Connections, Decryptor, EncryptedPiece, FetchOptions, Fetched, Held,
    PieceError, PieceId, ProgressFn, StreamError, StreamRequest, Url,
    aes::{Aes128, Aes128Error},
    fetch, holds, kept,
};
use tokio::sync::{Notify, watch};

use support::{Reply, Request, Server, bytes, mp4_box, playlist, segment_index, ts_segment};

const KEY: [u8; 16] = *b"made-up-key-0001";
const OTHER_KEY: [u8; 16] = *b"made-up-key-0002";
const IV: [u8; 16] = [
    0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
];
/// [`IV`] as a key tag writes it.
const IV_TEXT: &str = "0x00112233445566778899AABBCCDDEEFF";

/// The encrypting side: AES-128 (FIPS 197) in CBC mode, written for these
/// tests and nothing else.
mod encrypter {
    /// Multiplies by x in the field AES works in.
    fn double(byte: u8) -> u8 {
        (byte << 1) ^ if byte & 0x80 == 0 { 0 } else { 0x1B }
    }

    /// The substitution table, worked out as the standard defines it.
    fn sbox() -> [u8; 256] {
        let mut table = [0u8; 256];
        table[0] = 0x63;
        // `p` runs through every non-zero byte as a power of 3, and `q`
        // through their inverses.
        let (mut p, mut q) = (1u8, 1u8);
        loop {
            p ^= double(p);
            q ^= q << 1;
            q ^= q << 2;
            q ^= q << 4;
            if q & 0x80 != 0 {
                q ^= 0x09;
            }
            table[usize::from(p)] = 0x63
                ^ q
                ^ q.rotate_left(1)
                ^ q.rotate_left(2)
                ^ q.rotate_left(3)
                ^ q.rotate_left(4);
            if p == 1 {
                return table;
            }
        }
    }

    fn round_keys(key: [u8; 16], sbox: &[u8; 256]) -> [[u8; 16]; 11] {
        let mut keys = [key; 11];
        let mut constant = 1u8;
        for round in 1..11 {
            let before = keys[round - 1];
            let mut word = [before[13], before[14], before[15], before[12]];
            word.iter_mut()
                .for_each(|byte| *byte = sbox[usize::from(*byte)]);
            word[0] ^= constant;
            constant = double(constant);
            for index in 0..16 {
                word[index % 4] ^= before[index];
                keys[round][index] = word[index % 4];
            }
        }
        keys
    }

    fn encrypt_block(block: &mut [u8; 16], keys: &[[u8; 16]; 11], sbox: &[u8; 256]) {
        let add = |block: &mut [u8; 16], key: &[u8; 16]| {
            block
                .iter_mut()
                .zip(key)
                .for_each(|(byte, key)| *byte ^= key);
        };
        add(block, &keys[0]);
        for (round, key) in keys.iter().enumerate().skip(1) {
            let old = *block;
            for index in 0..16 {
                // Row r of the block moves r columns to the left.
                block[index] = sbox[usize::from(old[(index + 4 * (index % 4)) % 16])];
            }
            if round < 10 {
                for column in block.as_chunks_mut::<4>().0 {
                    let [a, b, c, d] = *column;
                    let all = a ^ b ^ c ^ d;
                    *column = [
                        a ^ all ^ double(a ^ b),
                        b ^ all ^ double(b ^ c),
                        c ^ all ^ double(c ^ d),
                        d ^ all ^ double(d ^ a),
                    ];
                }
            }
            add(block, key);
        }
    }

    /// Encrypts whole blocks, without adding padding.
    pub(crate) fn encrypt_blocks(plain: &[u8], key: [u8; 16], iv: [u8; 16]) -> Vec<u8> {
        let sbox = sbox();
        let keys = round_keys(key, &sbox);
        let (blocks, rest) = plain.as_chunks::<16>();
        assert!(rest.is_empty(), "not whole blocks");
        let mut before = iv;
        let mut encrypted = Vec::with_capacity(plain.len());
        for block in blocks {
            let mut mixed = *block;
            mixed
                .iter_mut()
                .zip(before)
                .for_each(|(byte, b)| *byte ^= b);
            encrypt_block(&mut mixed, &keys, &sbox);
            encrypted.extend_from_slice(&mixed);
            before = mixed;
        }
        encrypted
    }

    /// Encrypts with the padding HLS asks for.
    pub(crate) fn encrypt(plain: &[u8], key: [u8; 16], iv: [u8; 16]) -> Vec<u8> {
        let padding = 16 - plain.len() % 16;
        let mut padded = plain.to_vec();
        padded.resize(plain.len() + padding, padding as u8);
        encrypt_blocks(&padded, key, iv)
    }
}
use encrypter::{encrypt, encrypt_blocks};

/// The IV of a segment whose key tag has none.
fn iv_of(sequence: u64) -> [u8; 16] {
    u128::from(sequence).to_be_bytes()
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .chars()
        .filter_map(|digit| digit.to_digit(16))
        .map(|digit| digit as u8)
        .collect();
    digits
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair[1])
        .collect()
}

#[test]
fn the_encrypter_of_these_tests_gives_the_published_vectors() {
    // NIST SP 800-38A, F.2.1: CBC-AES128.Encrypt.
    let key = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
    let iv = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
    let plain = hex(
        "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
        30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710",
    );
    let encrypted = hex(
        "7649abac8119b246cee98e9b12e9197d 5086cb9b507219ee95db113a917678b2
        73bed6b8e3c1743b7116e69e22229516 3ff1caa1681fac09120eca307586e1a7",
    );
    assert_eq!(encrypt_blocks(&plain, key, iv), encrypted);
}

/// A stream as a server holds it: files by path.
type Files = Vec<(String, Vec<u8>)>;

/// A server for `files`: `.m3u8` as playlists, the rest as it is.
async fn serve(files: Files) -> Server {
    Server::start(move |request| answer(&files, request)).await
}

fn answer(files: &Files, request: &Request) -> Reply {
    match files.iter().find(|(path, _)| path == request.path()) {
        Some((path, text)) if path.ends_with(".m3u8") => {
            playlist(std::str::from_utf8(text).unwrap())
        }
        Some((_, body)) => Reply::ok(body.clone()),
        None => Reply::status(404),
    }
}

/// `count` segments of different sizes, none of them alike.
fn segments(count: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|index| ts_segment(index, 3 + index % 7))
        .collect()
}

/// The start of a media playlist, then `keys_and_segments`, then its end.
fn media(first_sequence: u64, keys_and_segments: &str) -> Vec<u8> {
    format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-MEDIA-SEQUENCE:{first_sequence}\n{keys_and_segments}#EXT-X-ENDLIST\n"
    )
    .into_bytes()
}

/// The playlist lines of the segments in `range`.
fn lines(range: std::ops::Range<usize>) -> String {
    range
        .map(|index| format!("#EXTINF:4.0,\nseg-{index}.ts\n"))
        .collect()
}

/// A stream at `/v/` under one key, with `iv` in the key tag or without one.
fn one_key(plain: &[Vec<u8>], first_sequence: u64, iv: Option<[u8; 16]>, key_link: &str) -> Files {
    let attribute = if iv.is_some() {
        format!(",IV={IV_TEXT}")
    } else {
        String::new()
    };
    let text = format!(
        "#EXT-X-KEY:METHOD=AES-128,URI=\"{key_link}\"{attribute}\n{}",
        lines(0..plain.len())
    );
    let mut files = vec![
        ("/v/index.m3u8".to_owned(), media(first_sequence, &text)),
        ("/v/key.bin".to_owned(), KEY.to_vec()),
    ];
    for (index, segment) in plain.iter().enumerate() {
        let iv = iv.unwrap_or_else(|| iv_of(first_sequence + index as u64));
        files.push((format!("/v/seg-{index}.ts"), encrypt(segment, KEY, iv)));
    }
    files
}

fn options(aes: Aes128) -> FetchOptions {
    FetchOptions {
        decryptor: Some(Arc::new(aes)),
        retry_delay: Duration::from_millis(1),
        ..FetchOptions::default()
    }
}

/// Fetches `/v/index.m3u8` of `server` into `folder` with a new decryptor.
async fn fetch_v(server: &Server, folder: &Path) -> Result<Fetched, StreamError> {
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let aes = Aes128::new(support::net(), &request).unwrap();
    fetch(&support::net(), &request, folder, &options(aes)).await
}

fn assert_plain(fetched: &Fetched, plain: &[Vec<u8>]) {
    assert_eq!(fetched.segments.len(), plain.len());
    for (index, path) in fetched.segments.iter().enumerate() {
        assert!(
            std::fs::read(path).unwrap() == plain[index],
            "segment {index} is not the original"
        );
    }
}

/// The names in `folder`, sorted.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// No temporary file of any kind is left.
fn assert_no_temporary_files(folder: &Path) {
    let left: Vec<String> = names(folder)
        .into_iter()
        .filter(|name| name.contains(".part"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_with_an_iv_in_its_key_tag_comes_out_plain() {
    let plain = segments(24);
    let server = serve(one_key(&plain, 0, Some(IV), "key.bin")).await;
    let folder = support::folder("aes-explicit");
    let fetched = fetch_v(&server, &folder).await.unwrap();
    assert_plain(&fetched, &plain);
    assert_eq!(server.hits("/v/key.bin"), 1);
    assert_no_temporary_files(&folder);
    let total: usize = plain.iter().map(Vec::len).sum();
    assert_eq!(fetched.bytes, total as u64);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_without_an_iv_uses_the_sequence_numbers() {
    let plain = segments(24);
    let server = serve(one_key(&plain, 7001, None, "key.bin")).await;
    let folder = support::folder("aes-sequence");
    let fetched = fetch_v(&server, &folder).await.unwrap();
    assert_plain(&fetched, &plain);
    assert_eq!(server.hits("/v/key.bin"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The pieces are plain on disk and encrypted at the server.
#[tokio::test]
async fn pieces_on_disk_are_compared_with_what_the_server_has_encrypted() {
    // Longer than what is compared of one, and ending with a whole block or
    // within one.
    let long = |seed| vec![ts_segment(seed, 400), ts_segment(seed + 1, 401)];
    let other = [long(1).remove(0), long(8).remove(1)];
    // Each block is encrypted with the one before it. The first of a short
    // segment has the IV for that, which goes by the sequence number.
    let short = segments(2);
    for (name, plain, other) in [
        ("aes-holds-long", &long(1), &other[..]),
        (
            "aes-holds-short",
            &short,
            &[short[1].clone(), short[0].clone()],
        ),
    ] {
        for has_ranges in [true, false] {
            let files = [one_key(plain, 7, None, "key.bin"), {
                let files = one_key(other, 7, None, "key.bin").into_iter();
                let below = |(path, file): (String, _)| (path.replace("/v/", "/other/"), file);
                files.map(below).collect()
            }]
            .concat();
            let server = Server::start(move |request| {
                let reply = answer(&files, request);
                match has_ranges && request.range().is_some() {
                    true => Reply::file(request, &reply.body),
                    false => reply,
                }
            })
            .await;
            let folder = support::folder(name);
            let request = |place: &str| {
                let link = server.url(&format!("/{place}/index.m3u8"));
                StreamRequest::new(link).identity("job 1")
            };
            let aes = Aes128::new(support::net(), &request("v")).unwrap();
            let options = options(aes);
            fetch(&support::net(), &request("v"), &folder, &options)
                .await
                .unwrap();
            for (place, held) in [("v", Held::Same { pieces: 2 }), ("other", Held::Another)] {
                let found = holds(&support::net(), &request(place), &folder, &options).await;
                assert_eq!(found.unwrap(), held, "{name}, {has_ranges}");
            }
            std::fs::remove_dir_all(&folder).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_changes_its_key_uses_each_for_its_own_segments() {
    let plain = segments(20);
    let text = format!(
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key-a.bin\"\n{}\
         #EXT-X-KEY:METHOD=AES-128,URI=\"key-b.bin?v=2\",IV={IV_TEXT}\n{}\
         #EXT-X-KEY:METHOD=NONE\n{}",
        lines(0..9),
        lines(9..17),
        lines(17..20),
    );
    let mut files = vec![
        ("/v/index.m3u8".to_owned(), media(40, &text)),
        ("/v/key-a.bin".to_owned(), KEY.to_vec()),
        ("/v/key-b.bin".to_owned(), OTHER_KEY.to_vec()),
    ];
    for (index, segment) in plain.iter().enumerate() {
        let served = match index {
            0..9 => encrypt(segment, KEY, iv_of(40 + index as u64)),
            9..17 => encrypt(segment, OTHER_KEY, IV),
            _ => segment.clone(),
        };
        files.push((format!("/v/seg-{index}.ts"), served));
    }
    let server = serve(files).await;
    let folder = support::folder("aes-rotation");
    let fetched = fetch_v(&server, &folder).await.unwrap();
    assert_plain(&fetched, &plain);
    assert_eq!(server.hits("/v/key-a.bin"), 1);
    assert_eq!(server.hits("/v/key-b.bin?v=2"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_encrypted_initialization_section_comes_out_plain() {
    let init = mp4_box(b"ftyp", 1, 700);
    let fragments = [mp4_box(b"moof", 2, 5000), mp4_box(b"styp", 3, 4096)];
    let text = format!(
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV={IV_TEXT}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXTINF:4.0,\nfrag-0.m4s\n#EXTINF:4.0,\nfrag-1.m4s\n"
    );
    let server = serve(vec![
        ("/v/index.m3u8".to_owned(), media(0, &text)),
        ("/v/key.bin".to_owned(), KEY.to_vec()),
        ("/v/init.mp4".to_owned(), encrypt(&init, KEY, IV)),
        ("/v/frag-0.m4s".to_owned(), encrypt(&fragments[0], KEY, IV)),
        ("/v/frag-1.m4s".to_owned(), encrypt(&fragments[1], KEY, IV)),
    ])
    .await;
    let folder = support::folder("aes-init");
    let fetched = fetch_v(&server, &folder).await.unwrap();
    assert_eq!(std::fs::read(fetched.init.as_ref().unwrap()).unwrap(), init);
    assert_plain(&fetched, &fragments);
    assert_eq!(
        fetched.container,
        allmedia_stream::Container::FragmentedMp4,
        "read from the plain bytes"
    );
    assert_eq!(server.hits("/v/key.bin"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Passes every piece on to an [`Aes128`] and notes which they were.
#[derive(Debug)]
struct Noting {
    inner: Aes128,
    pieces: Mutex<Vec<PieceId>>,
    /// Woken when a piece is handed over.
    started: Notify,
}

impl Noting {
    fn new(inner: Aes128) -> Arc<Self> {
        Arc::new(Self {
            inner,
            pieces: Mutex::default(),
            started: Notify::new(),
        })
    }
}

impl Decryptor for Noting {
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        self.pieces.lock().unwrap().push(piece.piece);
        self.started.notify_one();
        self.inner.decrypt(piece)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_fetch_carries_on_without_decrypting_finished_pieces_again() {
    // The playlist is signed anew each time: the second one has another key
    // link and the same segment links.
    let plain = segments(30);
    let first = one_key(&plain, 0, None, "key.bin?token=first");
    let second = one_key(&plain, 0, None, "key.bin?token=second");
    let playlists = AtomicUsize::new(0);
    let server = Server::start(move |request| {
        let segment = segment_index(&request.target).is_some();
        match request.target.as_str() {
            "/v/index.m3u8" => {
                let files = if playlists.fetch_add(1, Ordering::SeqCst) == 0 {
                    &first
                } else {
                    &second
                };
                answer(files, request)
            }
            _ if segment => answer(&first, request).delay(Duration::from_millis(10)),
            _ => answer(&first, request),
        }
    })
    .await;
    let folder = support::folder("aes-resume");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));

    let cancel = Cancel::new();
    let aes = Aes128::new(support::net(), &request).unwrap();
    let stopped = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new(move |progress| {
            if progress.pieces_done >= 12 {
                cancel.cancel();
            }
        })),
        ..options(aes)
    };
    let result = fetch(&support::net(), &request, &folder, &stopped).await;
    assert!(matches!(result, Err(StreamError::Cancelled)), "{result:?}");
    let there = |end: &str| -> Vec<usize> {
        let path = |index: &usize| folder.join(format!("seg-{index:06}.ts{end}"));
        (0..30).filter(|index| path(index).exists()).collect()
    };
    let finished = there("");
    // All there, and stopped before they were decrypted.
    let encrypted = there(".part");
    assert!(finished.len() >= 12 && finished.len() < 30, "{finished:?}");

    server.forget();
    let noting = Noting::new(Aes128::new(support::net(), &request).unwrap());
    let carried_on = FetchOptions {
        decryptor: Some(Arc::clone(&noting) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };
    let fetched = fetch(&support::net(), &request, &folder, &carried_on)
        .await
        .unwrap();
    assert_plain(&fetched, &plain);

    assert_no_temporary_files(&folder);

    // Asked for and decrypted: the missing ones, each once, and no other.
    let unfinished: Vec<usize> = (0..30).filter(|index| !finished.contains(index)).collect();
    let missing: Vec<usize> = (unfinished.iter().copied())
        .filter(|index| !encrypted.contains(index))
        .collect();
    let mut asked: Vec<usize> = server
        .targets()
        .iter()
        .filter_map(|target| segment_index(target))
        .collect();
    asked.sort_unstable();
    assert_eq!(asked, missing);
    let mut decrypted: Vec<usize> = noting
        .pieces
        .lock()
        .unwrap()
        .iter()
        .map(|piece| match piece {
            PieceId::Segment(index) => *index,
            PieceId::Init => unreachable!("the stream has none"),
        })
        .collect();
    decrypted.sort_unstable();
    assert_eq!(decrypted, unfinished);
    assert_eq!(server.hits("/v/key.bin?token=first"), 0);
    assert_eq!(server.hits("/v/key.bin?token=second"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Everything a log could show of an error: every message in its chain, and
/// its `Debug` form.
fn printed(error: &StreamError) -> String {
    let mut text = format!("{error:?}");
    let mut next: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(error) = next {
        text.push('\n');
        text.push_str(&error.to_string());
        next = error.source();
    }
    text
}

/// Fails if `text` shows the query of a link or bytes of `key` in any
/// common form.
fn assert_no_secrets(text: &str, key: &[u8]) {
    let start = &key[..key.len().min(8)];
    let list = format!("{start:?}");
    let hex: String = start.iter().map(|byte| format!("{byte:02x}")).collect();
    for secret in [
        "SECRET",
        "token",
        std::str::from_utf8(start).unwrap(),
        list.trim_matches(['[', ']']),
        &hex,
    ] {
        assert!(!text.contains(secret), "{secret:?} is in {text}");
    }
}

/// The error of a decryptor inside the error of a fetch.
fn aes_error(error: &StreamError) -> &Aes128Error {
    match error {
        StreamError::Piece {
            cause: PieceError::Decrypt(cause),
            ..
        } => cause.downcast_ref().unwrap(),
        other => panic!("expected a decryption error, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_fault_of_a_key_has_its_own_sentence_and_shows_no_secret() {
    let page = "<!DOCTYPE html>\n<title>Please log in</title>".repeat(200);
    let long = [&KEY[..], &bytes(1, 5000)].concat();
    let cases: Vec<(&str, &str, Reply, &str)> = vec![
        (
            "short",
            "key.bin?token=SECRET",
            Reply::ok(&KEY[..15]),
            "the key has 15 bytes instead of 16",
        ),
        (
            "long",
            "key.bin?token=SECRET",
            Reply::ok(long.clone()),
            "the key has 5016 bytes instead of 16",
        ),
        (
            "long-unsaid",
            "key.bin?token=SECRET",
            Reply::ok(long).length(support::Length::Unsaid),
            "the key has more than 1024 bytes instead of 16",
        ),
        (
            "nothing",
            "key.bin?token=SECRET",
            Reply::status(204),
            "the key has 0 bytes instead of 16",
        ),
        (
            "page",
            "key.bin?token=SECRET",
            Reply::ok(page),
            "the server sent a web page instead of the key",
        ),
        (
            "page-by-its-type",
            "key.bin?token=SECRET",
            Reply::ok("Please log in.").header("Content-Type", "text/html; charset=utf-8"),
            "the server sent a web page instead of the key",
        ),
        (
            "refused",
            "key.bin?token=SECRET",
            Reply::status(403),
            "the server refused the key (status 403)",
        ),
        (
            "log-in",
            "key.bin?token=SECRET",
            Reply::status(401),
            "the server refused the key (status 401)",
        ),
        (
            "missing",
            "key.bin?token=SECRET",
            Reply::status(404),
            "the server answered 404 instead of the key",
        ),
        (
            "file-link",
            "file:///v/key.bin?token=SECRET",
            Reply::ok(KEY),
            "the key's link is not http or https",
        ),
        (
            "wrong-key",
            "key.bin?token=SECRET",
            Reply::ok(OTHER_KEY),
            "the key does not fit segment 0",
        ),
    ];
    let plain = segments(1);
    for (name, link, reply, sentence) in cases {
        let files = one_key(&plain, 0, Some(IV), link);
        let server = Server::start(move |request| {
            if request.path() == "/v/key.bin" {
                reply.clone()
            } else {
                answer(&files, request)
            }
        })
        .await;
        let folder = support::folder(&format!("aes-fault-{name}"));
        let error = fetch_v(&server, &folder).await.unwrap_err();
        assert_eq!(aes_error(&error).to_string(), sentence, "{name}");
        assert_eq!(error.piece(), Some(PieceId::Segment(0)));
        let text = printed(&error);
        assert_no_secrets(&text, &KEY);
        assert_no_secrets(&text, &OTHER_KEY);
        // A fault that stays is not asked about twice. Without a key the
        // piece stays as it came; with a wrong one nothing of it is left,
        // neither encrypted nor as noise.
        if name == "wrong-key" {
            assert_eq!(names(&folder), [""; 0], "{name}");
        } else {
            let left = std::fs::read(folder.join("seg-000000.ts.part")).unwrap();
            assert!(left == encrypt(&plain[0], KEY, IV), "{name}");
            assert_eq!(kept(&folder).unwrap().bytes, left.len() as u64, "{name}");
        }
        let hits = if name == "file-link" { 0 } else { 1 };
        assert_eq!(server.hits("/v/key.bin?token=SECRET"), hits, "{name}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_fails_shows_no_link() {
    let plain = segments(1);
    // A port nobody listens on: it was free a moment ago.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let link = format!("http://127.0.0.1:{port}/key.bin?token=SECRET");
    let server = serve(one_key(&plain, 0, Some(IV), &link)).await;
    let folder = support::folder("aes-no-connection");
    let error = fetch_v(&server, &folder).await.unwrap_err();
    assert_eq!(
        aes_error(&error).to_string(),
        "the connection failed while the key was fetched"
    );
    assert_no_secrets(&printed(&error), &KEY);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_was_cut_off_is_damaged() {
    let plain = segments(1);
    let mut files = one_key(&plain, 0, Some(IV), "key.bin");
    let segment = &mut files.last_mut().unwrap().1;
    segment.truncate(501);
    let server = serve(files).await;
    let folder = support::folder("aes-damaged");
    let error = fetch_v(&server, &folder).await.unwrap_err();
    assert_eq!(
        aes_error(&error).to_string(),
        "segment 0 is damaged: its 501 bytes are not a multiple of 16"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Fails at the disk: with this kind of error, or because something is in the
/// way of the file that an [`Aes128`] writes.
#[derive(Debug)]
struct NoDisk {
    inner: Aes128,
    says: Option<std::io::ErrorKind>,
}

impl Decryptor for NoDisk {
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        if let Some(kind) = self.says {
            let source = Arc::new(kind.into());
            let piece = piece.piece;
            return Box::pin(async move { Err(Aes128Error::Io { piece, source }.into()) });
        }
        let mut plain = piece.path.as_os_str().to_owned();
        plain.push(".plain");
        std::fs::create_dir(plain).unwrap();
        self.inner.decrypt(piece)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disk_that_does_not_take_the_plain_bytes_is_a_fault_of_the_disk() {
    use std::io::ErrorKind;

    let server = serve(one_key(&segments(1), 0, None, "key.bin")).await;
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    for says in [
        Some(ErrorKind::StorageFull),
        Some(ErrorKind::QuotaExceeded),
        None,
    ] {
        let folder = support::folder("aes-no-disk");
        let options = FetchOptions {
            decryptor: Some(Arc::new(NoDisk {
                inner: Aes128::new(support::net(), &request).unwrap(),
                says,
            })),
            ..FetchOptions::default()
        };
        let result = fetch(&support::net(), &request, &folder, &options).await;
        match result {
            Err(StreamError::Io { path, source }) => {
                assert_eq!(path, folder.join("seg-000000.ts.part"));
                if let Some(kind) = says {
                    assert_eq!(source.kind(), kind);
                } else {
                    assert!(source.raw_os_error().is_some(), "{source:?}");
                }
            }
            other => panic!("expected the disk's fault, got {other:?}"),
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_under_drm_is_refused_with_a_decryptor_too() {
    for key in [
        "METHOD=SAMPLE-AES,URI=\"key.bin\"",
        "METHOD=AES-128,URI=\"key.bin\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
    ] {
        let text = format!("#EXT-X-KEY:{key}\n{}", lines(0..1));
        let server = serve(vec![
            ("/v/index.m3u8".to_owned(), media(0, &text)),
            ("/v/key.bin".to_owned(), KEY.to_vec()),
            ("/v/seg-0.ts".to_owned(), segments(1).remove(0)),
        ])
        .await;
        let folder = support::folder("aes-drm");
        let error = fetch_v(&server, &folder).await.unwrap_err();
        assert!(matches!(error, StreamError::Drm { .. }), "{error:?}");
        assert_eq!(server.targets(), ["/v/index.m3u8"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_without_padding_is_kept_whole_and_noise_is_refused() {
    // Whole blocks, encrypted as they are. The last byte is no padding.
    let mut plain = ts_segment(5, 16);
    *plain.last_mut().unwrap() = 0xFF;
    let encrypted = encrypt_blocks(&plain, KEY, IV);
    assert_eq!(encrypted.len(), plain.len());

    for (name, key) in [("unpadded", KEY), ("unpadded-wrong", OTHER_KEY)] {
        let mut files = one_key(std::slice::from_ref(&plain), 0, Some(IV), "key.bin");
        files[1].1 = key.to_vec();
        files[2].1 = encrypted.clone();
        let server = serve(files).await;
        let folder = support::folder(&format!("aes-{name}"));
        let result = fetch_v(&server, &folder).await;
        if key == KEY {
            assert_plain(&result.unwrap(), std::slice::from_ref(&plain));
        } else {
            let error = result.unwrap_err();
            assert!(
                matches!(aes_error(&error), Aes128Error::WrongKey { .. }),
                "{error:?}"
            );
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_without_padding_is_refused_and_with_padding_is_fine() {
    // Subtitles do not start like media, so only their padding speaks for
    // the key.
    let text = b"WEBVTT\n\n00:00.000 --> 00:01.000\nHello there!!!!!".to_vec();
    assert_eq!(text.len() % 16, 0);
    let mut files = one_key(std::slice::from_ref(&text), 0, Some(IV), "key.bin");
    let folder = support::folder("aes-text");
    let server = serve(files.clone()).await;
    assert_plain(
        &fetch_v(&server, &folder).await.unwrap(),
        std::slice::from_ref(&text),
    );
    std::fs::remove_dir_all(&folder).unwrap();

    files[2].1 = encrypt_blocks(&text, KEY, IV);
    let folder = support::folder("aes-text-unpadded");
    let server = serve(files).await;
    let error = fetch_v(&server, &folder).await.unwrap_err();
    assert_eq!(
        aes_error(&error).to_string(),
        "the key does not fit segment 0"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

/// One encrypted piece in a folder, handed to a decryptor without a fetch
/// around it.
struct Alone {
    folder: PathBuf,
    path: PathBuf,
    key_uri: Url,
    encrypted: Vec<u8>,
    plain: Vec<u8>,
}

impl Alone {
    fn new(name: &str, key_uri: Url, packets: usize) -> Self {
        let folder = support::folder(name);
        let plain = ts_segment(9, packets);
        let encrypted = encrypt(&plain, KEY, IV);
        Self {
            path: folder.join("seg-000000.ts.part"),
            folder,
            key_uri,
            encrypted,
            plain,
        }
    }

    /// Puts the encrypted piece into the folder.
    fn write(&self) {
        std::fs::write(&self.path, &self.encrypted).unwrap();
    }

    fn piece(&self) -> EncryptedPiece<'_> {
        EncryptedPiece {
            piece: PieceId::Segment(0),
            path: &self.path,
            key_uri: &self.key_uri,
            iv: IV,
            sequence: Some(0),
        }
    }
}

/// The text of a decryptor's error.
fn text(result: Result<(), Box<dyn Error + Send + Sync>>) -> String {
    result.unwrap_err().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_that_wait_for_one_key_share_the_answer_and_a_failure_is_not_kept() {
    let in_line = Arc::new(Notify::new());
    let server = Server::start({
        let in_line = Arc::clone(&in_line);
        move |request| match request.nth {
            0 => Reply::status(403).after(&in_line),
            _ => Reply::ok(KEY),
        }
    })
    .await;
    let request = StreamRequest::new(server.url("/index.m3u8"));
    let aes = Aes128::new(support::net(), &request).unwrap();
    let pieces: Arc<Vec<Alone>> = Arc::new(
        (0..8)
            .map(|index| Alone::new(&format!("aes-share-{index}"), server.url("/key.bin"), 20))
            .collect(),
    );
    let waiting = Arc::new(AtomicUsize::new(0));
    // First the server refuses, then it gives the key: one request each.
    for round in 1..=2 {
        for piece in pieces.iter() {
            piece.write();
        }
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..pieces.len() {
            // A clone shares the keys.
            let (aes, pieces) = (aes.clone(), Arc::clone(&pieces));
            let (waiting, in_line) = (Arc::clone(&waiting), Arc::clone(&in_line));
            tasks.spawn(async move {
                let mut work = aes.decrypt(pieces[index].piece());
                // The key is the first thing a piece waits for, so it is in
                // line once it was polled. With the last one there the server
                // may answer.
                let first = std::future::poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx))).await;
                if waiting.fetch_add(1, Ordering::SeqCst) + 1 == pieces.len() {
                    in_line.notify_one();
                }
                match first {
                    Poll::Ready(result) => result,
                    Poll::Pending => work.await,
                }
            });
        }
        for result in tasks.join_all().await {
            if round == 1 {
                assert_eq!(text(result), "the server refused the key (status 403)");
            } else {
                result.unwrap();
            }
        }
        assert_eq!(server.hits("/key.bin"), round);
    }
    for piece in pieces.iter() {
        assert!(std::fs::read(&piece.path).unwrap() == piece.plain);
        std::fs::remove_dir_all(&piece.folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_is_dropped_while_it_asks_for_the_key_leaves_the_others_waiting_for_nothing() {
    // The first request is never answered.
    let server = Server::start(|request| match request.nth {
        0 => Reply::ok(KEY).delay(Duration::from_secs(3600)),
        _ => Reply::ok(KEY),
    })
    .await;
    let request = StreamRequest::new(server.url("/index.m3u8"));
    let aes = Aes128::new(support::net(), &request).unwrap();
    let first = Alone::new("aes-asks", server.url("/key.bin"), 20);
    let second = Alone::new("aes-waits", server.url("/key.bin"), 20);
    first.write();
    second.write();

    let asks = async {
        tokio::select! {
            result = aes.decrypt(first.piece()) => panic!("answered: {result:?}"),
            () = async {
                while server.hits("/key.bin") == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            } => {}
        }
    };
    // Polled after the first one, so it finds the key asked for already.
    let ((), waited) = tokio::join!(biased; asks, aes.decrypt(second.piece()));
    waited.unwrap();
    assert!(std::fs::read(&second.path).unwrap() == second.plain);
    assert_eq!(server.hits("/key.bin"), 2);
    std::fs::remove_dir_all(&first.folder).unwrap();
    std::fs::remove_dir_all(&second.folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passing_fault_of_the_key_server_does_not_end_the_fetch() {
    let plain = segments(4);
    let files = one_key(&plain, 0, Some(IV), "key.bin");
    let server = Server::start(move |request| match (request.path(), request.nth) {
        ("/v/key.bin", 0) => Reply::status(503),
        ("/v/key.bin", 1) => Reply::ok(KEY).cut_at(7),
        _ => answer(&files, request),
    })
    .await;
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let options = options(Aes128::new(support::net(), &request).unwrap());
    let folder = support::folder("aes-passing");
    let fetched = fetch(&support::net(), &request, &folder, &options).await;
    assert_plain(&fetched.unwrap(), &plain);
    assert_eq!(server.hits("/v/key.bin"), 3);
    // The pieces wait for it on the disk.
    for index in 0..4 {
        assert_eq!(server.hits(&format!("/v/seg-{index}.ts")), 1);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The server says nothing by which a file could be known again, and that is
/// not needed: all of each piece is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_was_stopped_while_its_key_was_on_the_way_is_not_asked_for_again() {
    let plain = segments(6);
    let files = one_key(&plain, 0, Some(IV), "key.bin");
    let gate = Arc::new(Notify::new());
    let is_shut = Arc::new(AtomicBool::new(true));
    let server = Server::start({
        let (gate, is_shut) = (Arc::clone(&gate), Arc::clone(&is_shut));
        move |request| {
            let reply = answer(&files, request);
            let waits = request.path() == "/v/key.bin" && is_shut.load(Ordering::SeqCst);
            if waits { reply.after(&gate) } else { reply }
        }
    })
    .await;
    let folder = support::folder("aes-late-key");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let encrypted = |plain: &Vec<u8>| (plain.len() / 16 + 1) as u64 * 16;
    let all: u64 = plain.iter().map(encrypted).sum();

    let cancel = Cancel::new();
    let (bytes, mut arrived) = watch::channel(0);
    let stopped = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new(move |now| {
            bytes.send_replace(now.bytes);
        })),
        ..options(Aes128::new(support::net(), &request).unwrap())
    };
    let net = support::net();
    let (ended, ()) = tokio::join!(fetch(&net, &request, &folder, &stopped), async {
        arrived.wait_for(|bytes| *bytes == all).await.unwrap();
        while server.hits("/v/key.bin") == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        cancel.cancel();
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
    assert_eq!(kept(&folder).unwrap().bytes, all);

    server.forget();
    is_shut.store(false, Ordering::SeqCst);
    let fetched = fetch_v(&server, &folder).await.unwrap();
    assert_plain(&fetched, &plain);
    assert_eq!(server.targets(), ["/v/index.m3u8", "/v/key.bin"]);
    assert_no_temporary_files(&folder);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The key of the second stretch is not there before all that is under the
/// first one has come, also what follows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_under_a_key_that_is_there_go_on_while_another_is_waited_for() {
    // As the app has it: as many pieces at a time as connections.
    for most in [1, 4] {
        let count = 1 + most + 3 * most;
        let late = 1..1 + most;
        let plain = segments(count);
        let text = format!(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key-a.bin\",IV={IV_TEXT}\n{}\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key-b.bin\",IV={IV_TEXT}\n{}\
             #EXT-X-KEY:METHOD=AES-128,URI=\"key-a.bin\",IV={IV_TEXT}\n{}",
            lines(0..late.start),
            lines(late.clone()),
            lines(late.end..count),
        );
        let mut files = vec![
            ("/v/index.m3u8".to_owned(), media(0, &text)),
            ("/v/key-a.bin".to_owned(), KEY.to_vec()),
            ("/v/key-b.bin".to_owned(), OTHER_KEY.to_vec()),
        ];
        for (index, segment) in plain.iter().enumerate() {
            let key = if late.contains(&index) {
                OTHER_KEY
            } else {
                KEY
            };
            files.push((format!("/v/seg-{index}.ts"), encrypt(segment, key, IV)));
        }
        let gate = Arc::new(Notify::new());
        let server = Server::start({
            let gate = Arc::clone(&gate);
            move |request| {
                let reply = answer(&files, request);
                match request.path() {
                    "/v/key-b.bin" => reply.after(&gate),
                    _ => reply,
                }
            }
        })
        .await;
        let folder = support::folder(&format!("aes-late-{most}"));
        let request = StreamRequest::new(server.url("/v/index.m3u8"));
        let (done, mut there) = watch::channel(0);
        let options = FetchOptions {
            parallel: most,
            connections: Some(Connections::new(most)),
            progress: Some(ProgressFn::new(move |now| {
                done.send_replace(now.pieces_done);
            })),
            ..options(Aes128::new(support::net(), &request).unwrap())
        };
        let net = support::net();
        let (fetched, ()) = tokio::join!(fetch(&net, &request, &folder, &options), async {
            let others = there.wait_for(|done| *done == count - most);
            let others = tokio::time::timeout(Duration::from_secs(60), others).await;
            others.expect("the others wait for the key").unwrap();
            while server.hits("/v/key-b.bin") == 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            gate.notify_one();
        });
        assert_plain(&fetched.unwrap(), &plain);
        for index in 0..count {
            assert_eq!(server.hits(&format!("/v/seg-{index}.ts")), 1);
        }
        for key in ["/v/key-a.bin", "/v/key-b.bin"] {
            assert_eq!(server.hits(key), 1);
        }
        let seen = server.max_active();
        assert!(
            seen <= most + 1,
            "{seen} at a time, {most} allowed and a key"
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_that_change_with_every_piece_bring_no_more_than_as_many_requests_again() {
    const COUNT: usize = 12;
    let plain = segments(COUNT);
    let key = |index: usize| [index as u8 + 1; 16];
    let mut text = String::new();
    for index in 0..COUNT {
        text += &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"key-{index}.bin\",IV={IV_TEXT}\n");
        text += &lines(index..index + 1);
    }
    let mut files = vec![("/v/index.m3u8".to_owned(), media(0, &text))];
    for (index, segment) in plain.iter().enumerate() {
        files.push((format!("/v/key-{index}.bin"), key(index).to_vec()));
        files.push((
            format!("/v/seg-{index}.ts"),
            encrypt(segment, key(index), IV),
        ));
    }
    let server = Server::start(move |request| {
        // Long enough for others to come beside it.
        answer(&files, request).delay(Duration::from_millis(5))
    })
    .await;
    let folder = support::folder("aes-each");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let options = FetchOptions {
        parallel: 2,
        ..options(Aes128::new(support::net(), &request).unwrap())
    };
    let fetched = fetch(&support::net(), &request, &folder, &options).await;
    assert_plain(&fetched.unwrap(), &plain);
    let seen = server.max_active();
    assert!(seen <= 4, "{seen} at a time, for 2 pieces and their keys");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The whole stream goes through a proxy. That one cannot reach the key's
/// server twice, and then it can.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passing_fault_of_the_proxy_does_not_end_the_fetch() {
    const SITE: &str = "http://media.example";
    let plain = segments(4);
    let files = one_key(&plain, 0, Some(IV), "key.bin");
    let proxy = Server::start(move |request| {
        // For an `http` link the proxy is sent the request with the whole
        // link in it. For an `https` link it is asked for a connection first,
        // and a refusal of that is the proxy's own fault.
        let Some(path) = request.target.strip_prefix(SITE) else {
            return Reply::status(403);
        };
        if path == "/v/key.bin" && request.nth < 2 {
            return Reply::redirect("https://media.example/v/key.bin");
        }
        let asked = Request {
            target: path.to_owned(),
            ..request.clone()
        };
        answer(&files, &asked)
    })
    .await;
    let net = Net::new(&NetConfig {
        proxy: Some(proxy.base.clone()),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .unwrap();
    let request = StreamRequest::new(Url::parse(&format!("{SITE}/v/index.m3u8")).unwrap());

    // What the client says about such a try: a fault of the proxy.
    let link = Url::parse("https://media.example/v/key.bin").unwrap();
    let fault = net.send_builder(net.get(link)).await.unwrap_err();
    assert_eq!(fault.proxy_failure(), Some(ProxyFailure::Refused));
    proxy.forget();

    let options = options(Aes128::new(net.clone(), &request).unwrap());
    let folder = support::folder("aes-proxy");
    let fetched = fetch(&net, &request, &folder, &options).await.unwrap();
    for (path, plain) in fetched.segments.iter().zip(&plain) {
        assert!(std::fs::read(path).unwrap() == *plain);
    }
    assert_eq!(fetched.segments.len(), plain.len());
    assert_eq!(proxy.hits("media.example:443"), 2);
    assert_eq!(proxy.hits(&format!("{SITE}/v/key.bin")), 3);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_that_wants_a_login_is_asked_for_a_key_once() {
    let proxy = Server::start(|_| Reply::status(407)).await;
    let net = Net::new(&NetConfig {
        proxy: Some(proxy.base.clone()),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .unwrap();
    let link = Url::parse("http://media.example/key.bin?token=SECRET").unwrap();
    let request = StreamRequest::new(link.clone());
    let aes = Aes128::new(net, &request).unwrap();
    let piece = Alone::new("aes-proxy-login", link, 20);
    piece.write();
    let error = aes.decrypt(piece.piece()).await.unwrap_err();
    match error.downcast_ref::<Aes128Error>() {
        Some(Aes128Error::KeyTransport(cause)) => {
            assert_eq!(cause.proxy_failure(), Some(ProxyFailure::LoginRequired));
        }
        other => panic!("expected the proxy's fault, got {other:?}"),
    }
    assert_eq!(proxy.requests().len(), 1);
    std::fs::remove_dir_all(&piece.folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_key_request_carries_the_streams_headers_and_credentials_only_home() {
    let away = Server::start(|_| Reply::ok(KEY)).await;
    let to = away.url("/redirected.bin");
    let home = Server::start(move |request| match request.path() {
        "/moved.bin" => Reply::redirect(to.as_str()),
        _ => Reply::ok(KEY),
    })
    .await;
    let request = StreamRequest::new(home.url("/index.m3u8"))
        .header("Cookie", "session=1")
        .header("Authorization", "Bearer abc")
        .header("Referer", "https://media.example/watch")
        .header("Range", "bytes=0-1");
    let aes = Aes128::new(support::net(), &request).unwrap();
    for link in [
        home.url("/key.bin"),
        away.url("/key.bin"),
        home.url("/moved.bin"),
    ] {
        let piece = Alone::new("aes-headers", link, 20);
        piece.write();
        aes.decrypt(piece.piece()).await.unwrap();
        std::fs::remove_dir_all(&piece.folder).unwrap();
    }
    for request in home.requests() {
        assert_eq!(request.header("cookie"), Some("session=1"));
        assert_eq!(request.header("authorization"), Some("Bearer abc"));
        assert_eq!(
            request.header("referer"),
            Some("https://media.example/watch")
        );
        assert_eq!(request.header("range"), None);
    }
    let seen = away.requests();
    assert_eq!(away.targets(), ["/key.bin", "/redirected.bin"]);
    for request in seen {
        assert_eq!(request.header("cookie"), None);
        assert_eq!(request.header("authorization"), None);
    }
    assert_eq!(
        away.requests()[0].header("referer"),
        Some("https://media.example/watch")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_debug_form_shows_no_key_header_or_link() {
    let server = Server::start(|_| Reply::ok(KEY)).await;
    let request =
        StreamRequest::new(server.url("/index.m3u8?token=SECRET")).header("Cookie", "id=SECRET");
    let aes = Aes128::new(support::net(), &request).unwrap();
    let piece = Alone::new("aes-debug", server.url("/key.bin?token=SECRET"), 20);
    piece.write();
    aes.decrypt(piece.piece()).await.unwrap();
    assert_eq!(format!("{aes:?}"), "Aes128 { keys: 1, .. }");
    assert_no_secrets(&format!("{:?}", options(aes)), &KEY);
    std::fs::remove_dir_all(&piece.folder).unwrap();
}

#[test]
fn a_request_that_cannot_be_sent_is_refused_at_once() {
    let link = |text: &str| StreamRequest::new(Url::parse(text).unwrap());
    let bad_link = Aes128::new(support::net(), &link("ftp://media.example/index.m3u8"));
    assert!(matches!(
        bad_link,
        Err(StreamError::BadLink { piece: None })
    ));
    let bad_header = link("https://media.example/index.m3u8").header("Bad Name", "x");
    let bad_header = Aes128::new(support::net(), &bad_header);
    assert!(matches!(bad_header, Err(StreamError::BadHeader(_))));
}

/// Numbers with no pattern to them, the same on every run.
struct Numbers(u64);

impl Numbers {
    /// A number below `limit`.
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) % limit
    }

    /// A time below `limit`.
    fn time(&mut self, limit: Duration) -> Duration {
        Duration::from_micros(self.below(limit.as_micros() as u64 + 1))
    }
}

/// What the next fetch might write under the names of the one before. The
/// two differ, so that one moved over the other shows.
const NEXT: [&[u8]; 2] = [b"the next fetch's piece", b"the next fetch's plain bytes"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_in_the_folder_changes_once_the_decryption_is_dropped() {
    let server = Server::start(|_| Reply::ok(KEY)).await;
    let request = StreamRequest::new(server.url("/index.m3u8"));
    let aes = Aes128::new(support::net(), &request).unwrap();
    let piece = Alone::new("aes-dropped", server.url("/key.bin"), 4000);
    let second_file = piece.folder.join("seg-000000.ts.part.plain");

    // The key is there after this, so every drop below falls into the work
    // on the files.
    piece.write();
    let started = std::time::Instant::now();
    aes.decrypt(piece.piece()).await.unwrap();
    let mut whole = started.elapsed();
    assert!(std::fs::read(&piece.path).unwrap() == piece.plain);
    assert!(!second_file.exists());

    let mut numbers = Numbers(0x9e37_79b9_7f4a_7c15);
    let (mut cut_short, mut renamed) = (0, 0);
    for round in 0..150 {
        piece.write();
        // Every second drop comes close to the end, where the rename is.
        let after = if round % 2 == 0 {
            numbers.time(whole)
        } else {
            whole * 3 / 4 + numbers.time(whole / 2)
        };
        let ended = tokio::time::timeout(after, aes.decrypt(piece.piece())).await;
        if let Ok(result) = &ended {
            result.as_ref().unwrap();
            // How long it takes depends on what else runs: the next drops
            // come earlier.
            whole = whole * 9 / 10;
        } else {
            cut_short += 1;
        }

        // In some rounds a look at what is left, in the others no pause at
        // all before the next fetch.
        if round % 4 < 2 {
            // The piece is whole, one way or the other, and alone.
            assert_eq!(names(&piece.folder), ["seg-000000.ts.part"]);
            let left = std::fs::read(&piece.path).unwrap();
            if left == piece.plain {
                renamed += 1;
            } else {
                assert!(ended.is_err());
                assert!(left == piece.encrypted, "round {round}: half a piece");
            }
        }

        // The next fetch takes both names at once. They stay as it wrote
        // them.
        std::fs::write(&piece.path, NEXT[0]).unwrap();
        std::fs::write(&second_file, NEXT[1]).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(
            std::fs::read(&piece.path).unwrap(),
            NEXT[0],
            "round {round}"
        );
        assert_eq!(
            std::fs::read(&second_file).unwrap(),
            NEXT[1],
            "round {round}"
        );
        std::fs::remove_file(&second_file).unwrap();
    }
    println!("{whole:?} for a piece, {cut_short} cut short, {renamed} seen plain");
    assert!(cut_short > 20, "only {cut_short} drops came in time");
    std::fs::remove_dir_all(&piece.folder).unwrap();
}

#[test]
fn work_that_had_not_started_when_the_decryption_was_dropped_never_does() {
    // One thread for blocking work, and it is taken.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = Server::start(|_| Reply::ok(KEY)).await;
        let request = StreamRequest::new(server.url("/index.m3u8"));
        let aes = Aes128::new(support::net(), &request).unwrap();
        let piece = Alone::new("aes-queued", server.url("/key.bin"), 20);
        piece.write();
        aes.decrypt(piece.piece()).await.unwrap();

        piece.write();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let taken = tokio::task::spawn_blocking(move || wait.recv());
        let dropped = tokio::time::timeout(Duration::from_millis(50), aes.decrypt(piece.piece()));
        assert!(dropped.await.is_err());

        go.send(()).unwrap();
        taken.await.unwrap().unwrap();
        // Behind the dropped work in the queue: when this ran, so did that.
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert_eq!(names(&piece.folder), ["seg-000000.ts.part"]);
        assert!(std::fs::read(&piece.path).unwrap() == piece.encrypted);
        std::fs::remove_dir_all(&piece.folder).unwrap();
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_dropped_while_it_decrypts_leaves_the_folder_to_the_next_one() {
    // Segments of more than one chunk, so there is a middle to stop in.
    let plain: Vec<Vec<u8>> = (0..6).map(|i| ts_segment(i, 1800 + i * 50)).collect();
    let server = serve(one_key(&plain, 0, None, "key.bin")).await;
    let request = StreamRequest::new(server.url("/v/index.m3u8"));

    // How long the decrypting takes, from the first piece handed over.
    let folder = support::folder("aes-drop-measure");
    let noting = Noting::new(Aes128::new(support::net(), &request).unwrap());
    let watched = |noting: &Arc<Noting>| FetchOptions {
        decryptor: Some(Arc::clone(noting) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };
    let measured = watched(&noting);
    let net = support::net();
    let started = async {
        noting.started.notified().await;
        std::time::Instant::now()
    };
    let (fetched, started) = tokio::join!(fetch(&net, &request, &folder, &measured), started);
    let mut whole = started.elapsed();
    assert_plain(&fetched.unwrap(), &plain);
    std::fs::remove_dir_all(&folder).unwrap();

    let mut numbers = Numbers(0x2545_f491_4f6c_dd1d);
    let mut dropped = 0;
    let mut round = 0;
    while dropped < 30 {
        round += 1;
        assert!(round < 300, "only {dropped} drops came in time");
        let folder = support::folder(&format!("aes-drop-{round}"));
        let noting = Noting::new(Aes128::new(support::net(), &request).unwrap());
        let first = watched(&noting);
        let after = numbers.time(whole);
        let ended = tokio::select! {
            result = fetch(&net, &request, &folder, &first) => {
                result.unwrap();
                true
            }
            () = async {
                noting.started.notified().await;
                tokio::time::sleep(after).await;
            } => false,
        };
        // The first future is gone. The second fetch starts at once.
        if ended {
            whole = whole * 9 / 10;
        } else {
            dropped += 1;
        }
        let second = FetchOptions {
            // The first fetch's last write may still be on its way to a busy
            // disk. It has to end some time.
            folder_wait: Duration::from_secs(3600),
            ..options(Aes128::new(support::net(), &request).unwrap())
        };
        let fetched = fetch(&net, &request, &folder, &second).await.unwrap();
        assert_plain(&fetched, &plain);
        assert_no_temporary_files(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
    }
    println!("{whole:?} for the pieces, {dropped} of {round} dropped");
}

/// Runs a fetch of `/v/index.m3u8` with the waits the apps have.
async fn fetch_patiently(server: &Server, folder: &Path) -> Result<Fetched, StreamError> {
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = support::patient_net();
    let options = FetchOptions {
        decryptor: Some(Arc::new(Aes128::new(net.clone(), &request).unwrap())),
        ..FetchOptions::default()
    };
    support::soon("the end", fetch(&net, &request, folder, &options)).await
}

#[tokio::test(start_paused = true)]
async fn a_key_server_that_asks_for_an_hour_is_asked_once() {
    let plain = segments(30);
    let files = one_key(&plain, 0, Some(IV), "key.bin");
    let refuses = Arc::new(AtomicBool::new(true));
    let server = Server::start({
        let refuses = Arc::clone(&refuses);
        move |request| match request.path() {
            "/v/key.bin" if refuses.load(Ordering::SeqCst) => {
                support::turned_away(429, Some("3600"))
            }
            _ => answer(&files, request),
        }
    })
    .await;
    let folder = support::folder("aes-hour");
    match fetch_patiently(&server, &folder).await {
        Err(StreamError::RateLimited {
            wait: Some(wait),
            answer,
        }) => {
            assert!(wait > Duration::from_secs(3500), "{wait:?}");
            assert_eq!(answer.url().unwrap().path(), "/");
        }
        other => panic!("expected a limit, got {other:?}"),
    }
    assert_eq!(server.hits("/v/key.bin"), 1);
    let brought = server.targets().len() - 2;
    assert!(brought <= 12, "{brought}");

    // What had arrived waits for its key on the disk.
    server.forget();
    refuses.store(false, Ordering::SeqCst);
    let fetched = fetch_patiently(&server, &folder).await;
    assert_plain(&fetched.unwrap(), &plain);
    assert_eq!(server.targets().len() - 2, 30 - brought);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Each piece has a key of its own, and the host has one slot for all.
#[tokio::test(start_paused = true)]
async fn a_key_that_waits_for_a_slot_is_not_asked_for_after_another_was_refused() {
    let plain = segments(6);
    let mut text = String::new();
    for index in 0..plain.len() {
        text += &format!("#EXT-X-KEY:METHOD=AES-128,URI=\"key-{index}.bin\",IV={IV_TEXT}\n");
        text += &lines(index..index + 1);
    }
    let mut files = one_key(&plain, 0, Some(IV), "key.bin");
    files[0].1 = media(0, &text);
    let server = Server::start(move |request| match request.path() {
        path if path.starts_with("/v/key-") => support::turned_away(429, Some("3600")),
        _ => answer(&files, request),
    })
    .await;
    let folder = support::folder("aes-slot");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = support::patient_net();
    net.limiter().set_max_per_host(1);
    let options = options(Aes128::new(net.clone(), &request).unwrap());
    let fetched = fetch(&net, &request, &folder, &options);
    let ended = support::soon("the end", fetched).await;
    assert!(
        matches!(ended, Err(StreamError::RateLimited { wait: Some(_), .. })),
        "{ended:?}"
    );
    let targets = server.targets();
    let keys = targets.iter().filter(|t| t.starts_with("/v/key-")).count();
    assert_eq!(keys, 1, "{targets:?}");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_key_is_waited_for_when_the_wait_is_short_and_not_for_ever_without_one() {
    let plain = segments(8);
    for (name, wait, refusals) in [("short", Some("2"), 2), ("none", None, usize::MAX)] {
        let files = one_key(&plain, 0, Some(IV), "key.bin");
        let server = Server::start(move |request| match request.path() {
            "/v/key.bin" if request.nth < refusals => support::turned_away(429, wait),
            _ => answer(&files, request),
        })
        .await;
        let folder = support::folder(&format!("aes-{name}"));
        let ended = fetch_patiently(&server, &folder).await;
        let hits = server.hits("/v/key.bin");
        if wait.is_some() {
            assert_plain(&ended.unwrap(), &plain);
            assert_eq!(hits, 3);
        } else {
            assert!(
                matches!(ended, Err(StreamError::RateLimited { wait: None, .. })),
                "{ended:?}"
            );
            assert!(hits <= support::ATTEMPTS * (8 + 2), "{hits}");
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
