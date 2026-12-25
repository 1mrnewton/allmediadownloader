//! Streams that are not downloaded this round, each with its own error
//! before any piece is asked for; and the boundary decryption plugs into.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    error::Error,
    path::Path,
    sync::{Arc, Mutex},
};

use allmedia_stream::{
    BoxFuture, Decryptor, EncryptedPiece, FetchOptions, PieceError, PieceId, StreamError,
    StreamRequest, Url, fetch,
};
use support::{Reply, Server, bytes, mp4_box, playlist, ts_segment};

/// Fetches the playlist `text` from a server that would also serve any
/// segment, and returns the result with what the server was asked.
async fn fetch_text(
    name: &str,
    text: &'static str,
    options: &FetchOptions,
) -> (Result<allmedia_stream::Fetched, StreamError>, Vec<String>) {
    let server = Server::start(move |request| {
        if request.path().ends_with(".m3u8") {
            playlist(text)
        } else {
            Reply::ok(ts_segment(1, 4))
        }
    })
    .await;
    let folder = support::folder(name);
    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        options,
    )
    .await;
    // Refused before anything was written.
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    std::fs::remove_dir_all(&folder).unwrap();
    (result, server.targets())
}

const LIVE: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:812\n\
    #EXTINF:6.0,\nseg-812.ts\n#EXTINF:6.0,\nseg-813.ts\n";

const AES: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
    #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
    #EXTINF:6.0,\nseg-0.ts\n#EXTINF:6.0,\nseg-1.ts\n#EXT-X-ENDLIST\n";

const FAIRPLAY: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
    #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key-1\",KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
    #EXTINF:6.0,\nseg-0.ts\n#EXTINF:6.0,\nseg-1.ts\n#EXT-X-ENDLIST\n";

const WIDEVINE: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
    #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n\
    #EXTINF:6.0,\nseg-0.ts\n#EXT-X-ENDLIST\n";

#[tokio::test]
async fn a_live_playlist_is_refused_before_any_piece() {
    let (result, asked) = fetch_text("live", LIVE, &FetchOptions::default()).await;
    let error = result.expect_err("a live stream is not downloaded");
    assert!(matches!(error, StreamError::Live), "{error:?}");
    assert_eq!(error.to_string(), "live streams aren't supported yet");
    assert_eq!(asked, ["/v/index.m3u8"]);
}

#[tokio::test]
async fn an_aes_128_playlist_is_refused_before_any_piece() {
    let (result, asked) = fetch_text("aes", AES, &FetchOptions::default()).await;
    let error = result.expect_err("an encrypted stream is not downloaded");
    assert!(matches!(error, StreamError::Encrypted), "{error:?}");
    assert_eq!(error.to_string(), "encrypted streams aren't supported yet");
    // Neither a segment nor the key.
    assert_eq!(asked, ["/v/index.m3u8"]);
}

#[tokio::test]
async fn a_fairplay_playlist_ends_in_the_drm_error_before_any_piece() {
    let (result, asked) = fetch_text("fairplay", FAIRPLAY, &FetchOptions::default()).await;
    let error = result.expect_err("a stream under DRM is not downloaded");
    match &error {
        StreamError::Drm { system } => assert_eq!(system, "FairPlay"),
        other => panic!("expected a DRM error, got {other:?}"),
    }
    assert_eq!(
        error.to_string(),
        "the stream is protected by DRM (FairPlay) and cannot be downloaded"
    );
    assert_eq!(asked, ["/v/index.m3u8"]);
}

#[tokio::test]
async fn drm_is_never_a_download_whatever_the_options() {
    let recorder = Arc::new(Recorder::default());
    let options = FetchOptions {
        decryptor: Some(Arc::clone(&recorder) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };
    for (name, text, system) in [
        ("fairplay-decryptor", FAIRPLAY, "FairPlay"),
        ("widevine-decryptor", WIDEVINE, "Widevine"),
    ] {
        let (result, asked) = fetch_text(name, text, &options).await;
        match result {
            Err(StreamError::Drm { system: seen }) => assert_eq!(seen, system),
            other => panic!("expected a DRM error, got {other:?}"),
        }
        assert_eq!(asked, ["/v/index.m3u8"]);
    }
    assert!(recorder.calls.lock().unwrap().is_empty());
}

/// One call of the decryption boundary, as the stand-in saw it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Call {
    piece: String,
    key_uri: Url,
    iv: [u8; 16],
    sequence: Option<u64>,
    file_name: String,
    /// The size of the file when it was handed over.
    size: u64,
}

