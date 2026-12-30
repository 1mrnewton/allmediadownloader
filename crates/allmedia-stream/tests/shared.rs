//! What a fetch shares with others: the speed limit, the connections and the
//! disk. And what a process that was killed leaves behind.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_hls as _;
use allmedia_stream::{
    BoxFuture, Cancel, Connections, FetchOptions, NoRoom, ProgressFn, Room, StreamError,
    StreamRequest, Throttle, fetch, kept,
};
use support::{Reply, Server, Vod, bytes};
use tokio::sync::watch;

/// Bytes per tick of the test's clock.
const RATE: u64 = 10_000;
const BURST: u64 = 2_500;

/// A speed limit whose clock the test moves.
#[derive(Debug)]
struct Limit {
    ticks: watch::Sender<u64>,
    booked: AtomicU64,
}

impl Limit {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ticks: watch::Sender::new(0),
            booked: AtomicU64::new(0),
        })
    }

    /// What may have passed by now.
    fn allowed(&self) -> u64 {
        BURST + *self.ticks.borrow() * RATE
    }
}

impl Throttle for Limit {
    fn consume(&self, bytes: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mark = self.booked.fetch_add(bytes, Ordering::SeqCst) + bytes;
            let mut ticks = self.ticks.subscribe();
            let there = ticks.wait_for(|ticks| BURST + ticks * RATE >= mark);
            there.await.expect("the limit is there");
        })
    }
}

