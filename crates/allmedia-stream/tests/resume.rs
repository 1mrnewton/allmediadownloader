//! Stopping a fetch and carrying on: what the server is asked the second
//! time, and what ends up on disk.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeSet,
    future::poll_fn,
    path::Path,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};

use allmedia_stream::{
    Cancel, FetchOptions, Fetched, Progress, ProgressFn, StreamError, StreamRequest, fetch,
};
use support::{Reply, Request, Server, Vod, playlist, segment_index};

/// The segments the state file of `folder` lists as complete.
fn recorded(folder: &Path) -> BTreeSet<usize> {
    listed(folder).unwrap()
}

/// [`recorded`], for a folder that may be without a state file.
fn listed(folder: &Path) -> Option<BTreeSet<usize>> {
    let text = std::fs::read_to_string(folder.join("stream.state")).ok()?;
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("allmedia-stream 2"));
    let segments = lines.map(|line| {
        let name = line.split(' ').next().unwrap();
        segment_index(name).unwrap()
    });
    Some(segments.collect())
}

/// The names of everything in `folder`.
fn names(folder: &Path) -> BTreeSet<String> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// Options of a fetch that waits for its turn, however long that takes on a
/// busy machine.
fn patient() -> FetchOptions {
    FetchOptions {
        folder_wait: Duration::from_secs(3600),
        ..FetchOptions::default()
    }
}

/// The segments the server was asked for, each exactly once.
fn asked(server: &Server) -> BTreeSet<usize> {
    once(server.targets())
}

/// [`asked`], of the requests that fetch number `fetch` made.
fn asked_by(server: &Server, fetch: usize) -> BTreeSet<usize> {
    let mut requests = server.requests();
    requests.retain(|request| number(request) == fetch);
    once(requests.into_iter().map(|request| request.target).collect())
}

/// The segments among `targets`, each exactly once.
fn once(mut targets: Vec<String>) -> BTreeSet<usize> {
    targets.retain(|target| !target.contains(".m3u8"));
    let segments: BTreeSet<usize> = targets
        .iter()
        .map(|target| segment_index(target).unwrap())
        .collect();
    assert_eq!(segments.len(), targets.len(), "a segment was asked twice");
    segments
}

/// The header that says which fetch a request is of.
const FETCH: &str = "x-fetch";

/// `request` as fetch number `fetch` makes it. A fetch that is stopped can
/// leave requests on the wire, and the server notes them when it comes to
/// them, which may be long after the next fetch began. By their number they
/// are told apart, whenever that is.
fn numbered(request: &StreamRequest, fetch: usize) -> StreamRequest {
    request.clone().header(FETCH, fetch.to_string())
}

/// The number of the fetch that made `request`.
fn number(request: &Request) -> usize {
    request.header(FETCH).unwrap().parse().unwrap()
}

fn assert_byte_exact(fetched: &Fetched, vod: &Vod) {
    assert_eq!(fetched.segments.len(), vod.segments.len());
    for (index, path) in fetched.segments.iter().enumerate() {
        assert_eq!(
            std::fs::read(path).unwrap(),
            vod.segments[index],
            "segment {index}"
        );
    }
}

fn part_files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = names(folder).into_iter().collect();
    names.retain(|name| name.ends_with(".part"));
    names
}

