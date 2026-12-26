//! Pieces that are broken off in the middle: what is kept of them, and what
//! the next fetch asks for.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_hls as _;
use allmedia_stream::{
    BoxFuture, Cancel, Decryptor, EncryptedPiece, FetchOptions, Fetched, Kept, Progress,
    ProgressFn, StreamError, StreamRequest, fetch, kept,
};
use support::{Reply, Request, Server, bytes};

const SIZE: usize = 1024 * 1024;
const COUNT: usize = 3;
/// Longer than any test runs.
const FOREVER: Duration = Duration::from_secs(3600);

fn segment(index: usize) -> Vec<u8> {
    let mut data = bytes(index, SIZE);
    data[0] = 0x47;
    data
}

fn playlist(more: &str) -> String {
    let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n{more}");
    for index in 0..COUNT {
        text.push_str(&format!("#EXTINF:4,\nseg-{index}.ts\n"));
    }
    text + "#EXT-X-ENDLIST\n"
}

/// How the server behaves with files it is asked for.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Sends parts, and an `ETag`.
    Tagged,
    /// Sends parts, and a `Last-Modified`.
    Dated,
    /// Sends parts and says nothing a file could be known by.
    Nameless,
    /// Says that it sends parts, and sends the whole.
    Pretends,
    /// Sends whole files alone, with an `ETag`.
    Whole,
}

const DATE: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

/// A server whose answers break off after `share` bytes and then hang, for as
/// long as `share` is not zero.
async fn server(kind: Kind, text: String, share: &Arc<AtomicUsize>, version: usize) -> Server {
    let share = Arc::clone(share);
    Server::start(move |request| {
        if request.path().ends_with(".m3u8") {
            return support::playlist(&text);
        }
        let index = support::segment_index(&request.target).unwrap();
        let data = segment(index + version * 100);
        let tag = format!("\"v{version}-{index}\"");
        let reply = match kind {
            Kind::Pretends | Kind::Whole => Reply::ok(data),
            Kind::Tagged if request.header("if-range").is_some_and(|sent| sent != tag) => {
                Reply::ok(data)
            }
            _ => Reply::file(request, &data),
        };
        let reply = match kind {
            Kind::Whole => reply.header("ETag", &tag),
            Kind::Tagged | Kind::Pretends => {
                reply.header("ETag", &tag).header("Accept-Ranges", "bytes")
            }
            Kind::Dated => reply
                .header("ETag", &format!("W/{tag}"))
                .header("Last-Modified", DATE)
                .header("Accept-Ranges", "bytes"),
            Kind::Nameless => reply.header("Accept-Ranges", "bytes"),
        };
        match share.load(Ordering::SeqCst) {
            0 => reply,
            share => reply.cut_at(share).linger(FOREVER),
        }
    })
    .await
}

/// Fetches until `bytes` are there, and stops then. Returns the last report.
async fn stopped_at(server: &Server, folder: &Path, bytes: u64) -> Progress {
    let cancel = Cancel::new();
    let last: Arc<Mutex<Progress>> = Arc::default();
    let options = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new({
            let last = Arc::clone(&last);
            move |progress| {
                *last.lock().unwrap() = progress;
                if progress.bytes >= bytes {
                    cancel.cancel();
                }
            }
        })),
        ..options()
    };
    let ended = fetch(&support::net(), &request(server), folder, &options).await;
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
    let last = *last.lock().unwrap();
    let there = kept(folder).unwrap();
    assert_eq!((last.bytes, last.kept), (there.bytes, there.bytes));
    last
}

fn options() -> FetchOptions {
    FetchOptions {
        decryptor: Some(Arc::new(Flip)),
        ..FetchOptions::default()
    }
}

fn request(server: &Server) -> StreamRequest {
    // The server's port, and so the link, is another one each time.
    StreamRequest::new(server.url("/v/index.m3u8")).identity("the stream")
}

async fn whole(server: &Server, folder: &Path) -> Fetched {
    let fetched = fetch(&support::net(), &request(server), folder, &options()).await;
    fetched.unwrap()
}

fn read(fetched: &Fetched) -> Vec<Vec<u8>> {
    let pieces = fetched.segments.iter();
    pieces.map(|path| std::fs::read(path).unwrap()).collect()
}

fn pieces_asked(server: &Server) -> Vec<Request> {
    let all = server.requests().into_iter();
    all.filter(|request| request.path().ends_with(".ts"))
        .collect()
}

/// "Decrypts" by turning every bit.
#[derive(Debug)]
struct Flip;

impl Decryptor for Flip {
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move {
            let data = std::fs::read(piece.path)?;
            let plain: Vec<u8> = data.iter().map(|byte| !byte).collect();
            Ok(std::fs::write(piece.path, plain)?)
        })
    }
}

