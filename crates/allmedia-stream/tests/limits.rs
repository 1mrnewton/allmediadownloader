//! Hostile input: playlists and servers that try to make a fetch use more
//! memory, disk or requests than it should.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use allmedia_net::{
    HopHeaders,
    header::{COOKIE, HeaderMap},
};
use allmedia_stream::{
    BoxFuture, FetchOptions, Fetched, Limits, PieceError, PieceId, Plan, StreamError,
    StreamRequest, Throttle, fetch, plan,
};
use support::{Length, Reply, Server, Vod, bytes, playlist};
use tokio::sync::Notify;

/// The size of the largest file in `folder`, and of all of them together.
fn disk_use(folder: &Path) -> (u64, u64) {
    let sizes: Vec<u64> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .collect();
    (sizes.iter().copied().max().unwrap_or(0), sizes.iter().sum())
}

/// Segment 1 was refused, and nothing of it is in `folder`. One beside it can
/// have had its last byte in the moment the fetch ended, and only its name was
/// missing. That one is kept as it is, and is not asked for again.
#[track_caller]
fn assert_nothing_refused_stays(folder: &Path, size_of: impl Fn(usize) -> u64) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let Some(number) = name.strip_prefix("seg-") else {
            continue;
        };
        let index: usize = number.split('.').next().unwrap().parse().unwrap();
        assert_ne!(index, 1, "{name}");
        assert_eq!(entry.metadata().unwrap().len(), size_of(index), "{name}");
    }
}