/// Lets `work` go on for as many `steps`, the times that it is polled, and no
/// further. `None` when it has not ended by then. Where it stands after a step
/// is the same on a slow machine and on a fast one.
async fn steps<F: Future>(steps: usize, mut work: Pin<&mut F>) -> Option<F::Output> {
    let mut taken = 0;
    poll_fn(|cx| {
        taken += 1;
        match work.as_mut().poll(cx) {
            Poll::Ready(ended) => Poll::Ready(Some(ended)),
            Poll::Pending if taken >= steps => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// A server for `vod` that holds every segment for `delay`.
async fn slow_server(vod: &Arc<Vod>, delay: Duration) -> Server {
    let vod = Arc::clone(vod);
    Server::start(move |request| {
        let reply = vod.reply(request);
        if request.path().ends_with(".ts") {
            reply.delay(delay)
        } else {
            reply
        }
    })
    .await
}

/// A server for `vod` that does not answer for the segments from `held` on
/// while the switch it comes with is on. However slow the machine is, a fetch
/// cannot end before the test has stopped it.
async fn held_server(vod: &Arc<Vod>, held: usize) -> (Server, Arc<AtomicBool>) {
    let holds = Arc::new(AtomicBool::new(true));
    let server = Server::start({
        let (vod, holds) = (Arc::clone(vod), Arc::clone(&holds));
        move |request| {
            let reply = vod.reply(request);
            match segment_index(&request.target) {
                Some(index) if index >= held && holds.load(Ordering::SeqCst) => {
                    reply.delay(Duration::from_secs(3600))
                }
                Some(_) => reply.delay(Duration::from_millis(15)),
                None => reply,
            }
        }
    })
    .await;
    (server, holds)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_fetch_carries_on_with_only_the_missing_pieces() {
    let vod = Arc::new(Vod::ts(40));
    let (server, holds) = held_server(&vod, 30).await;
    let folder = support::folder("cancelled");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));

    // First fetch: cancelled from the progress function at the half.
    let cancel = Cancel::new();
    let last: Arc<Mutex<Progress>> = Arc::default();
    let options = FetchOptions {
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new({
            let (cancel, last) = (cancel.clone(), Arc::clone(&last));
            move |progress| {
                *last.lock().unwrap() = progress;
                if progress.pieces_done >= 20 {
                    cancel.cancel();
                }
            }
        })),
        ..FetchOptions::default()
    };
    let first = fetch(&support::net(), &numbered(&request, 1), &folder, &options).await;
    assert!(matches!(first, Err(StreamError::Cancelled)), "{first:?}");

    // The state file is whole and says only what is true: every piece it
    // lists is on disk, complete.
    let complete = recorded(&folder);
    assert!(complete.len() >= 20, "{} complete", complete.len());
    assert!(complete.len() < 40, "the fetch was not cut short");
    for index in &complete {
        let path = folder.join(format!("seg-{index:06}.ts"));
        assert_eq!(std::fs::read(path).unwrap(), vod.segments[*index]);
    }
    assert_eq!(part_files(&folder), Vec::<String>::new());
    // And the other way round: the folder holds those pieces, the state
    // file, the lock file and nothing else, and the last progress report
    // says the same.
    let mut listed: BTreeSet<String> = complete
        .iter()
        .map(|index| format!("seg-{index:06}.ts"))
        .collect();
    listed.insert("stream.state".to_owned());
    listed.insert("stream.lock".to_owned());
    assert_eq!(names(&folder), listed);
    let size: usize = complete
        .iter()
        .map(|index| vod.segments[*index].len())
        .sum();
    let last = *last.lock().unwrap();
    assert_eq!(
        last,
        Progress {
            pieces_done: complete.len(),
            pieces_total: 40,
            bytes: size as u64,
            kept: size as u64,
            estimated: true,
            active: 0,
            ..last
        }
    );
    let whole: usize = vod.segments.iter().map(Vec::len).sum();
    let total = last.total.expect("an estimate") as usize;
    assert!(total.abs_diff(whole) < whole / 5, "{total} of {whole}");

    // In between, one complete piece is cut short by hand.
    let truncated = *complete.iter().next().unwrap();
    let path = folder.join(format!("seg-{truncated:06}.ts"));
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();

    // Second fetch, same folder.
    holds.store(false, Ordering::SeqCst);
    let seen: Arc<Mutex<Vec<Progress>>> = Arc::default();
    let options = FetchOptions {
        progress: Some(ProgressFn::new({
            let seen = Arc::clone(&seen);
            move |progress| seen.lock().unwrap().push(progress)
        })),
        ..FetchOptions::default()
    };
    let second = fetch(&support::net(), &numbered(&request, 2), &folder, &options)
        .await
        .unwrap();

    // The server's log: exactly the pieces that were missing, and the one
    // that was cut short. Nothing that was complete is asked for again.
    let mut missing: BTreeSet<usize> = (0..40).filter(|index| !complete.contains(index)).collect();
    missing.insert(truncated);
    assert_eq!(asked_by(&server, 2), missing);

    assert_byte_exact(&second, &vod);
    assert_eq!(recorded(&folder), (0..40).collect());
    // Progress starts from what was already there.
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].pieces_done, complete.len() - 1);
    assert_eq!(seen.last().unwrap().pieces_done, 40);
    assert_eq!(seen.last().unwrap().bytes, second.bytes);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_is_prompt_and_leaves_no_half_piece() {
    let vod = Arc::new(Vod::ts(8));
    // Every segment takes an hour: only cancelling ends this at all.
    let server = slow_server(&vod, Duration::from_secs(3600)).await;
    let folder = support::folder("prompt");
    let server = Arc::new(server);
    let cancel = Cancel::new();
    let options = FetchOptions {
        cancel: cancel.clone(),
        ..FetchOptions::default()
    };
    // Cancelled once six segments are on their way and none can finish.
    tokio::spawn({
        let cancel = cancel.clone();
        let server = Arc::clone(&server);
        async move {
            while server.targets().len() < 7 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        }
    });

    let result = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options,
    )
    .await;
    assert!(matches!(result, Err(StreamError::Cancelled)), "{result:?}");
    // No piece is complete, so nothing at all is left.
    assert_eq!(names(&folder), BTreeSet::new());

    // A handle that is already used stops a fetch before it asks anything.
    server.forget();
    let again = fetch(
        &support::net(),
        &StreamRequest::new(server.url("/v/index.m3u8")),
        &folder,
        &options,
    )
    .await;
    assert!(matches!(again, Err(StreamError::Cancelled)));
    assert!(server.targets().is_empty());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dropped_fetch_carries_on_too() {
    let vod = Arc::new(Vod::ts(30));
    let (server, holds) = held_server(&vod, 20).await;
    let folder = support::folder("dropped");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = support::net();

    // The future is dropped in the middle, with no warning, once five
    // pieces are complete.
    let (reached, mut at_five) = tokio::sync::mpsc::unbounded_channel();
    let watched = FetchOptions {
        progress: Some(ProgressFn::new(move |progress: Progress| {
            if progress.pieces_done >= 5 {
                let _ = reached.send(());
            }
        })),
        ..FetchOptions::default()
    };
    tokio::select! {
        biased;
        _ = at_five.recv() => {}
        ended = fetch(&net, &request, &folder, &watched) => {
            panic!("the fetch ended before it was dropped: {ended:?}");
        }
    }
    // What the state file lists now is complete, whatever else its workers
    // still finish.
    let complete = recorded(&folder);
    assert!(complete.len() >= 5 && complete.len() < 30);
    server.forget();
    holds.store(false, Ordering::SeqCst);
    let second = fetch(&net, &request, &folder, &patient()).await.unwrap();
    assert_byte_exact(&second, &vod);
    let again: BTreeSet<usize> = server
        .targets()
        .iter()
        .filter_map(|target| segment_index(target))
        .collect();
    assert!(
        again.is_disjoint(&complete),
        "complete pieces were asked for again"
    );
    assert_eq!(part_files(&folder), Vec::<String>::new());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_complete_folder_asks_for_nothing_and_a_damaged_one_only_for_the_damage() {
    let vod = Arc::new(Vod::ts(12));
    let server = slow_server(&vod, Duration::ZERO).await;
    let folder = support::folder("damaged");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = support::net();
    let options = FetchOptions::default();

    let first = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_byte_exact(&first, &vod);

    // Again, with everything in place: the playlist and nothing else.
    server.forget();
    let second = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_eq!(second, first);
    assert_eq!(server.targets(), ["/v/index.m3u8"]);

    // One file gone, one cut short, one grown: those three come again.
    std::fs::remove_file(&first.segments[2]).unwrap();
    let whole = std::fs::read(&first.segments[5]).unwrap();
    std::fs::write(&first.segments[5], &whole[..10]).unwrap();
    let mut grown = std::fs::read(&first.segments[9]).unwrap();
    grown.extend_from_slice(b"extra");
    std::fs::write(&first.segments[9], grown).unwrap();

    server.forget();
    let third = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), BTreeSet::from([2, 5, 9]));
    assert_byte_exact(&third, &vod);

    // Without its state file the folder proves nothing: all of it again.
    std::fs::remove_file(folder.join("stream.state")).unwrap();
    server.forget();
    let fourth = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), (0..12).collect());
    assert_byte_exact(&fourth, &vod);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_an_expired_link_freshly_signed_links_bring_only_the_rest() {
    let vod = Arc::new(Vod::ts(20));
    // Links carry a token. The old one stops working from segment 8 on;
    // the new one works everywhere.
    let signed = |token: &str| {
        let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
        for index in 0..20 {
            text.push_str(&format!("#EXTINF:4.0,\nseg-{index}.ts?token={token}\n"));
        }
        text + "#EXT-X-ENDLIST\n"
    };
    let (old, new) = (signed("old"), signed("new"));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| {
            let fresh = request.target.ends_with("token=new");
            if request.path().ends_with("index.m3u8") {
                return playlist(if fresh { &new } else { &old });
            }
            match vod.segment(request.path()) {
                Some((index, _)) if index >= 8 && !fresh => Reply::status(403),
                Some((_, segment)) => Reply::file(request, segment),
                None => Reply::status(404),
            }
        }
    })
    .await;
    let folder = support::folder("expired");
    let net = support::net();
    // One at a time, so the first eight are complete when the ninth is
    // refused.
    let options = FetchOptions {
        parallel: 1,
        ..FetchOptions::default()
    };

    let first = fetch(
        &net,
        &StreamRequest::new(server.url("/v/index.m3u8?token=old"))
            .identity("job 42, format hls-720"),
        &folder,
        &options,
    )
    .await;
    match first {
        Err(error @ StreamError::Expired { .. }) => {
            assert!(error.is_expired());
            assert_eq!(
                error.to_string(),
                "the link of segment 8 has expired (status 403)"
            );
        }
        other => panic!("expected an expired link, got {other:?}"),
    }
    assert_eq!(recorded(&folder), (0..8).collect());

    // The caller plans again and gets links signed anew.
    server.forget();
    let second = fetch(
        &net,
        &StreamRequest::new(server.url("/v/index.m3u8?token=new"))
            .identity("job 42, format hls-720"),
        &folder,
        &options,
    )
    .await
    .unwrap();
    assert_eq!(asked(&server), (8..20).collect());
    assert_byte_exact(&second, &vod);

    // Without the text nothing says that the new links are the same
    // stream: all of it comes again.
    server.forget();
    let plain = StreamRequest::new(server.url("/v/index.m3u8?token=new"));
    let third = fetch(&net, &plain, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), (0..20).collect());
    assert_byte_exact(&third, &vod);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_stream_in_the_same_folder_is_not_mixed_with_the_first() {
    let first = Arc::new(Vod::ts(6));
    // The second stream has the same number of pieces under other names.
    let other: Vec<Vec<u8>> = (0..6)
        .map(|index| support::ts_segment(100 + index, 4))
        .collect();
    let other = Arc::new(other);
    let mut text = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n");
    for index in 0..6 {
        text.push_str(&format!("#EXTINF:4.0,\nother-{index}.ts\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");

    let server = Server::start({
        let first = Arc::clone(&first);
        let other = Arc::clone(&other);
        move |request| {
            let path = request.path();
            if path == "/b/index.m3u8" {
                return playlist(&text);
            }
            let name = path.rsplit('/').next().unwrap();
            let index = name
                .strip_prefix("other-")
                .and_then(|rest| rest.strip_suffix(".ts"))
                .and_then(|number| number.parse::<usize>().ok());
            match index.and_then(|index| other.get(index)) {
                Some(segment) if path.starts_with("/b/") => Reply::ok(segment.clone()),
                _ => first.reply(request),
            }
        }
    })
    .await;
    let folder = support::folder("two-streams");
    let net = support::net();
    let options = FetchOptions::default();

    fetch(
        &net,
        &StreamRequest::new(server.url("/a/index.m3u8")),
        &folder,
        &options,
    )
    .await
    .unwrap();

    server.forget();
    let second = fetch(
        &net,
        &StreamRequest::new(server.url("/b/index.m3u8")),
        &folder,
        &options,
    )
    .await
    .unwrap();
    // Nothing of the first stream is taken for a piece of the second.
    assert_eq!(server.targets().len(), 7);
    for (index, path) in second.segments.iter().enumerate() {
        assert_eq!(
            std::fs::read(path).unwrap(),
            other[index],
            "segment {index}"
        );
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Two qualities of one video, `/720p/index.m3u8` and `/360p/index.m3u8`:
/// segments of the same names and the same sizes, with other bytes.
async fn two_qualities() -> (Server, Arc<Vod>, Arc<Vod>) {
    let high = Arc::new(Vod::ts(12));
    let mut low = Vod::ts(12);
    for (index, segment) in low.segments.iter_mut().enumerate() {
        *segment = support::ts_segment(500 + index, segment.len() / 188);
    }
    let low = Arc::new(low);
    for (a, b) in high.segments.iter().zip(&low.segments) {
        assert_eq!(a.len(), b.len());
        assert_ne!(a, b);
    }
    let server = Server::start({
        let (high, low) = (Arc::clone(&high), Arc::clone(&low));
        move |request| match request.path() {
            path if path.starts_with("/720p/") => high.reply(request),
            path if path.starts_with("/360p/") => low.reply(request),
            _ => Reply::status(404),
        }
    })
    .await;
    (server, high, low)
}

/// The exception that the README and [`Cancel`] name: the folder is not as it
/// was before when it held another stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_fetch_gives_up_the_pieces_of_another_stream() {
    let vod = Arc::new(Vod::ts(4));
    let server = Server::start({
        let vod = Arc::clone(&vod);
        move |request| {
            let reply = vod.reply(request);
            match segment_index(&request.target) {
                Some(_) if request.path().starts_with("/held/") => {
                    reply.delay(Duration::from_secs(3600))
                }
                _ => reply,
            }
        }
    })
    .await;
    let folder = support::folder("given-up");
    let net = support::net();
    let first = StreamRequest::new(server.url("/v/index.m3u8"));
    let fetched = fetch(&net, &first, &folder, &patient()).await.unwrap();
    assert_byte_exact(&fetched, &vod);

    server.forget();
    let other = numbered(&StreamRequest::new(server.url("/held/index.m3u8")), 2);
    let options = patient();
    let (ended, ()) = tokio::join!(fetch(&net, &other, &folder, &options), async {
        while asked(&server).is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        options.cancel.cancel();
    });
    assert!(matches!(ended, Err(StreamError::Cancelled)), "{ended:?}");
    // The files are still there, and nothing that lists them.
    let files = (0..4).map(|index| format!("seg-00000{index}.ts"));
    assert_eq!(names(&folder), files.collect());

    let again = numbered(&first, 3);
    let fetched = fetch(&net, &again, &folder, &patient()).await.unwrap();
    assert_eq!(asked_by(&server, 3), (0..4).collect());
    assert_byte_exact(&fetched, &vod);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_quality_with_the_same_names_and_sizes_is_downloaded_whole() {
    let (server, high, low) = two_qualities().await;
    let folder = support::folder("two-qualities");
    let net = support::net();
    let options = FetchOptions::default();

    // An empty identity text says nothing, so it changes nothing.
    for text in [None, Some("")] {
        let request = |path: &str| StreamRequest {
            identity: text.map(str::to_owned),
            ..StreamRequest::new(server.url(path))
        };
        let first = request("/720p/index.m3u8");
        let fetched = fetch(&net, &first, &folder, &options).await.unwrap();
        assert_byte_exact(&fetched, &high);

        server.forget();
        let second = request("/360p/index.m3u8");
        let fetched = fetch(&net, &second, &folder, &options).await.unwrap();
        // Every piece was asked for, in the second quality's folder.
        assert_eq!(asked(&server), (0..12).collect());
        assert!(server.targets().iter().all(|t| t.starts_with("/360p/")));
        assert_byte_exact(&fetched, &low);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pieces_of_one_identity_text_are_not_accepted_for_another() {
    let (server, high, low) = two_qualities().await;
    let folder = support::folder("two-texts");
    let net = support::net();
    let options = FetchOptions::default();

    let first = StreamRequest::new(server.url("/720p/index.m3u8")).identity("job 42, hls-720");
    let fetched = fetch(&net, &first, &folder, &options).await.unwrap();
    assert_byte_exact(&fetched, &high);

    server.forget();
    let second = StreamRequest::new(server.url("/360p/index.m3u8")).identity("job 42, hls-360");
    let fetched = fetch(&net, &second, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), (0..12).collect());
    assert_byte_exact(&fetched, &low);

    // Nor does a fetch without a text accept what a text vouched for, on
    // the very same links.
    server.forget();
    let plain = StreamRequest::new(server.url("/360p/index.m3u8"));
    let fetched = fetch(&net, &plain, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), (0..12).collect());
    assert_byte_exact(&fetched, &low);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_with_an_older_state_file_counts_as_empty() {
    let vod = Arc::new(Vod::ts(6));
    let server = slow_server(&vod, Duration::ZERO).await;
    let folder = support::folder("older-state");
    let net = support::net();
    let options = FetchOptions::default();
    let request = StreamRequest::new(server.url("/v/index.m3u8")).identity("job 42");
    fetch(&net, &request, &folder, &options).await.unwrap();

    // Everything is there and every line would match; only the header is
    // of the version whose identities said too little.
    let state = folder.join("stream.state");
    let text = std::fs::read_to_string(&state).unwrap();
    std::fs::write(
        &state,
        text.replace("allmedia-stream 2", "allmedia-stream 1"),
    )
    .unwrap();

    server.forget();
    let fetched = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_eq!(asked(&server), (0..6).collect());
    assert_byte_exact(&fetched, &vod);
    assert_eq!(recorded(&folder), (0..6).collect());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_fetches_into_one_folder_take_turns() {
    let vod = Arc::new(Vod::ts(30));
    let server = slow_server(&vod, Duration::from_millis(10)).await;
    let folder = support::folder("turns");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let (net, options) = (support::net(), patient());

    let (a, b) = tokio::join!(
        fetch(&net, &request, &folder, &options),
        fetch(&net, &request, &folder, &options)
    );
    // The one that came second found everything done: `asked` fails if a
    // piece was downloaded twice.
    assert_byte_exact(&a.unwrap(), &vod);
    assert_byte_exact(&b.unwrap(), &vod);
    assert_eq!(asked(&server), (0..30).collect());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_another_fetch_keeps_is_busy_and_stays_as_it_is() {
    let vod = Arc::new(Vod::ts(8));
    let server = slow_server(&vod, Duration::from_secs(3600)).await;
    let folder = support::folder("busy");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = support::net();
    let cancel = Cancel::new();
    let options = FetchOptions {
        cancel: cancel.clone(),
        ..FetchOptions::default()
    };

    let first = tokio::spawn({
        let (net, request, folder) = (net.clone(), request.clone(), folder.clone());
        async move { fetch(&net, &request, &folder, &options).await }
    });
    while server.targets().len() < 7 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let before = names(&folder);
    for wait in [Duration::ZERO, Duration::from_millis(50)] {
        let impatient = FetchOptions {
            folder_wait: wait,
            ..FetchOptions::default()
        };
        match fetch(&net, &request, &folder, &impatient).await {
            Err(StreamError::Busy { folder: named }) => assert_eq!(named, folder),
            other => panic!("expected a busy folder, got {other:?}"),
        }
    }
    // Waiting for the folder can be cancelled too. This one would wait for an
    // hour. It takes a few steps to come to that, and two for each look.
    let waiting = patient();
    let mut waits = pin!(fetch(&net, &request, &folder, &waiting));
    let early = steps(30, waits.as_mut()).await;
    assert!(early.is_none(), "{early:?}");
    waiting.cancel.cancel();
    // A minute only ends a hang.
    let result = tokio::time::timeout(Duration::from_secs(60), waits)
        .await
        .expect("cancelled, and still there after 60 s");
    assert!(matches!(result, Err(StreamError::Cancelled)), "{result:?}");
    assert_eq!(names(&folder), before);
    cancel.cancel();
    let first = first.await.unwrap();
    assert!(matches!(first, Err(StreamError::Cancelled)), "{first:?}");

    // Free again, and nothing of any of them is in it.
    assert_eq!(names(&folder), BTreeSet::new());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_dropped_again_and_again_ends_byte_exact() {
    let vod = Arc::new(Vod::ts(40));
    let server = slow_server(&vod, Duration::from_millis(3)).await;
    let folder = support::folder("dropped-often");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let (net, options) = (support::net(), patient());

    // Dropped one step later each time, and started again at once, until one
    // comes to its end.
    let mut complete = Vec::new();
    for fetches in 0.. {
        complete.push(listed(&folder).unwrap_or_default());
        let request = numbered(&request, fetches);
        let fetching = pin!(fetch(&net, &request, &folder, &options));
        if let Some(ended) = steps(fetches + 1, fetching).await {
            ended.unwrap();
            break;
        }
    }
    // What was complete when a fetch began is not asked for again by it.
    let again: Vec<(usize, usize)> = server
        .requests()
        .iter()
        .filter_map(|request| Some((number(request), segment_index(&request.target)?)))
        .filter(|(fetch, segment)| complete[*fetch].contains(segment))
        .collect();
    assert_eq!(again, [], "(fetch, segment) asked for again");
    let fetched = fetch(&net, &request, &folder, &options).await.unwrap();
    assert_byte_exact(&fetched, &vod);
    assert_eq!(part_files(&folder), Vec::<String>::new());
    std::fs::remove_dir_all(&folder).unwrap();
}