async fn three_pauses(kind: Kind, more: &str, name: &str) -> Vec<Vec<u8>> {
    let folder = support::folder(name);
    let share = Arc::new(AtomicUsize::new(200 * 1024));
    let server = server(kind, playlist(more), &share, 0).await;
    let mut had = 0;
    for pause in 1..=3 {
        server.forget();
        let want = (pause * 200 * 1024 * COUNT) as u64;
        let last = stopped_at(&server, &folder, want).await;
        assert_eq!((last.pieces_done, last.bytes), (0, want));
        // The size of the whole is known from the answers, and the pause
        // changes nothing about it.
        assert_eq!(last.total, Some((SIZE * COUNT) as u64));
        for request in pieces_asked(&server) {
            let expected = (had > 0).then_some((had, SIZE - 1));
            assert_eq!(request.range(), expected, "after pause {pause}");
        }
        had += 200 * 1024;
    }
    server.forget();
    share.store(0, Ordering::SeqCst);
    let fetched = whole(&server, &folder).await;
    let asked = pieces_asked(&server);
    assert_eq!(asked.len(), COUNT);
    assert!(asked.iter().all(|r| r.range() == Some((had, SIZE - 1))));
    let read = read(&fetched);
    std::fs::remove_dir_all(&folder).unwrap();
    read
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_is_stopped_three_times_asks_only_for_what_is_missing() {
    let sent: Vec<Vec<u8>> = (0..COUNT).map(segment).collect();
    for (kind, name) in [(Kind::Tagged, "tagged"), (Kind::Dated, "dated")] {
        assert!(three_pauses(kind, "", name).await == sent, "{name}");
    }
    // Encrypted bytes are kept as they came and decrypted at the end.
    let key = "#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n";
    let plain: Vec<Vec<u8>> = (sent.iter())
        .map(|data| data.iter().map(|byte| !byte).collect())
        .collect();
    assert!(three_pauses(Kind::Tagged, key, "encrypted").await == plain);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_cannot_send_the_rest_sends_the_piece_again() {
    for (kind, name) in [
        (Kind::Nameless, "nameless"),
        (Kind::Whole, "whole"),
        (Kind::Pretends, "pretends"),
    ] {
        let folder = support::folder(name);
        let share = Arc::new(AtomicUsize::new(300 * 1024));
        let server = server(kind, playlist(""), &share, 0).await;
        for _ in 0..3 {
            // What can't be gone on with is not said to be kept.
            let want = (300 * 1024 * COUNT) as u64;
            let last = stopped_at(&server, &folder, want).await;
            let is_kept = kind == Kind::Pretends;
            assert_eq!(last.bytes > 0, is_kept, "{name}");
            let left = std::fs::read_dir(&folder).unwrap().count();
            assert_eq!(left > 0, is_kept, "{name}");
        }
        share.store(0, Ordering::SeqCst);
        let fetched = whole(&server, &folder).await;
        let sent: Vec<Vec<u8>> = (0..COUNT).map(segment).collect();
        assert!(read(&fetched) == sent, "{name}");
        assert_eq!(fetched.bytes, (SIZE * COUNT) as u64);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_changed_in_the_meantime_starts_again() {
    for (kind, name) in [(Kind::Tagged, "changed"), (Kind::Pretends, "changed-whole")] {
        let folder = support::folder(name);
        let share = Arc::new(AtomicUsize::new(300 * 1024));
        let old = server(kind, playlist(""), &share, 0).await;
        stopped_at(&old, &folder, (300 * 1024 * COUNT) as u64).await;
        let new = server(kind, playlist(""), &Arc::default(), 1).await;
        let fetched = whole(&new, &folder).await;
        let sent: Vec<Vec<u8>> = (0..COUNT).map(|index| segment(index + 100)).collect();
        assert!(read(&fetched) == sent, "{name}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_breaks_is_gone_on_with_in_the_same_fetch() {
    let folder = support::folder("broken-line");
    let text = playlist("");
    let server = Server::start(move |request| {
        if request.path().ends_with(".m3u8") {
            return support::playlist(&text);
        }
        let index = support::segment_index(&request.target).unwrap();
        let reply = Reply::file(request, &segment(index))
            .header("ETag", "\"same\"")
            .header("Accept-Ranges", "bytes");
        match request.nth {
            0 => reply.cut_at(700 * 1024),
            _ => reply,
        }
    })
    .await;
    let options = FetchOptions {
        retry_delay: Duration::from_millis(1),
        ..options()
    };
    let fetched = fetch(&support::net(), &request(&server), &folder, &options).await;
    let sent: Vec<Vec<u8>> = (0..COUNT).map(segment).collect();
    assert!(read(&fetched.unwrap()) == sent);
    for index in 0..COUNT {
        let target = format!("/v/seg-{index}.ts");
        let asked = pieces_asked(&server).into_iter();
        let ranges: Vec<_> = asked
            .filter(|request| request.target == target)
            .map(|request| request.range())
            .collect();
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0], None);
        // The client may have seen the end of the connection before the last
        // bytes in front of it.
        let (first, last) = ranges[1].expect("the rest alone");
        assert!(first > 0 && first <= 700 * 1024, "{first}");
        assert_eq!(last, SIZE - 1);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_that_has_next_to_nothing_leaves_nothing() {
    let place = support::folder("next-to-nothing");
    let folder = place.join("show");
    let share = Arc::new(AtomicUsize::new(4000));
    let server = server(Kind::Tagged, playlist(""), &share, 0).await;
    let last = stopped_at(&server, &folder, 4000 * COUNT as u64).await;
    assert_eq!((last.bytes, last.kept), (0, 0));
    // The size of the stream is still known.
    assert_eq!(last.total, Some((SIZE * COUNT) as u64));
    assert!(!folder.exists());
    assert_eq!(kept(&folder).unwrap(), Kept::default());
    std::fs::remove_dir_all(&place).unwrap();
}
