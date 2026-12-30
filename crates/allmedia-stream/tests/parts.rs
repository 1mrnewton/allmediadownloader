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
use tokio::sync::watch;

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

/// What a process leaves that is killed once every piece was noted `times`.
/// The list goes first: files only grow.
async fn killed_after(server: &Server, folder: &Path, times: usize, copy: &Path) {
    let cancel = Cancel::new();
    let options = FetchOptions {
        cancel: cancel.clone(),
        sync_every: Duration::ZERO,
        ..options()
    };
    let is_noted = || {
        let list = std::fs::read_to_string(folder.join("stream.parts")).unwrap_or_default();
        (0..COUNT).all(|index| list.matches(&format!("seg-{index:06}.ts ")).count() >= times)
    };
    let (net, request) = (support::net(), request(server));
    let (ended, ()) = tokio::join!(fetch(&net, &request, folder, &options), async {
        while !is_noted() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let names = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
        names.sort_by_key(|name| name != "stream.parts");
        for name in names {
            std::fs::copy(folder.join(&name), copy.join(&name)).unwrap();
        }
        cancel.cancel();
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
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
                assert!(progress.kept <= progress.bytes, "{progress:?}");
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

/// A stream of one piece, from a server that sends the whole of it cut off at
/// 700,000 bytes with these headers, and from then on parts of `later` without
/// a word about what file that is. It takes no notice of `If-Range`. Returns
/// what the second fetch made of it, and the ranges it asked for.
async fn joined_with(
    name: &str,
    first: Vec<u8>,
    says: &'static [(&'static str, &'static str)],
    later: Vec<u8>,
) -> (Vec<u8>, Vec<Option<(usize, usize)>>) {
    const TEXT: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg-0.ts\n#EXT-X-ENDLIST\n";
    let folder = support::folder(name);
    let old = Server::start(move |request| {
        if request.path().ends_with(".m3u8") {
            return support::playlist(TEXT);
        }
        let reply = Reply::ok(first.clone()).header("Accept-Ranges", "bytes");
        let says = says.iter();
        let reply = says.fold(reply, |reply, (name, value)| reply.header(name, value));
        reply.cut_at(700_000).linger(FOREVER)
    })
    .await;
    let last = stopped_at(&old, &folder, 700_000).await;
    assert_eq!(last.bytes, 700_000);
    let new = Server::start(move |request| {
        if request.path().ends_with(".m3u8") {
            return support::playlist(TEXT);
        }
        Reply::file(request, &later)
    })
    .await;
    let fetched = whole(&new, &folder).await;
    let asked = pieces_asked(&new).iter().map(Request::range).collect();
    let made = read(&fetched).remove(0);
    std::fs::remove_dir_all(&folder).unwrap();
    (made, asked)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_files_are_never_joined_by_a_server_that_does_not_know_if_range() {
    let (old, other) = (bytes(1, 1_000_000), bytes(2, 1_000_000));
    let longer = bytes(3, 1_500_000);
    let rest = Some((700_000, 999_999));
    let tag: &[_] = &[("ETag", "\"old\"")];
    let date: &[_] = &[("Last-Modified", DATE)];
    // The size alone tells.
    for (says, name) in [(tag, "longer-tag"), (date, "longer-date")] {
        let (made, asked) = joined_with(name, old.clone(), says, longer.clone()).await;
        assert!(made == longer, "{name}");
        assert_eq!(asked, [rest, None], "{name}");
    }
    // An answer without the tag that the server has for the file.
    let (made, asked) = joined_with("no-tag", old.clone(), tag, other.clone()).await;
    assert!(made == other);
    assert_eq!(asked, [rest, None]);
    // The date may be left out: the size has to do.
    let (made, asked) = joined_with("no-date", old.clone(), date, old.clone()).await;
    assert!(made == old);
    assert_eq!(asked, [rest]);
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
async fn a_process_that_is_killed_in_the_middle_of_its_pieces_loses_little() {
    let sent: Vec<Vec<u8>> = (0..COUNT).map(segment).collect();
    let (folder, copy) = (support::folder("cut"), support::folder("cut-copy"));
    let share = Arc::new(AtomicUsize::new(300 * 1024));
    let server = server(Kind::Tagged, playlist(""), &share, 0).await;
    killed_after(&server, &folder, 1, &copy).await;

    // Twice: what the second run goes on with, it loses as little of.
    let again = support::folder("cut-again");
    let had = kept(&copy).unwrap();
    assert_eq!(had.pieces, 0);
    assert!(had.bytes > 0, "{had:?}");
    server.forget();
    // Once in the list it begins with, and once more.
    killed_after(&server, &copy, 2, &again).await;
    let starts = |server: &Server| -> u64 {
        let asked = pieces_asked(server);
        assert_eq!(asked.len(), COUNT);
        let start = |request: &Request| request.range().expect("the rest alone").0 as u64;
        asked.iter().map(start).sum()
    };
    assert_eq!(starts(&server), had.bytes);

    let more = kept(&again).unwrap();
    assert!(more.bytes > had.bytes, "{more:?} after {had:?}");
    server.forget();
    share.store(0, Ordering::SeqCst);
    let fetched = whole(&server, &again).await;
    assert_eq!(starts(&server), more.bytes);
    assert!(read(&fetched) == sent);
    assert!(!again.join("stream.parts").exists());
    for folder in [folder, copy, again] {
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_noted_of_a_piece_does_not_count_once_it_starts_again() {
    let (folder, copy) = (support::folder("anew"), support::folder("anew-copy"));
    let much = Arc::new(AtomicUsize::new(300 * 1024));
    let old = server(Kind::Tagged, playlist(""), &much, 0).await;
    stopped_at(&old, &folder, (300 * 1024 * COUNT) as u64).await;

    // Other files under the same names. More of them comes than was there of
    // the old ones, and the process ends before any of it is noted.
    let share = Arc::new(AtomicUsize::new(900 * 1024));
    let new = server(Kind::Tagged, playlist(""), &share, 1).await;
    let cancel = Cancel::new();
    let (there, mut is_there) = watch::channel(false);
    let options = FetchOptions {
        cancel: cancel.clone(),
        sync_every: FOREVER,
        progress: Some(ProgressFn::new(move |progress| {
            if progress.bytes == (900 * 1024 * COUNT) as u64 {
                there.send_replace(true);
            }
        })),
        ..options()
    };
    let (net, request) = (support::net(), request(&new));
    let (ended, ()) = tokio::join!(fetch(&net, &request, &folder, &options), async {
        is_there.wait_for(|there| *there).await.unwrap();
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
        }
        cancel.cancel();
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
    assert!(copy.join("seg-000000.ts.part").exists());
    assert_eq!(kept(&copy).unwrap(), Kept::default());
    for folder in [folder, copy] {
        let _ = std::fs::remove_dir_all(&folder);
    }
}

/// Writes the first bytes of what it is to make, and gets no further.
#[derive(Debug)]
struct Stuck(watch::Sender<usize>);

impl Decryptor for Stuck {
    fn decrypt<'a>(
        &'a self,
        piece: EncryptedPiece<'a>,
    ) -> BoxFuture<'a, Result<(), Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move {
            let mut data = std::fs::read(piece.path)?;
            data[..1000].fill(0);
            std::fs::write(piece.path, data)?;
            self.0.send_modify(|begun| *begun += 1);
            std::future::pending().await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_noted_of_a_piece_does_not_count_once_it_is_decrypted() {
    let (folder, copy) = (support::folder("half-plain"), support::folder("half-copy"));
    let text = playlist("#EXT-X-KEY:METHOD=AES-128,URI=\"key\",IV=0x01\n");
    let server = server(Kind::Tagged, text, &Arc::default(), 0).await;
    let cancel = Cancel::new();
    let (begun, mut has_begun) = watch::channel(0);
    let options = FetchOptions {
        cancel: cancel.clone(),
        sync_every: Duration::ZERO,
        decryptor: Some(Arc::new(Stuck(begun))),
        ..FetchOptions::default()
    };
    let (net, request) = (support::net(), request(&server));
    let (ended, ()) = tokio::join!(fetch(&net, &request, &folder, &options), async {
        has_begun.wait_for(|begun| *begun == COUNT).await.unwrap();
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
        }
        cancel.cancel();
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
    let list = std::fs::read_to_string(copy.join("stream.parts")).unwrap();
    assert!(list.contains("seg-000000.ts "), "{list}");
    assert!(copy.join("seg-000000.ts.part").exists());
    assert_eq!(kept(&copy).unwrap(), Kept::default());
    for folder in [folder, copy] {
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_initialization_section_alone_is_not_worth_keeping() {
    let place = support::folder("init-alone");
    let folder = place.join("show");
    let text = playlist("#EXT-X-MAP:URI=\"init.mp4\"\n");
    let server = Server::start(move |request| match request.path() {
        path if path.ends_with(".m3u8") => support::playlist(&text),
        path if path.ends_with("init.mp4") => Reply::ok(bytes(77, 800)),
        _ => Reply::ok(segment(0)).cut_at(0).linger(FOREVER),
    })
    .await;
    let last = stopped_at(&server, &folder, 800).await;
    assert_eq!((last.pieces_done, last.bytes, last.kept), (0, 0, 0));
    assert!(!folder.exists());
    std::fs::remove_dir_all(&place).unwrap();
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

/// Each run brings 40 KiB of each of the three pieces, as at a slow limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ten_short_runs_lose_nothing() {
    const STEP: usize = 40 * 1024;
    let folder = support::folder("short-runs");
    let share = Arc::new(AtomicUsize::new(STEP));
    let server = server(Kind::Tagged, playlist(""), &share, 0).await;
    for run in 1..=10 {
        let want = (run * STEP * COUNT) as u64;
        let last = stopped_at(&server, &folder, want).await;
        assert_eq!((last.bytes, last.kept), (want, want), "run {run}");
    }
    let sent = pieces_asked(&server).len() * STEP;
    server.forget();
    share.store(0, Ordering::SeqCst);
    let made = read(&whole(&server, &folder).await);
    assert!(made == (0..COUNT).map(segment).collect::<Vec<_>>());
    let rest = pieces_asked(&server);
    let rest = rest.iter().map(|request| match request.range() {
        Some((from, to)) => to + 1 - from,
        None => SIZE,
    });
    // No byte came twice.
    assert_eq!(sent + rest.sum::<usize>(), SIZE * COUNT);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A killed process notes less than a stopped one would keep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_that_goes_on_keeps_the_smallest_step() {
    let folder = support::folder("small-step");
    let copy = support::folder("small-step-copy");
    let share = Arc::new(AtomicUsize::new(6000));
    let server = server(Kind::Tagged, playlist(""), &share, 0).await;
    killed_after(&server, &folder, 1, &copy).await;
    let noted = kept(&copy).unwrap().bytes;
    assert!(noted > 0 && noted <= 18_000, "{noted}");
    let last = stopped_at(&server, &copy, noted + 3 * 6000).await;
    assert_eq!(last.kept, noted + 3 * 6000);
    std::fs::remove_dir_all(&folder).ok();
    std::fs::remove_dir_all(&copy).unwrap();
}
