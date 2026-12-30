//! Whether a link leads to the stream whose pieces are in a folder. The site of
//! these tests gives every video pieces of the same names.

#![allow(clippy::unwrap_used)]

mod support;

use std::{collections::BTreeMap, path::Path, time::Duration};

use allmedia_stream::{
    Cancel, FetchOptions, Held, Progress, ProgressFn, StreamError, StreamRequest, fetch, holds,
};
use support::{Reply, Request, Server, Vod, folder, net, segment_index, ts_segment};

/// A server with each of `videos` below a path of its own.
async fn site(videos: Vec<(&'static str, Vod)>) -> Server {
    let videos: BTreeMap<_, _> = videos.into_iter().collect();
    Server::start(move |request| video(&videos, request).reply(request)).await
}

fn video<'a>(videos: &'a BTreeMap<&'static str, Vod>, request: &Request) -> &'a Vod {
    let place = request.path().split('/').nth(1).unwrap();
    &videos[place]
}

/// The stream below `place`, taken for the one of the job.
fn stream(server: &Server, place: &str) -> StreamRequest {
    StreamRequest::new(server.url(&format!("/{place}/index.m3u8"))).identity("job 1")
}

async fn held(server: &Server, place: &str, folder: &Path) -> Result<Held, StreamError> {
    let options = FetchOptions::default();
    holds(&net(), &stream(server, place), folder, &options).await
}

/// All of the video below `/a/`, in a folder.
async fn have_a(server: &Server, name: &str) -> std::path::PathBuf {
    let folder = folder(name);
    let options = FetchOptions::default();
    fetch(&net(), &stream(server, "a"), &folder, &options)
        .await
        .unwrap();
    server.forget();
    folder
}

/// [`Vod::ts`] with other bytes in the segments from `first` on.
fn other_from(first: usize, count: usize) -> Vod {
    let mut vod = Vod::ts(count);
    for (index, segment) in vod.segments.iter_mut().enumerate().skip(first) {
        *segment = ts_segment(100 + index, segment.len() / 188);
    }
    vod
}

#[tokio::test]
async fn the_same_stream_is_known_by_its_bytes() {
    let server = site(vec![("a", Vod::ts(6)), ("moved", Vod::ts(6))]).await;
    let folder = have_a(&server, "same-moved").await;
    assert_eq!(
        held(&server, "moved", &folder).await.unwrap(),
        Held::Same { pieces: 6 }
    );
    // The playlist, the end and the middle.
    let asked = server.targets();
    let segments: Vec<_> = asked.iter().filter_map(|to| segment_index(to)).collect();
    assert_eq!(segments, [5, 2]);
    assert_eq!(asked.len(), 3);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_stream_with_the_same_names_and_sizes_is_another_one() {
    let other = |first| other_from(first, 6);
    let server = site(vec![
        ("a", Vod::ts(6)),
        ("other", other(0)),
        // The two begin alike.
        ("intro", other(4)),
    ])
    .await;
    let folder = have_a(&server, "same-other").await;
    let before = std::fs::read(folder.join("stream.state")).unwrap();
    for place in ["other", "intro"] {
        let held = held(&server, place, &folder).await.unwrap();
        assert_eq!(held, Held::Another, "{place}");
    }
    assert_eq!(std::fs::read(folder.join("stream.state")).unwrap(), before);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_stream_that_lacks_a_piece_is_another_one() {
    let server = site(vec![("a", Vod::ts(6)), ("short", Vod::ts(5))]).await;
    let folder = have_a(&server, "same-short").await;
    let held = held(&server, "short", &folder).await.unwrap();
    assert_eq!(held, Held::Another);
    assert_eq!(server.targets().len(), 1, "no piece was asked for");
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_segment_of_another_size_is_another_one() {
    let mut longer = Vod::ts(3);
    for segment in &mut longer.segments {
        segment.extend(ts_segment(9, 1));
    }
    let server = site(vec![("a", Vod::ts(3)), ("longer", longer)]).await;
    let folder = have_a(&server, "same-longer").await;
    let held = held(&server, "longer", &folder).await.unwrap();
    assert_eq!(held, Held::Another);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_folder_without_pieces_holds_nothing() {
    let server = site(vec![("a", Vod::ts(2))]).await;
    let folder = folder("same-nothing");
    let gone = folder.join("gone");
    for folder in [&folder, &gone] {
        assert_eq!(held(&server, "a", folder).await.unwrap(), Held::Nothing);
    }
    assert!(!gone.exists());
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_server_without_ranges_is_asked_for_the_whole_piece() {
    let videos = [("a", Vod::ts(4)), ("other", other_from(0, 4))];
    let videos: BTreeMap<_, _> = videos.into_iter().collect();
    let server = Server::start(move |request| {
        let vod = video(&videos, request);
        match vod.segment(request.path()) {
            Some((_, segment)) => Reply::ok(segment),
            None => vod.reply(request),
        }
    })
    .await;
    let folder = have_a(&server, "same-no-ranges").await;
    assert_eq!(
        held(&server, "a", &folder).await.unwrap(),
        Held::Same { pieces: 4 }
    );
    assert_eq!(
        held(&server, "other", &folder).await.unwrap(),
        Held::Another
    );
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_link_that_is_refused_is_an_error() {
    let vod = Vod::ts(3);
    let server = Server::start(move |request| {
        let is_refused = request.path().starts_with("/late/");
        match vod.segment(request.path()) {
            Some(_) if is_refused => Reply::status(403),
            _ => vod.reply(request),
        }
    })
    .await;
    let folder = have_a(&server, "same-refused").await;
    let error = held(&server, "late", &folder).await.unwrap_err();
    assert!(error.is_expired(), "{error}");
    std::fs::remove_dir_all(folder).unwrap();
}

/// Nothing is there but the beginning of a piece.
#[tokio::test]
async fn the_beginning_of_a_piece_is_compared_too() {
    let long = |seed| {
        let mut vod = Vod::ts(1);
        vod.segments = vec![ts_segment(seed, 6000)];
        vod
    };
    let videos = [("a", long(1)), ("moved", long(1)), ("other", long(2))];
    let videos: BTreeMap<_, _> = videos.into_iter().collect();
    let server = Server::start(move |request| {
        let reply = video(&videos, request).reply(request);
        // The first video stops after 700 KiB of its segment.
        match segment_index(&request.target) {
            Some(_) if request.path().starts_with("/a/") => reply
                .header("Accept-Ranges", "bytes")
                .header("ETag", "\"a\"")
                .cut_at(700 * 1024)
                .linger(Duration::from_secs(3600)),
            _ => reply,
        }
    })
    .await;
    let folder = folder("same-beginning");
    let cancel = Cancel::new();
    let options = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new(move |progress: Progress| {
            if progress.bytes >= 700 * 1024 {
                cancel.cancel();
            }
        })),
        ..FetchOptions::default()
    };
    let stopped = fetch(&net(), &stream(&server, "a"), &folder, &options).await;
    assert!(matches!(stopped, Err(StreamError::Cancelled)));

    assert_eq!(
        held(&server, "moved", &folder).await.unwrap(),
        Held::Same { pieces: 1 }
    );
    assert_eq!(
        held(&server, "other", &folder).await.unwrap(),
        Held::Another
    );
    std::fs::remove_dir_all(folder).unwrap();
}