/// The sizes of the files in `folder` that hold pieces.
fn on_disk(folder: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let files = entries.flatten().filter(|entry| {
        let name = entry.file_name().into_string().unwrap();
        name.starts_with("seg-")
    });
    files
        .filter_map(|file| Some(file.metadata().ok()?.len()))
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_never_has_more_than_the_limit_lets_through() {
    const SEGMENTS: usize = 8;
    const SIZE: usize = 60_000;
    let text = (0..SEGMENTS).fold("#EXTM3U\n#EXT-X-TARGETDURATION:4\n".to_owned(), |all, n| {
        all + &format!("#EXTINF:4,\nseg-{n}.ts\n")
    }) + "#EXT-X-ENDLIST\n";
    let list = text.len() as u64;
    let server = Server::start(
        move |request| match support::segment_index(&request.target) {
            Some(index) => Reply::ok(bytes(index, SIZE)),
            None => support::playlist(&text),
        },
    )
    .await;
    let folder = support::folder("limit");
    let limit = Limit::new();
    let most = Arc::new(AtomicU64::new(0));
    let options = FetchOptions {
        throttle: Some(limit.clone()),
        progress: Some(ProgressFn::new({
            let (limit, most) = (limit.clone(), most.clone());
            move |progress| {
                // The clock only goes on, so it is read after the bytes. The
                // playlist has come as well.
                let had = progress.bytes + list;
                assert!(had <= limit.allowed(), "{had} of {}", limit.allowed());
                most.fetch_max(progress.bytes, Ordering::SeqCst);
            }
        })),
        ..FetchOptions::default()
    };
    let (net, request) = (
        support::net(),
        StreamRequest::new(server.url("/v/index.m3u8")),
    );
    let fetching = fetch(&net, &request, &folder, &options);
    let mut fetching = std::pin::pin!(fetching);
    let fetched = loop {
        tokio::select! {
            ended = &mut fetching => break ended.unwrap(),
            () = tokio::time::sleep(Duration::from_millis(3)) => {
                // Nothing that has not been let through is on disk either.
                let there = on_disk(&folder) + list;
                assert!(there <= limit.allowed(), "{there} of {}", limit.allowed());
                limit.ticks.send_modify(|ticks| *ticks += 1);
            }
        }
    };
    let all = (SEGMENTS * SIZE) as u64;
    assert_eq!((fetched.bytes, most.load(Ordering::SeqCst)), (all, all));
    // Everything was accounted for, once.
    assert_eq!(limit.booked.load(Ordering::SeqCst), all + list);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_asked_for_while_others_have_used_up_the_limit() {
    let vod = Arc::new(Vod::ts(3));
    let server = Server::start(move |request| vod.reply(request)).await;
    let folder = support::folder("owing");
    let limit = Limit::new();
    limit.booked.store(BURST + RATE, Ordering::SeqCst);
    let options = FetchOptions {
        throttle: Some(limit.clone()),
        ..FetchOptions::default()
    };
    let (net, request) = (
        support::net(),
        StreamRequest::new(server.url("/v/index.m3u8")),
    );
    let fetching = fetch(&net, &request, &folder, &options);
    let mut fetching = std::pin::pin!(fetching);
    let early = tokio::time::timeout(Duration::from_millis(50), &mut fetching).await;
    assert!(early.is_err());
    assert_eq!(server.requests().len(), 0);
    limit.ticks.send_replace(1000);
    fetching.await.unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_fetches_share_the_connections_they_are_given() {
    let vod = Arc::new(Vod::ts(12));
    let server = Server::start(move |request| {
        // Long enough for others to come beside it.
        vod.reply(request).delay(Duration::from_millis(5))
    })
    .await;
    let place = support::folder("connections");
    for most in [1, 2, 5] {
        server.forget();
        let options = FetchOptions {
            parallel: 8,
            connections: Some(Connections::new(most)),
            ..FetchOptions::default()
        };
        let net = support::net();
        let part = |name: &str| {
            let link = server.url(&format!("/{name}/index.m3u8"));
            let folder = place.join(format!("{most}-{name}"));
            let (net, options) = (net.clone(), options.clone());
            async move { fetch(&net, &StreamRequest::new(link), &folder, &options).await }
        };
        let (video, audio) = tokio::join!(part("video"), part("audio"));
        assert_eq!(video.unwrap().segments.len(), 12);
        assert_eq!(audio.unwrap().segments.len(), 12);
        let seen = server.max_active();
        assert!(seen <= most, "{seen} at a time, {most} allowed");
    }
    std::fs::remove_dir_all(&place).unwrap();
}

/// A disk of a fixed size with nothing else on it.
#[derive(Debug, Default)]
struct Disk {
    size: u64,
    asked: Mutex<Vec<(u64, u64)>>,
}

impl Room for Disk {
    fn check(&self, total: u64, there: u64) -> BoxFuture<'_, Result<(), NoRoom>> {
        self.asked.lock().unwrap().push((total, there));
        let (needed, free) = (total - there, self.size.saturating_sub(there));
        Box::pin(std::future::ready(if needed > free {
            Err(NoRoom { needed, free })
        } else {
            Ok(())
        }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_cannot_fit_is_refused_before_its_first_piece() {
    let vod = Arc::new(Vod::ts(20));
    let server = Server::start(move |request| vod.reply(request)).await;
    let place = support::folder("no-room");
    let folder = place.join("show");
    let disk = Arc::new(Disk {
        size: 100_000,
        ..Disk::default()
    });
    let options = FetchOptions {
        room: Some(disk.clone()),
        // 80 seconds, of which half is taken to be sure.
        bandwidth: Some(8 * 10_000),
        ..FetchOptions::default()
    };
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let ended = fetch(&support::net(), &request, &folder, &options).await;
    let Err(StreamError::NoRoom { needed, free }) = ended else {
        panic!("{ended:?}");
    };
    assert_eq!((needed, free), (400_000, 100_000));
    assert_eq!(server.targets(), ["/v/index.m3u8"]);
    assert!(!folder.exists());
    std::fs::remove_dir_all(&place).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_disk_is_asked_again_when_the_stream_turns_out_larger() {
    const MIB: usize = 1024 * 1024;
    let text = (0..12).fold("#EXTM3U\n#EXT-X-TARGETDURATION:4\n".to_owned(), |all, n| {
        all + &format!("#EXTINF:4,\nseg-{n}.ts\n")
    }) + "#EXT-X-ENDLIST\n";
    let server = Server::start(
        move |request| match support::segment_index(&request.target) {
            // It says little of itself, and its files are much larger.
            Some(index) => Reply::ok(bytes(index, MIB)),
            None => support::playlist(&text),
        },
    )
    .await;
    let folder = support::folder("grows");
    let disk = Arc::new(Disk {
        size: 8 * MIB as u64,
        ..Disk::default()
    });
    let options = FetchOptions {
        parallel: 1,
        room: Some(disk.clone()),
        bandwidth: Some(8 * 1000),
        ..FetchOptions::default()
    };
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let ended = fetch(&support::net(), &request, &folder, &options).await;
    assert!(
        matches!(ended, Err(StreamError::NoRoom { .. })),
        "{ended:?}"
    );
    let asked = disk.asked.lock().unwrap();
    assert_eq!(asked[0], (24_000, 0));
    assert!(asked.len() > 1);
    // Long before the disk is full.
    let there = kept(&folder).unwrap();
    assert!(there.bytes < 6 * MIB as u64, "{there:?}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A copy of what `folder` holds at this moment: what a process that is killed
/// now would leave.
fn copy_of(folder: &Path, name: &str) -> PathBuf {
    let copy = support::folder(name);
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), copy.join(entry.file_name())).unwrap();
    }
    copy
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_killed_process_leaves_is_counted_and_used() {
    let vod = Arc::new(Vod::ts(10));
    let held = Arc::new(AtomicUsize::new(6));
    let server = Server::start({
        let (vod, held) = (vod.clone(), held.clone());
        move |request| {
            let reply = vod.reply(request);
            match support::segment_index(&request.target) {
                Some(index) if index >= held.load(Ordering::SeqCst) => {
                    reply.cut_at(100).linger(Duration::from_secs(3600))
                }
                _ => reply,
            }
        }
    })
    .await;
    let folder = support::folder("killed");
    let cancel = Cancel::new();
    let (six, mut is_six) = watch::channel(false);
    let options = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new(move |progress| {
            if progress.pieces_done == 6 {
                six.send_replace(true);
            }
        })),
        ..FetchOptions::default()
    };
    let (net, request) = (
        support::net(),
        StreamRequest::new(server.url("/v/index.m3u8")),
    );
    let (ended, copy) = tokio::join!(fetch(&net, &request, &folder, &options), async {
        is_six.wait_for(|six| *six).await.unwrap();
        let copy = copy_of(&folder, "killed-copy");
        cancel.cancel();
        copy
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");

    let there = kept(&copy).unwrap();
    let size: usize = vod.segments[..6].iter().map(Vec::len).sum();
    assert_eq!((there.pieces, there.bytes), (6, size as u64));
    server.forget();
    held.store(10, Ordering::SeqCst);
    let fetched = fetch(&net, &request, &copy, &FetchOptions::default()).await;
    assert_eq!(fetched.unwrap().segments.len(), 10);
    let mut asked: Vec<usize> = (server.targets().iter())
        .filter_map(|target| support::segment_index(target))
        .collect();
    asked.sort();
    assert_eq!(asked, [6, 7, 8, 9]);
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::remove_dir_all(&copy).unwrap();
}
