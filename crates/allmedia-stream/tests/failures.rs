//! Pieces that fail: retried, given up on by number, or expired.

#![allow(clippy::unwrap_used)]

mod support;

use std::{sync::Arc, time::Duration};

use allmedia_stream::{FetchOptions, PieceError, PieceId, StreamError, StreamRequest, fetch};
use support::{Reply, Server, Vod};

/// Options with short waits, so a test with retries takes no time.
fn options() -> FetchOptions {
    FetchOptions {
        retry_delay: Duration::from_millis(5),
        ..FetchOptions::default()
    }
}

/// A server for `vod` where `odd` decides what the segments it knows get
/// instead of their bytes.
async fn server_with(
    vod: &Arc<Vod>,
    odd: impl Fn(usize, &support::Request, &[u8]) -> Option<Reply> + Send + Sync + 'static,
) -> Server {
    let vod = Arc::clone(vod);
    Server::start(move |request| match vod.segment(request.path()) {
        Some((index, segment)) => {
            odd(index, request, segment).unwrap_or_else(|| Reply::file(request, segment))
        }
        None => vod.reply(request),
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_fails_twice_then_succeeds_is_retried() {
    let vod = Arc::new(Vod::ts(10));
    // Three ways to fail twice: not found, a server error, and a body that
    // stops in the middle.
    let server = server_with(&vod, |index, request, segment| {
        if request.nth >= 2 {
            return None;
        }
        match index {
            2 => Some(Reply::status(404)),
            5 => Some(Reply::status(500)),
            8 => Some(Reply::ok(segment).cut_at(100)),
            _ => None,
        }
    })
    .await;
    let folder = support::folder("twice");

    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options(),
    )
    .await
    .unwrap();

    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(
            std::fs::read(path).unwrap(),
            vod.segments[index],
            "segment {index}"
        );
    }
    for index in 0..10 {
        let tries = if [2, 5, 8].contains(&index) { 3 } else { 1 };
        assert_eq!(
            server.hits(&format!("/v/seg-{index}.ts")),
            tries,
            "segment {index}"
        );
    }
    let size: usize = vod.segments.iter().map(Vec::len).sum();
    assert_eq!(
        fetched.bytes, size as u64,
        "failed tries are not counted as bytes"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_is_never_there_fails_the_fetch_by_number() {
    let vod = Arc::new(Vod::ts(10));
    let server = server_with(&vod, |index, _, _| (index == 6).then(|| Reply::status(404))).await;
    let folder = support::folder("never");

    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options(),
    )
    .await;

    let error = result.expect_err("a missing piece is not a success");
    assert_eq!(error.piece(), Some(PieceId::Segment(6)));
    assert_eq!(
        error.to_string(),
        "segment 6 could not be downloaded after 4 tries: the server answered 404"
    );
    match error {
        StreamError::Piece {
            piece: PieceId::Segment(6),
            tries: 4,
            cause: PieceError::Status(404),
        } => {}
        other => panic!("expected segment 6 to fail with 404, got {other:?}"),
    }
    // The first try and three more, and then no further.
    assert_eq!(server.hits("/v/seg-6.ts"), 4);

    // What did arrive is kept for the next fetch; the piece that failed is
    // not in the folder under any name.
    assert!(!folder.join("seg-000006.ts").exists());
    assert!(!folder.join("seg-000006.ts.part").exists());
    let state = std::fs::read_to_string(folder.join("stream.state")).unwrap();
    assert!(!state.contains("seg-000006.ts"));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_number_of_retries_is_the_callers_choice() {
    let vod = Arc::new(Vod::ts(3));
    let server = server_with(&vod, |index, _, _| (index == 1).then(|| Reply::status(404))).await;
    let folder = support::folder("no-retries");
    let options = FetchOptions {
        piece_retries: 0,
        ..options()
    };
    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options,
    )
    .await;
    assert!(matches!(
        result,
        Err(StreamError::Piece {
            piece: PieceId::Segment(1),
            tries: 1,
            ..
        })
    ));
    assert_eq!(server.hits("/v/seg-1.ts"), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_that_always_stops_short_fails_the_piece() {
    let vod = Arc::new(Vod::ts(4));
    let server = server_with(&vod, |index, _, segment| {
        (index == 3).then(|| Reply::ok(segment).cut_at(50))
    })
    .await;
    let folder = support::folder("short");
    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options(),
    )
    .await;
    match result {
        Err(StreamError::Piece {
            piece: PieceId::Segment(3),
            tries: 7,
            cause: PieceError::Transport(_) | PieceError::Short { .. },
        }) => {}
        other => panic!("expected segment 3 to fail short, got {other:?}"),
    }
    assert!(!folder.join("seg-000003.ts").exists());
    assert!(!folder.join("seg-000003.ts.part").exists());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_without_bytes_is_no_piece() {
    use support::Length;
    // Three ways to answer with nothing: 204, and 200 with an empty body
    // whose length is declared or not.
    type Answer = fn() -> Reply;
    let no_content: Answer = || Reply::status(204);
    let declared: Answer = || Reply::ok(Vec::new());
    let undeclared: Answer = || Reply::ok(Vec::new()).length(Length::Unsaid);
    for (name, answer) in [
        ("204", no_content),
        ("declared", declared),
        ("undeclared", undeclared),
    ] {
        let vod = Arc::new(Vod::ts(3));
        let server = server_with(&vod, move |_, _, _| Some(answer())).await;
        let folder = support::folder(&format!("empty-{name}"));
        let options = FetchOptions {
            parallel: 1,
            ..options()
        };
        let result = fetch(
            &support::net(),
            &StreamRequest::new(server.url("/v/index.m3u8")),
            &folder,
            &options,
        )
        .await;
        match (name, result) {
            (
                "204",
                Err(StreamError::Piece {
                    piece: PieceId::Segment(0),
                    tries: 4,
                    cause: PieceError::Status(204),
                }),
            )
            | (
                "declared" | "undeclared",
                Err(StreamError::Piece {
                    piece: PieceId::Segment(0),
                    tries: 4,
                    cause: PieceError::Empty,
                }),
            ) => {}
            (_, other) => panic!("{name}: expected segment 0 to fail, got {other:?}"),
        }
        // Asked again like any piece that did not come, and never kept: a
        // fetch that brought no piece leaves nothing in the folder.
        assert_eq!(server.hits("/v/seg-0.ts"), 4, "{name}");
        let left = std::fs::read_dir(&folder).unwrap().count();
        assert_eq!(left, 0, "{name}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_comes_empty_twice_and_then_whole_is_retried() {
    let vod = Arc::new(Vod::ts(4));
    let server = server_with(&vod, |index, request, _| {
        (index == 2 && request.nth < 2).then(|| Reply::status(204))
    })
    .await;
    let folder = support::folder("empty-twice");
    let fetched = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(server.hits("/v/seg-2.ts"), 3);
    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(std::fs::read(path).unwrap(), vod.segments[index]);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_answering_403_410_or_401_end_in_the_expired_error() {
    for status in [403u16, 410, 401] {
        let vod = Arc::new(Vod::ts(10));
        let server = server_with(&vod, move |index, _, _| {
            (index >= 4).then(|| Reply::status(status))
        })
        .await;
        let folder = support::folder(&format!("expired-{status}"));

        let result = fetch(
            &support::net(),
            &StreamRequest::new(server.url("/v/index.m3u8")),
            &folder,
            &options(),
        )
        .await;

        let error = result.expect_err("an expired link is not a success");
        assert!(error.is_expired(), "{error:?}");
        match error {
            StreamError::Expired {
                piece: Some(PieceId::Segment(index)),
                status: seen,
                answer: Some(answer),
            } => {
                assert!(index >= 4);
                let link = server.url(&format!("/v/seg-{index}.ts"));
                assert_eq!(answer.url(), Some(&link));
                assert_eq!(seen, status);
                // An expired link is not asked again: that would not help.
                assert_eq!(server.hits(&format!("/v/seg-{index}.ts")), 1);
            }
            other => panic!("expected an expired link, got {other:?}"),
        }
        // No refused piece was asked for twice.
        for index in 4..10 {
            assert!(server.hits(&format!("/v/seg-{index}.ts")) <= 1);
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_playlist_that_is_refused_is_an_expired_link_too() {
    let server = Server::start(|_| Reply::status(403)).await;
    let folder = support::folder("expired-playlist");
    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options(),
    )
    .await;
    assert!(matches!(
        result,
        Err(StreamError::Expired {
            piece: None,
            status: 403,
            answer: Some(_)
        })
    ));
    assert_eq!(server.targets().len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The server takes connections and closes them, for as long as it is away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_is_away_for_a_while_does_not_end_the_fetch() {
    let vod = Arc::new(Vod::ts(3));
    let server = server_with(&vod, |_, request, segment| {
        // Six tries of each piece, which is all but the last.
        (request.nth < 6).then(|| Reply::ok(segment).cut_at(0))
    })
    .await;
    let folder = support::folder("away");
    let options = FetchOptions {
        retry_delay: Duration::from_millis(1),
        ..FetchOptions::default()
    };
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let fetched = fetch(&support::net(), &request, &folder, &options).await;
    for (path, segment) in fetched.unwrap().segments.iter().zip(&vod.segments) {
        assert_eq!(std::fs::read(path).unwrap(), *segment);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Far more broken connections than retries, and each brings a little.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_that_gets_a_little_further_each_time_is_never_given_up() {
    let vod = Arc::new(Vod::ts(1));
    let step = vod.segments[0].len() / 20;
    let server = server_with(&vod, move |_, request, segment| {
        let reply = Reply::file(request, segment).header("ETag", "\"same\"");
        let reply = reply.header("Accept-Ranges", "bytes");
        Some(if request.nth < 15 {
            // Open for a moment, so that the client sees the bytes first.
            reply.cut_at(step).linger(Duration::from_millis(20))
        } else {
            reply
        })
    })
    .await;
    let folder = support::folder("little-by-little");
    let options = FetchOptions {
        piece_retries: 5,
        ..options()
    };
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let fetched = fetch(&support::net(), &request, &folder, &options).await;
    let made = std::fs::read(&fetched.unwrap().segments[0]).unwrap();
    assert_eq!(made, vod.segments[0]);
    assert_eq!(server.hits("/v/seg-0.ts"), 16);
    std::fs::remove_dir_all(&folder).unwrap();
}
