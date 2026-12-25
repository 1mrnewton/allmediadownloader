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
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_stream::{
    BoxFuture, Cancel, Decryptor, EncryptedPiece, FetchOptions, Fetched, PieceError, PieceId,
    ProgressFn, StreamError, StreamRequest, Url,
    aes::{Aes128, Aes128Error},
    fetch,
};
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
    started: tokio::sync::Notify,
}

impl Noting {
    fn new(inner: Aes128) -> Arc<Self> {
        Arc::new(Self {
            inner,
            pieces: Mutex::default(),
            started: tokio::sync::Notify::new(),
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
    assert_no_temporary_files(&folder);
    let finished: Vec<usize> = (0..30)
        .filter(|index| folder.join(format!("seg-{index:06}.ts")).exists())
        .collect();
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

    // Asked for and decrypted: the missing ones, each once, and no other.
    let missing: Vec<usize> = (0..30).filter(|index| !finished.contains(index)).collect();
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
    assert_eq!(decrypted, missing);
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
        // Nothing of the piece is left, neither encrypted nor as noise, and
        // a fault that stays is not asked about twice.
        assert_eq!(names(&folder), ["stream.lock", "stream.state"], "{name}");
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
        let mut files = one_key(&[plain.clone()], 0, Some(IV), "key.bin");
        files[1].1 = key.to_vec();
        files[2].1 = encrypted.clone();
        let server = serve(files).await;
        let folder = support::folder(&format!("aes-{name}"));
        let result = fetch_v(&server, &folder).await;
        if key == KEY {
            assert_plain(&result.unwrap(), &[plain.clone()]);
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
    let mut files = one_key(&[text.clone()], 0, Some(IV), "key.bin");
    let folder = support::folder("aes-text");
    let server = serve(files.clone()).await;
    assert_plain(&fetch_v(&server, &folder).await.unwrap(), &[text.clone()]);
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