async fn fetch_from(
    server: &Server,
    folder: &Path,
    limits: Limits,
) -> Result<Fetched, StreamError> {
    let options = FetchOptions {
        limits,
        retry_delay: Duration::from_millis(5),
        ..FetchOptions::default()
    };
    fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        folder,
        &options,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_with_more_segments_than_the_limit_is_refused() {
    let vod = Arc::new(Vod::ts(51));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| vod.reply(request)
    })
    .await;
    let folder = support::folder("too-many");
    let limits = Limits {
        max_segments: 50,
        ..Limits::default()
    };

    let result = fetch_from(&server, &folder, limits).await;
    assert!(
        matches!(result, Err(StreamError::TooManySegments { limit: 50 })),
        "{result:?}"
    );
    // Not one piece was asked for, and nothing was written.
    assert_eq!(server.targets(), ["/v/index.m3u8"]);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

    // One fewer is within the limit.
    let limits = Limits {
        max_segments: 51,
        ..Limits::default()
    };
    assert_eq!(
        fetch_from(&server, &folder, limits)
            .await
            .unwrap()
            .segments
            .len(),
        51
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_with_a_million_segments_is_refused_by_the_default_limits() {
    // Sixteen megabytes of playlist: under the default bound on its size,
    // ten times over the default bound on its segments.
    let mut text = String::with_capacity(16_100_000);
    text.push_str("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
    for _ in 0..1_000_000 {
        text.push_str("#EXTINF:1,\ns.ts\n");
    }
    text.push_str("#EXT-X-ENDLIST\n");
    let text = Arc::new(text);
    let server = Server::start({
        let text = Arc::clone(&text);
        move |request| match request.path() {
            "/v/index.m3u8" => playlist(&text),
            _ => Reply::ok(bytes(1, 100)),
        }
    })
    .await;
    let folder = support::folder("million");

    let result = fetch_from(&server, &folder, Limits::default()).await;
    assert!(
        matches!(result, Err(StreamError::TooManySegments { limit: 100_000 })),
        "{result:?}"
    );
    assert_eq!(server.targets(), ["/v/index.m3u8"]);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_that_never_ends_is_read_up_to_the_limit_and_no_further() {
    // Comment lines with no length declared: only reading shows how long it
    // is. A little past the limit nothing more comes for an hour, so a fetch
    // that reads on does not end.
    let long = format!("#EXTM3U\n{}", "# filler\n".repeat(80 * 1024 / 9));
    let server = Server::start(move |_| {
        playlist(&long)
            .length(Length::Unsaid)
            .linger(Duration::from_secs(3600))
    })
    .await;
    let folder = support::folder("endless");
    let limits = Limits {
        max_playlist_bytes: 64 * 1024,
        ..Limits::default()
    };

    let result = fetch_from(&server, &folder, limits).await;
    assert!(
        matches!(result, Err(StreamError::PlaylistTooLarge { limit: 65_536 })),
        "{result:?}"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_that_redirects_to_a_very_long_address_is_refused_unread() {
    // The link is short. The server sends it on to a path of 20 000 bytes,
    // where a playlist of 1000 relative links waits: resolved, each of them
    // would be as long as that path.
    let vod = Arc::new(Vod::ts(1000));
    let long = format!("/{}/index.m3u8", "d".repeat(20_000));
    let server = Server::start({
        let (vod, long) = (Arc::clone(&vod), long.clone());
        move |request| match request.path() {
            "/v/index.m3u8" => Reply::redirect(&long),
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = support::folder("long-address");

    let result = fetch_from(&server, &folder, Limits::default()).await;
    match result {
        Err(error @ StreamError::LinkTooLong { piece: None, limit }) => {
            assert_eq!(limit, 8 * 1024);
            assert_eq!(
                error.to_string(),
                "the playlist's address is longer than 8192 bytes"
            );
        }
        other => panic!("expected the address to be refused, got {other:?}"),
    }
    // The redirect was followed and that was all: no piece was asked for
    // and nothing was written.
    assert_eq!(server.targets(), ["/v/index.m3u8".to_owned(), long]);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

    // A link that is too long to begin with is not asked for at all.
    server.forget();
    let options = FetchOptions::default();
    let request = StreamRequest::new(server.url(&format!("/{}/index.m3u8", "d".repeat(9000))));
    let result = fetch(&support::net(), &request, &folder, &options).await;
    assert!(
        matches!(result, Err(StreamError::LinkTooLong { piece: None, .. })),
        "{result:?}"
    );
    assert!(server.targets().is_empty());

    // Within the limit, a long address is an address like any other.
    let limits = Limits {
        max_link_bytes: 32 * 1024,
        ..Limits::default()
    };
    let fetched = fetch_from(&server, &folder, limits).await.unwrap();
    assert_eq!(fetched.segments.len(), 1000);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A playlist of two byte ranges of `all.ts`: 1000 bytes at 0 and 1000 at
/// 1000.
const RANGES: &str = "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-TARGETDURATION:4\n\
    #EXTINF:4,\n#EXT-X-BYTERANGE:1000@0\nall.ts\n\
    #EXTINF:4,\n#EXT-X-BYTERANGE:1000@1000\nall.ts\n\
    #EXT-X-ENDLIST\n";

/// A server for [`RANGES`] where `second` answers the request for the
/// second range.
async fn range_server(second: impl Fn(&[u8]) -> Reply + Send + Sync + 'static) -> Server {
    let file = bytes(3, 2000);
    Server::start(move |request| match request.path() {
        "/v/index.m3u8" => playlist(RANGES),
        "/v/all.ts" if request.range() == Some((1000, 1999)) => second(&file),
        "/v/all.ts" => Reply::file(request, &file),
        _ => Reply::status(404),
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_larger_than_its_declared_range_is_cut_off() {
    // The answer claims to be the right thousand bytes and then goes on for
    // 32 MiB, with no length declared.
    let flood = Arc::new(bytes(9, 32 * 1024 * 1024));
    let server = range_server({
        let flood = Arc::clone(&flood);
        move |_| {
            Reply {
                status: 206,
                ..Reply::ok(flood.as_slice())
            }
            .header("Content-Range", "bytes 1000-1999/2000")
            .length(Length::Unsaid)
        }
    })
    .await;
    let folder = support::folder("flood");

    let result = fetch_from(&server, &folder, Limits::default()).await;
    match result {
        Err(StreamError::Piece {
            piece: PieceId::Segment(1),
            tries: 1,
            cause: PieceError::TooLarge { limit: 1000 },
        }) => {}
        other => panic!("expected segment 1 to be too large, got {other:?}"),
    }
    // Asked once: a server that lies about sizes is not asked again.
    let second: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.range() == Some((1000, 1999)))
        .collect();
    assert_eq!(second.len(), 1);
    // Nothing on disk is larger than a piece may be, and the flood left no
    // file behind.
    let (largest, total) = disk_use(&folder);
    assert!(largest <= 1000, "a file of {largest} bytes");
    assert!(total <= 2200, "{total} bytes in the folder");
    assert_nothing_refused_stays(&folder, |_| 1000);
    assert!(!folder.join("seg-000001.ts").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declared_length_past_the_range_is_refused_from_the_headers() {
    let server = range_server(|file| {
        Reply {
            status: 206,
            ..Reply::ok(file)
        }
        .header("Content-Range", "bytes 1000-1999/2000")
    })
    .await;
    let folder = support::folder("declared");
    let result = fetch_from(&server, &folder, Limits::default()).await;
    assert!(
        matches!(
            result,
            Err(StreamError::Piece {
                piece: PieceId::Segment(1),
                tries: 1,
                cause: PieceError::TooLarge { limit: 1000 },
            })
        ),
        "{result:?}"
    );
    assert_nothing_refused_stays(&folder, |_| 1000);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_range_answered_with_other_bytes_or_the_whole_file_is_refused() {
    type Answer = fn(&[u8]) -> Reply;
    let other_bytes: Answer = |file| {
        Reply {
            status: 206,
            ..Reply::ok(&file[..1000])
        }
        .header("Content-Range", "bytes 0-999/2000")
    };
    let whole_file: Answer = |file| Reply::ok(file);
    let unnamed: Answer = |file| Reply {
        status: 206,
        ..Reply::ok(&file[1000..])
    };
    for (name, answer) in [
        ("other-bytes", other_bytes),
        ("whole-file", whole_file),
        ("unnamed", unnamed),
    ] {
        let server = range_server(answer).await;
        let folder = support::folder(&format!("range-{name}"));
        let result = fetch_from(&server, &folder, Limits::default()).await;
        assert!(
            matches!(
                result,
                Err(StreamError::Piece {
                    piece: PieceId::Segment(1),
                    tries: 1,
                    cause: PieceError::Range(_),
                })
            ),
            "{name}: {result:?}"
        );
        assert!(!folder.join("seg-000001.ts").exists(), "{name}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_range_that_stops_short_is_asked_again_and_then_fails() {
    // The right headers, half the bytes, and no length to check against.
    let server = range_server(|file| {
        Reply {
            status: 206,
            ..Reply::ok(&file[1000..1500])
        }
        .header("Content-Range", "bytes 1000-1999/2000")
        .length(Length::Unsaid)
    })
    .await;
    let folder = support::folder("range-short");
    let result = fetch_from(&server, &folder, Limits::default()).await;
    assert!(
        matches!(
            result,
            Err(StreamError::Piece {
                piece: PieceId::Segment(1),
                tries: 7,
                cause: PieceError::Short {
                    expected: 1000,
                    received: 500
                },
            })
        ),
        "{result:?}"
    );
    assert!(!folder.join("seg-000001.ts").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_whole_file_piece_past_the_piece_limit_is_refused() {
    // Segment 1 is 8 MiB where a piece may have 4096 bytes: once with its
    // length declared, once without.
    for (name, length) in [("declared", Length::Auto), ("undeclared", Length::Unsaid)] {
        let vod = Arc::new(Vod::ts(3));
        let huge = Arc::new(bytes(5, 8 * 1024 * 1024));
        let server = Server::start({
            let (vod, huge) = (Arc::clone(&vod), Arc::clone(&huge));
            move |request| match request.path() {
                "/v/seg-1.ts" => Reply::ok(huge.as_slice()).length(length),
                _ => vod.reply(request),
            }
        })
        .await;
        let folder = support::folder(&format!("huge-{name}"));
        let limits = Limits {
            max_piece_bytes: 4096,
            ..Limits::default()
        };

        let result = fetch_from(&server, &folder, limits).await;
        assert!(
            matches!(
                result,
                Err(StreamError::Piece {
                    piece: PieceId::Segment(1),
                    tries: 1,
                    cause: PieceError::TooLarge { limit: 4096 },
                })
            ),
            "{name}: {result:?}"
        );
        let (largest, _) = disk_use(&folder);
        assert!(largest <= 4096, "{name}: a file of {largest} bytes");
        assert_nothing_refused_stays(&folder, |index| vod.segments[index].len() as u64);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

/// Lets everything through until `bytes` have come, in however many parts.
/// Holds the last of those back, and says that they are there.
#[derive(Debug)]
struct Holds {
    bytes: u64,
    seen: AtomicU64,
    there: Arc<Notify>,
}

impl Throttle for Holds {
    fn consume(&self, bytes: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // Who is about to ask for something has no bytes yet.
            if bytes > 0 && self.seen.fetch_add(bytes, Ordering::SeqCst) + bytes == self.bytes {
                self.there.notify_one();
                std::future::pending().await
            }
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_is_all_there_outlives_one_that_ends_the_fetch() {
    let vod = Arc::new(Vod::ts(3));
    let (arrived, refuses) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(true)));
    let server = Server::start({
        let (vod, arrived, refuses) =
            (Arc::clone(&vod), Arc::clone(&arrived), Arc::clone(&refuses));
        move |request| match request.path() {
            "/v/seg-1.ts" if refuses.load(Ordering::SeqCst) => {
                Reply::ok(bytes(5, 5000)).after(&arrived)
            }
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = support::folder("whole-beside");
    let limits = Limits {
        max_piece_bytes: 4096,
        ..Limits::default()
    };
    // The first segment has arrived, and waits for the speed limit. Then the
    // second one ends the fetch.
    let options = FetchOptions {
        limits: limits.clone(),
        throttle: Some(Arc::new(Holds {
            bytes: (vod.playlist.len() + vod.segments[0].len()) as u64,
            seen: AtomicU64::new(0),
            there: arrived,
        })),
        parallel: 2,
        ..FetchOptions::default()
    };
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let ended = fetch(&support::net(), &request, &folder, &options).await;
    assert!(
        matches!(
            ended,
            Err(StreamError::Piece {
                cause: PieceError::TooLarge { limit: 4096 },
                ..
            })
        ),
        "{ended:?}"
    );
    let kept = std::fs::read(folder.join("seg-000000.ts.part")).unwrap();
    assert_eq!(kept, vod.segments[0]);
    assert_nothing_refused_stays(&folder, |index| vod.segments[index].len() as u64);

    refuses.store(false, Ordering::SeqCst);
    let fetched = fetch_from(&server, &folder, limits).await.unwrap();
    assert_eq!(fetched.segments.len(), 3);
    assert_eq!(server.hits("/v/seg-0.ts"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_whole_stream_stops_at_the_total_limit() {
    // Twenty segments of 64 KiB, and room for 200 KiB.
    let segments: Vec<Vec<u8>> = (0..20).map(|index| bytes(index, 64 * 1024)).collect();
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
    for index in 0..20 {
        text.push_str(&format!("#EXTINF:4,\nseg-{index}.ts\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    let server = Server::start(move |request| {
        if request.path() == "/v/index.m3u8" {
            return playlist(&text);
        }
        match support::segment_index(&request.target).and_then(|index| segments.get(index)) {
            Some(segment) => Reply::ok(segment.clone()),
            None => Reply::status(404),
        }
    })
    .await;
    let folder = support::folder("total");
    let limit = 200 * 1024;
    let limits = Limits {
        max_total_bytes: Some(limit),
        ..Limits::default()
    };

    let result = fetch_from(&server, &folder, limits).await;
    assert!(
        matches!(
            result,
            Err(StreamError::TooLarge {
                piece: None,
                limit: seen
            }) if seen == limit
        ),
        "{result:?}"
    );
    let (_, total) = disk_use(&folder);
    assert!(total <= limit + 1024, "{total} bytes on disk");
    assert!(server.targets().len() < 21, "every segment was asked for");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_on_another_host_are_fetched_without_the_callers_credentials() {
    let vod = Arc::new(Vod::ts(4));
    // The second server holds the segments.
    let cdn = Server::start({
        let vod = Arc::clone(&vod);
        move |request| vod.reply(request)
    })
    .await;
    // The first holds a playlist whose segments are, in turn: a full link
    // to the other server, a link here that redirects there, and two links
    // that stay here.
    let cdn_base = cdn.base.clone();
    let text = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
         #EXTINF:4.0,\n{cdn_base}c/seg-0.ts\n\
         #EXTINF:4.0,\nmoved/seg-1.ts\n\
         #EXTINF:4.0,\nseg-2.ts\n\
         #EXTINF:4.0,\nseg-3.ts\n\
         #EXT-X-ENDLIST\n"
    );
    let home = Server::start({
        let vod = Arc::clone(&vod);
        let cdn_base = cdn.base.clone();
        move |request| match request.path() {
            "/v/index.m3u8" => playlist(&text),
            "/v/moved/seg-1.ts" => Reply::redirect(&format!("{cdn_base}c/seg-1.ts")),
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = support::folder("other-host");
    let request = StreamRequest::new(home.url("/v/index.m3u8"))
        .header("Cookie", "session=secret")
        .header("Authorization", "Bearer secret")
        .header("X-Mine", "secret")
        .header("Referer", "https://site.example/watch");

    let fetched = fetch(&support::net(), &request, &folder, &FetchOptions::default())
        .await
        .unwrap();
    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(std::fs::read(path).unwrap(), vod.segments[index]);
    }

    // The other host got both of its pieces, and neither came with what
    // identifies the user to the first host.
    let away = cdn.requests();
    assert_eq!(away.len(), 2);
    for request in &away {
        assert_eq!(request.header("cookie"), None, "{}", request.target);
        assert_eq!(request.header("authorization"), None, "{}", request.target);
        assert_eq!(request.header("x-mine"), None, "{}", request.target);
        // The piece that was asked for there directly came with the referer.
        // The redirect left it behind with the rest.
        let referer = (request.path() == "/c/seg-0.ts").then_some("https://site.example/watch");
        assert_eq!(request.header("referer"), referer, "{}", request.target);
    }
    // The host the caller named got them with everything.
    for request in home.requests() {
        assert_eq!(request.header("cookie"), Some("session=secret"));
        assert_eq!(request.header("authorization"), Some("Bearer secret"));
        assert_eq!(request.header("x-mine"), Some("secret"));
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_that_redirects_to_another_host_keeps_the_credentials_home() {
    let vod = Arc::new(Vod::ts(3));
    let cdn = Server::start({
        let vod = Arc::clone(&vod);
        move |request| vod.reply(request)
    })
    .await;
    let home = Server::start({
        let cdn_base = cdn.base.clone();
        move |_| Reply::redirect(&format!("{cdn_base}c/index.m3u8"))
    })
    .await;
    let folder = support::folder("redirected-host");
    let request = StreamRequest::new(home.url("/v/index.m3u8"))
        .header("Cookie", "session=secret")
        .header("X-Mine", "secret")
        .header("Referer", "https://site.example/watch");

    let fetched = fetch(&support::net(), &request, &folder, &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(fetched.segments.len(), 3);

    // The playlist and all three segments came from the other host, which
    // never saw the cookie, nor the other header.
    let away = cdn.requests();
    assert_eq!(away.len(), 4);
    for request in &away {
        assert_eq!(request.header("cookie"), None, "{}", request.target);
        assert_eq!(request.header("x-mine"), None, "{}", request.target);
        if request.path().ends_with(".ts") {
            assert_eq!(
                request.header("referer"),
                Some("https://site.example/watch")
            );
        }
    }
    assert_eq!(home.requests().len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_redirects_for_ever_fails_after_a_bounded_number_of_requests() {
    let vod = Arc::new(Vod::ts(2));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| match request.path() {
            "/v/seg-1.ts" | "/v/loop" => Reply::redirect("/v/loop"),
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = support::folder("redirect-loop");
    let result = fetch_from(&server, &folder, Limits::default()).await;
    assert!(
        matches!(
            result,
            Err(StreamError::Piece {
                piece: PieceId::Segment(1),
                tries: 4,
                cause: PieceError::Transport(_),
            })
        ),
        "{result:?}"
    );
    // Four tries of at most ten redirects each, and their first requests.
    let hops = server.hits("/v/loop") + server.hits("/v/seg-1.ts");
    assert!(hops <= 4 * 11, "{hops} requests");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A playlist of 100 000 segments with short relative links, and one line
/// that cannot be parsed at its top when `broken`.
fn hundred_thousand(broken: bool) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:6\n");
    if broken {
        text.push_str("#EXTINF:not a number,\n");
    }
    for index in 0..100_000 {
        text.push_str(&format!("#EXTINF:6.0,\ns{index}.ts\n"));
    }
    text + "#EXT-X-ENDLIST\n"
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_that_come_to_too_much_are_refused_before_parsing() {
    // The link is short and the playlist is ordinary in size. The address
    // the server sends it on to has 8000 bytes, within the limit for one
    // link, and 100 000 segments would each repeat it: 800 MB.
    let long = format!("/{}/index.m3u8", "d".repeat(8000 - 50));
    let (broken, whole) = (hundred_thousand(true), hundred_thousand(false));
    let server = Server::start({
        let long = long.clone();
        move |request| match request.path() {
            "/v/index.m3u8" => Reply::redirect(&long),
            "/short/index.m3u8" => playlist(&whole),
            "/short/broken.m3u8" => playlist(&broken),
            path if path == long => playlist(&broken),
            _ => Reply::status(404),
        }
    })
    .await;
    let folder = support::folder("too-much");

    // The parser would trip over the playlist's third line. That the limit
    // is named shows that the parser never saw it.
    let result = fetch_from(&server, &folder, Limits::default()).await;
    match result {
        Err(error @ StreamError::LinksTooLarge { limit }) => {
            assert_eq!(limit, 64 * 1024 * 1024);
            assert_eq!(
                error.to_string(),
                "the playlist's text and links, written out in full, take more than 67108864 bytes"
            );
        }
        other => panic!("expected the links to be refused, got {other:?}"),
    }
    assert_eq!(server.targets(), ["/v/index.m3u8".to_owned(), long]);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

    // The same playlists at a short address: parsed.
    let limits = Limits::default();
    let short = StreamRequest::new(server.url("/short/index.m3u8"));
    let planned = plan(&support::net(), &short, &limits).await;
    assert!(matches!(planned, Ok(Plan::Media(_))), "{planned:?}");
    let short = StreamRequest::new(server.url("/short/broken.m3u8"));
    let planned = plan(&support::net(), &short, &limits).await;
    assert!(
        matches!(planned, Err(StreamError::Playlist(_))),
        "{planned:?}"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_comes_back_over_another_host_comes_without_the_headers() {
    let vod = Arc::new(Vod::ts(2));
    // Sends every request back to where its query says.
    let other =
        Server::start(|request| Reply::redirect(request.target.split_once('?').unwrap().1)).await;
    let home = Server::start({
        let vod = Arc::clone(&vod);
        let other = other.base.clone();
        move |request| match request.path() {
            "/v/index.m3u8" => playlist(
                "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
                 #EXTINF:4.0,\naway/seg-0.ts\n\
                 #EXTINF:4.0,\nseg-1.ts\n\
                 #EXT-X-ENDLIST\n",
            ),
            "/v/away/seg-0.ts" => {
                let home = request.header("host").unwrap();
                Reply::redirect(&format!("{other}?http://{home}/v/seg-0.ts"))
            }
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = support::folder("there-and-back");
    let request = StreamRequest::new(home.url("/v/index.m3u8"))
        .header("X-Mine", "own-1")
        .header("Referer", "https://own-2.example/watch")
        // These are made for each link, also after a redirect.
        .each_hop(HopHeaders::new(|url, _| {
            let here = format!("{}{}", url.port().unwrap(), url.path());
            HeaderMap::from_iter([(COOKIE, here.parse().unwrap())])
        }));
    let fetched = fetch(&support::net(), &request, &folder, &FetchOptions::default())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(&fetched.segments[0]).unwrap(),
        vod.segments[0]
    );

    let other = other.requests();
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].header("x-mine"), None);
    assert_eq!(other[0].header("referer"), None);
    for request in home.requests() {
        let mine = (request.path() != "/v/seg-0.ts").then_some("own-1");
        assert_eq!(request.header("x-mine"), mine, "{}", request.target);
    }
    for request in home.requests().iter().chain(&other) {
        let (_, port) = request.header("host").unwrap().split_once(':').unwrap();
        let here = format!("{port}{}", request.path());
        assert_eq!(request.header("cookie"), Some(here.as_str()));
    }
    std::fs::remove_dir_all(&folder).unwrap();
}