/// A stand-in for decryption: it records every call and rewrites the file
/// in a way a test can recognise.
#[derive(Debug, Default)]
struct Recorder {
    calls: Mutex<Vec<Call>>,
    /// Fail on this piece instead.
    fail_on: Option<PieceId>,
}

/// What the stand-in makes of a piece: every byte flipped, the last four
/// gone (as padding would be).
fn stand_in(encrypted: &[u8]) -> Vec<u8> {
    encrypted[..encrypted.len() - 4]
        .iter()
        .map(|byte| !byte)
        .collect()
}

impl Decryptor for Recorder {
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn Error + Send + Sync>>> {
        Box::pin(async move {
            let encrypted = tokio::fs::read(piece.path).await?;
            self.calls.lock().unwrap().push(Call {
                piece: piece.piece.to_string(),
                key_uri: piece.key_uri.clone(),
                iv: piece.iv,
                sequence: piece.sequence,
                file_name: file_name(piece.path),
                size: encrypted.len() as u64,
            });
            if self.fail_on == Some(piece.piece) {
                return Err("the key does not fit".into());
            }
            tokio::fs::write(piece.path, stand_in(&encrypted)).await?;
            Ok(())
        })
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap().to_str().unwrap().to_owned()
}

/// Six segments from media sequence 10: three under key `a` with no IV, two
/// under key `b` with one, the last in the clear.
const ENCRYPTED: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:10\n\
    #EXT-X-KEY:METHOD=AES-128,URI=\"keys/a.bin\"\n\
    #EXTINF:6.0,\nseg-0.ts\n#EXTINF:6.0,\nseg-1.ts\n#EXTINF:6.0,\nseg-2.ts\n\
    #EXT-X-KEY:METHOD=AES-128,URI=\"/keys/b.bin?v=2\",IV=0x00112233445566778899AABBCCDDEEFF\n\
    #EXTINF:6.0,\nseg-3.ts\n#EXTINF:6.0,\nseg-4.ts\n\
    #EXT-X-KEY:METHOD=NONE\n\
    #EXTINF:6.0,\nseg-5.ts\n\
    #EXT-X-ENDLIST\n";

async fn encrypted_server() -> (Server, Vec<Vec<u8>>) {
    let segments: Vec<Vec<u8>> = (0..6).map(|index| bytes(index, 400 + index * 16)).collect();
    let served = segments.clone();
    let server = Server::start(move |request| {
        if request.path() == "/e/index.m3u8" {
            return playlist(ENCRYPTED);
        }
        match support::segment_index(&request.target).and_then(|index| served.get(index)) {
            Some(segment) => Reply::ok(segment.clone()),
            // The keys are the decryptor's to fetch: this fetch asks for
            // none, and the test would see it here if it did.
            None => Reply::status(404),
        }
    })
    .await;
    (server, segments)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_decryption_boundary_is_called_once_per_piece_with_key_link_and_iv() {
    let (server, segments) = encrypted_server().await;
    let folder = support::folder("boundary");
    let recorder = Arc::new(Recorder::default());
    let options = FetchOptions {
        decryptor: Some(Arc::clone(&recorder) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };
    let request = StreamRequest::new(server.url("/e/index.m3u8"));

    let fetched = fetch(&support::net(), &request, &folder, &options)
        .await
        .unwrap();

    // Once per encrypted piece, with the key link resolved against the
    // playlist, and the IV: the segment's media sequence number where the
    // key tag has none, the tag's own where it has one.
    let from_sequence = |sequence: u8| {
        let mut iv = [0u8; 16];
        iv[15] = sequence;
        iv
    };
    let explicit = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
        0xFF,
    ];
    let key_a = server.url("/e/keys/a.bin");
    let key_b = server.url("/keys/b.bin?v=2");
    let wanted: Vec<Call> = [
        (0usize, &key_a, from_sequence(10)),
        (1, &key_a, from_sequence(11)),
        (2, &key_a, from_sequence(12)),
        (3, &key_b, explicit),
        (4, &key_b, explicit),
    ]
    .into_iter()
    .map(|(index, key_uri, iv)| Call {
        piece: format!("segment {index}"),
        key_uri: key_uri.clone(),
        iv,
        sequence: Some(10 + index as u64),
        // Handed over whole, under the temporary name.
        file_name: format!("seg-{index:06}.ts.part"),
        size: segments[index].len() as u64,
    })
    .collect();
    let mut calls = recorder.calls.lock().unwrap().clone();
    calls.sort();
    assert_eq!(calls, wanted);

    // What the boundary wrote is what the piece is; the clear piece is
    // untouched.
    for (index, path) in fetched.segments.iter().enumerate() {
        let on_disk = std::fs::read(path).unwrap();
        if index < 5 {
            assert_eq!(on_disk, stand_in(&segments[index]), "segment {index}");
        } else {
            assert_eq!(on_disk, segments[index], "segment {index}");
        }
    }
    let on_disk: u64 = fetched
        .segments
        .iter()
        .map(|path| std::fs::metadata(path).unwrap().len())
        .sum();
    assert_eq!(fetched.bytes, on_disk);
    // The fetch itself never asked for a key.
    assert!(
        server
            .targets()
            .iter()
            .all(|target| !target.contains("keys"))
    );

    // A second fetch finds every piece complete as decrypted: nothing is
    // asked for again and nothing is handed over twice.
    server.forget();
    let again = fetch(&support::net(), &request, &folder, &options)
        .await
        .unwrap();
    assert_eq!(again, fetched);
    assert_eq!(server.targets(), ["/e/index.m3u8"]);
    assert_eq!(recorder.calls.lock().unwrap().len(), 5);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_encrypted_initialization_section_is_handed_over_without_a_number() {
    // The key stands before the map, so the section is encrypted too. It
    // has no sequence number; its IV is the tag's.
    let text = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k.bin\",IV=0x0000000000000000000000000000002A\n\
        #EXT-X-MAP:URI=\"init.mp4\"\n\
        #EXTINF:4.0,\nfrag-0.m4s\n\
        #EXT-X-ENDLIST\n";
    let init = mp4_box(b"ftyp", 1, 300);
    let fragment = mp4_box(b"moof", 2, 500);
    let server = Server::start({
        let (init, fragment) = (init.clone(), fragment.clone());
        move |request| match request.path() {
            "/m/index.m3u8" => playlist(text),
            "/m/init.mp4" => Reply::ok(init.clone()),
            "/m/frag-0.m4s" => Reply::ok(fragment.clone()),
            _ => Reply::status(404),
        }
    })
    .await;
    let folder = support::folder("boundary-init");
    let recorder = Arc::new(Recorder::default());
    let options = FetchOptions {
        decryptor: Some(Arc::clone(&recorder) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/m/index.m3u8")),
        &folder,
        &options,
    )
    .await
    .unwrap();

    let mut iv = [0u8; 16];
    iv[15] = 0x2A;
    let mut calls = recorder.calls.lock().unwrap().clone();
    calls.sort_by_key(|call| call.sequence);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].piece, "the initialization section");
    assert_eq!(calls[0].sequence, None);
    assert_eq!(calls[0].iv, iv);
    assert_eq!(calls[0].key_uri, server.url("/m/k.bin"));
    assert_eq!(calls[0].file_name, "init.mp4.part");
    assert_eq!(calls[1].piece, "segment 0");
    assert_eq!(calls[1].sequence, Some(0));
    assert_eq!(calls[1].iv, iv);

    assert_eq!(
        std::fs::read(fetched.init.as_ref().unwrap()).unwrap(),
        stand_in(&init)
    );
    assert_eq!(
        std::fs::read(&fetched.segments[0]).unwrap(),
        stand_in(&fragment)
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_cannot_be_decrypted_fails_the_fetch_by_number() {
    let (server, _) = encrypted_server().await;
    let folder = support::folder("boundary-fails");
    let recorder = Arc::new(Recorder {
        fail_on: Some(PieceId::Segment(3)),
        ..Recorder::default()
    });
    let options = FetchOptions {
        decryptor: Some(Arc::clone(&recorder) as Arc<dyn Decryptor>),
        ..FetchOptions::default()
    };

    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/e/index.m3u8")),
        &folder,
        &options,
    )
    .await;
    let error = result.expect_err("a piece that stays encrypted is not a success");
    assert_eq!(
        error.to_string(),
        "segment 3 could not be downloaded after 1 try: it could not be decrypted: the key does not fit"
    );
    assert!(matches!(
        error,
        StreamError::Piece {
            piece: PieceId::Segment(3),
            tries: 1,
            cause: PieceError::Decrypt(_),
        }
    ));
    // The piece is not in the folder, encrypted or otherwise.
    assert!(!folder.join("seg-000003.ts").exists());
    assert!(!folder.join("seg-000003.ts.part").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}
