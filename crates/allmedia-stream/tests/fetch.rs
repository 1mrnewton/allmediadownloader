//! `fetch` against a local server: whole streams, byte-exact.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use allmedia_stream::{
    BoxFuture, Container, FetchOptions, Progress, ProgressFn, StreamError, StreamRequest, Throttle,
    fetch,
};
use support::{Reply, Server, Vod, bytes, mp4_box, playlist, segment_index};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forty_ts_segments_arrive_byte_exact_in_order_six_at_a_time() {
    let vod = Arc::new(Vod::ts(40));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        // Each answer is held a little, so requests overlap whenever the
        // fetch lets them.
        move |request| vod.reply(request).delay(Duration::from_millis(15))
    })
    .await;
    let folder = support::folder("forty");

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &FetchOptions::default(),
    )
    .await
    .unwrap();

    assert_eq!(fetched.init, None);
    assert_eq!(fetched.segments.len(), 40);
    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(
            std::fs::read(path).unwrap(),
            vod.segments[index],
            "segment {index}"
        );
        assert!(path.starts_with(&folder));
    }
    assert_eq!(fetched.container, Container::MpegTs);
    assert_eq!(fetched.duration, Duration::from_secs(160));
    assert!(fetched.discontinuities.is_empty());
    let size: usize = vod.segments.iter().map(Vec::len).sum();
    assert_eq!(fetched.bytes, size as u64);

    // The server's side: the playlist once, every segment once, and never
    // more than six requests at the same moment.
    let targets = server.targets();
    assert_eq!(targets.len(), 41);
    assert_eq!(targets[0], "/v/index.m3u8");
    let asked: HashSet<usize> = targets[1..]
        .iter()
        .map(|target| segment_index(target).unwrap())
        .collect();
    assert_eq!(asked.len(), 40);
    assert!(
        server.max_active() <= 6,
        "{} at once, the limit is 6",
        server.max_active()
    );
    assert!(server.max_active() > 1, "the segments came one by one");

    // Nothing is left behind but the pieces, the lock file and the state file.
    let mut names: Vec<String> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 42);
    assert_eq!(names[0], "seg-000000.ts");
    assert_eq!(names[40..], ["stream.lock", "stream.state"]);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_number_at_once_is_the_callers_choice() {
    for parallel in [1, 2] {
        let vod = Arc::new(Vod::ts(12));
        let server = Server::start({
            let vod = Arc::clone(&vod);
            // Long enough for two to meet, on a busy machine too.
            move |request| vod.reply(request).delay(Duration::from_millis(50))
        })
        .await;
        let folder = support::folder(&format!("parallel-{parallel}"));
        let options = FetchOptions {
            parallel,
            ..FetchOptions::default()
        };
        let fetched = fetch(
            &support::net(),
            &StreamRequest::new(server.url("/v/index.m3u8")),
            &folder,
            &options,
        )
        .await
        .unwrap();
        assert_eq!(fetched.segments.len(), 12);
        assert_eq!(server.max_active(), parallel);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

/// A fragmented-MP4 stream: an initialization section and four fragments,
/// with a discontinuity before the third.
struct Fmp4 {
    init: Vec<u8>,
    fragments: Vec<Vec<u8>>,
}

impl Fmp4 {
    fn new() -> Self {
        Self {
            init: mp4_box(b"ftyp", 100, 700),
            fragments: (0..4)
                .map(|index| mp4_box(b"moof", index, 900 + 100 * index))
                .collect(),
        }
    }
}

const FMP4_PLAYLIST: &str = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
    #EXT-X-MAP:URI=\"init.mp4\"\n\
    #EXTINF:4.0,\nfrag-0.m4s\n\
    #EXTINF:4.0,\nfrag-1.m4s\n\
    #EXT-X-DISCONTINUITY\n\
    #EXTINF:4.0,\nfrag-2.m4s\n\
    #EXTINF:1.5,\nfrag-3.m4s\n\
    #EXT-X-ENDLIST\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fragmented_mp4_playlist_returns_its_init_piece_and_segments() {
    let stream = Arc::new(Fmp4::new());
    let server = Server::start({
        let stream = Arc::clone(&stream);
        move |request| match request.path() {
            "/f/index.m3u8" => playlist(FMP4_PLAYLIST),
            "/f/init.mp4" => Reply::ok(stream.init.clone()),
            path => {
                let index = path
                    .strip_prefix("/f/frag-")
                    .and_then(|rest| rest.strip_suffix(".m4s"))
                    .and_then(|number| number.parse::<usize>().ok());
                match index.and_then(|index| stream.fragments.get(index)) {
                    Some(fragment) => Reply::ok(fragment.clone()),
                    None => Reply::status(404),
                }
            }
        }
    })
    .await;
    let folder = support::folder("fmp4");

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/f/index.m3u8")),
        &folder,
        &FetchOptions::default(),
    )
    .await
    .unwrap();

    let init = fetched.init.as_ref().expect("an initialization section");
    assert_eq!(init.file_name().unwrap(), "init.mp4");
    assert_eq!(std::fs::read(init).unwrap(), stream.init);
    assert_eq!(fetched.segments.len(), 4);
    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(std::fs::read(path).unwrap(), stream.fragments[index]);
    }
    assert_eq!(fetched.container, Container::FragmentedMp4);
    assert_eq!(fetched.duration, Duration::from_millis(13_500));
    assert_eq!(fetched.discontinuities, [2]);
    // The section is shared by every segment and asked for once.
    assert_eq!(server.hits("/f/init.mp4"), 1);
    assert_eq!(server.targets().len(), 6);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_byte_range_playlist_over_one_file_is_fetched_with_range_requests() {
    // One file: an initialization section of 600 bytes, then five segments
    // of different lengths, back to back.
    let lengths = [1000usize, 1500, 700, 1200, 900];
    let mut file = mp4_box(b"ftyp", 7, 600);
    let mut spans = vec![(0usize, 600usize)];
    for (index, length) in lengths.iter().enumerate() {
        spans.push((file.len(), *length));
        file.extend(mp4_box(b"moof", index, *length));
    }
    let file = Arc::new(file);

    // The first segment writes its offset; the rest carry on where the one
    // before ended, as the format allows.
    let mut text = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-MAP:URI=\"all.mp4\",BYTERANGE=\"600@0\"\n",
    );
    for (index, length) in lengths.iter().enumerate() {
        let range = if index == 0 {
            format!("{length}@600")
        } else {
            length.to_string()
        };
        text.push_str(&format!("#EXTINF:4,\n#EXT-X-BYTERANGE:{range}\nall.mp4\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");

    let server = Server::start({
        let file = Arc::clone(&file);
        move |request| match request.path() {
            "/r/index.m3u8" => playlist(&text),
            "/r/all.mp4" => Reply::file(request, &file),
            _ => Reply::status(404),
        }
    })
    .await;
    let folder = support::folder("ranges");

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/r/index.m3u8")),
        &folder,
        &FetchOptions::default(),
    )
    .await
    .unwrap();

    // Byte-exact pieces, in playback order.
    let (offset, length) = spans[0];
    assert_eq!(
        std::fs::read(fetched.init.as_ref().unwrap()).unwrap(),
        file[offset..offset + length]
    );
    assert_eq!(fetched.segments.len(), 5);
    for (index, path) in fetched.segments.iter().enumerate() {
        let (offset, length) = spans[index + 1];
        assert_eq!(
            std::fs::read(path).unwrap(),
            file[offset..offset + length],
            "segment {index}"
        );
    }
    assert_eq!(fetched.container, Container::FragmentedMp4);
    assert_eq!(fetched.bytes, file.len() as u64);

    // The server's side: one ranged request per piece, each for exactly
    // its bytes, and for the bytes as they are (no compression).
    let requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.path() == "/r/all.mp4")
        .collect();
    assert_eq!(requests.len(), 6);
    let mut asked: Vec<String> = requests
        .iter()
        .map(|request| request.header("range").unwrap().to_owned())
        .collect();
    asked.sort();
    let mut wanted: Vec<String> = spans
        .iter()
        .map(|(offset, length)| format!("bytes={offset}-{}", offset + length - 1))
        .collect();
    wanted.sort();
    assert_eq!(asked, wanted);
    for request in &requests {
        assert_eq!(request.header("accept-encoding"), Some("identity"));
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[derive(Debug, Default)]
struct CountingThrottle {
    bytes: AtomicU64,
}

impl Throttle for CountingThrottle {
    fn consume(&self, bytes: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.bytes.fetch_add(bytes, Ordering::SeqCst);
            tokio::task::yield_now().await;
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn progress_counts_pieces_and_bytes_and_the_throttle_sees_every_byte() {
    let vod = Arc::new(Vod::ts(10));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| vod.reply(request)
    })
    .await;
    let folder = support::folder("progress");
    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let throttle = Arc::new(CountingThrottle::default());
    let options = FetchOptions {
        progress: Some(ProgressFn::new({
            let seen = Arc::clone(&seen);
            move |progress| seen.lock().unwrap().push(progress)
        })),
        throttle: Some(Arc::clone(&throttle) as Arc<dyn Throttle>),
        ..FetchOptions::default()
    };

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options,
    )
    .await
    .unwrap();

    let seen = seen.lock().unwrap();
    let first = seen.first().unwrap();
    assert_eq!(
        *first,
        Progress {
            pieces_done: 0,
            pieces_total: 10,
            estimated: true,
            active: first.active,
            ..Progress::default()
        }
    );
    let last = seen.last().unwrap();
    assert_eq!(
        *last,
        Progress {
            pieces_done: 10,
            pieces_total: 10,
            bytes: fetched.bytes,
            kept: fetched.bytes,
            total: Some(fetched.bytes),
            ..Progress::default()
        }
    );
    assert!(
        seen.windows(2)
            .all(|pair| pair[0].pieces_done <= pair[1].pieces_done),
        "pieces done never steps back"
    );
    // Every piece is its own event.
    let counts: HashSet<usize> = seen.iter().map(|progress| progress.pieces_done).collect();
    assert_eq!(counts.len(), 11);
    // The playlist comes over the same line.
    assert_eq!(
        throttle.bytes.load(Ordering::SeqCst),
        fetched.bytes + vod.playlist.len() as u64
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_headers_go_with_every_piece_and_links_follow_a_redirected_playlist() {
    let vod = Arc::new(Vod::ts(3));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| match request.path() {
            "/old/index.m3u8" => Reply::redirect("/new/index.m3u8"),
            path if path.starts_with("/new/") => vod.reply(request),
            _ => Reply::status(404),
        }
    })
    .await;
    let folder = support::folder("headers");
    let request = StreamRequest::new(server.url("/old/index.m3u8"))
        .header("Referer", "https://site.example/watch")
        .header("Cookie", "session=1");

    let fetched = fetch(&support::net(), &request, &folder, &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(fetched.segments.len(), 3);

    let requests = server.requests();
    let pieces: Vec<_> = requests
        .iter()
        .filter(|request| request.path().ends_with(".ts"))
        .collect();
    assert_eq!(pieces.len(), 3);
    for piece in pieces {
        // Resolved against where the playlist really was.
        assert!(piece.path().starts_with("/new/seg-"));
        assert_eq!(piece.header("referer"), Some("https://site.example/watch"));
        // The same host as the link the caller gave: the cookie goes along.
        assert_eq!(piece.header("cookie"), Some("session=1"));
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn a_master_playlist_is_not_fetched() {
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\n360p/index.m3u8\n";
    let server = Server::start(move |_| playlist(master)).await;
    let folder = support::folder("master");
    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/master.m3u8")),
        &folder,
        &FetchOptions::default(),
    )
    .await;
    assert!(matches!(result, Err(StreamError::NotMediaPlaylist)));
    assert_eq!(server.targets(), ["/master.m3u8"]);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_that_are_neither_ts_nor_mp4_are_fetched_and_called_unknown() {
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
        #EXTINF:4,\na.aac\n#EXTINF:4,\nb.aac\n#EXT-X-ENDLIST\n";
    let server = Server::start(move |request| match request.path() {
        "/a/index.m3u8" => playlist(text),
        "/a/a.aac" => Reply::ok(bytes(1, 300)),
        "/a/b.aac" => Reply::ok(bytes(2, 300)),
        _ => Reply::status(404),
    })
    .await;
    let folder = support::folder("unknown");
    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/a/index.m3u8")),
        &folder,
        &FetchOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(fetched.container, Container::Unknown);
    assert_eq!(std::fs::read(&fetched.segments[1]).unwrap(), bytes(2, 300));
    assert_eq!(
        fetched.segments[0].file_name().unwrap(),
        "seg-000000.aac",
        "the link's extension is kept"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}
