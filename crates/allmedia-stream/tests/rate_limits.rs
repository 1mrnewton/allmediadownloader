//! Servers that want fewer requests, for the pieces of a stream, its playlist
//! and its index: with a long wait, with a short one, and without saying how
//! long.
//!
//! The waits are the ones the apps have. The clock that they go by is stopped
//! and moved on, so that nobody sits them out.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_stream::{
    FetchOptions, Fetched, PieceError, StreamError, StreamRequest, dash, fetch, kept,
};
use support::{
    ATTEMPTS, Reply, Request, Server, Vod, patient_net, segment_index, soon, turned_away,
};
use tokio::sync::Notify;

const PARALLEL: usize = 6;
const HOUR: Duration = Duration::from_secs(3600);

/// A server of `vod` that answers a request for a segment with what `segment`
/// says, if it says something. That is told how many came before.
async fn serve(
    vod: &Arc<Vod>,
    segment: impl Fn(&Request, usize) -> Option<Reply> + Send + Sync + 'static,
) -> Server {
    let (vod, asked) = (Arc::clone(vod), AtomicUsize::new(0));
    Server::start(move |request| {
        if segment_index(&request.target).is_none() {
            return vod.reply(request);
        }
        let before = asked.fetch_add(1, Ordering::SeqCst);
        segment(request, before).unwrap_or_else(|| vod.reply(request))
    })
    .await
}

async fn run(
    server: &Server,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let net = patient_net();
    soon("the end", fetch(&net, &request, folder, options)).await
}

fn segments_asked(server: &Server) -> Vec<usize> {
    let targets = server.targets();
    targets.iter().filter_map(|t| segment_index(t)).collect()
}

#[track_caller]
fn assert_complete(fetched: &Fetched, vod: &Vod) {
    let there: Vec<_> = (fetched.segments.iter())
        .map(|path| std::fs::read(path).unwrap())
        .collect();
    assert_eq!(there, vod.segments);
}

/// The wait of a fetch that ended because of it.
#[track_caller]
fn limited(result: Result<Fetched, StreamError>) -> Option<Duration> {
    match result {
        Err(StreamError::RateLimited { wait, answer }) => {
            assert_eq!(answer.status().unwrap().as_u16(), 429);
            wait
        }
        other => panic!("expected a limit, got {other:?}"),
    }
}

#[track_caller]
fn assert_about(wait: Option<Duration>, asked: Duration) {
    let wait = wait.unwrap();
    assert!(
        wait <= asked && wait + Duration::from_secs(60) > asked,
        "{wait:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_that_asks_for_an_hour_gets_one_request_per_worker() {
    let vod = Arc::new(Vod::ts(20));
    let server = serve(&vod, |_, _| Some(turned_away(429, Some("3600")))).await;
    let folder = support::folder("rate-hour");
    let options = FetchOptions::default();
    let ended = run(&server, &folder, &options).await;
    assert!(
        ended
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("is limiting downloads")
    );
    assert_about(limited(ended), HOUR);
    let asked = segments_asked(&server).len();
    assert!(asked <= PARALLEL, "{asked}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The others wait for the one slot of the host when the first is refused.
#[tokio::test(start_paused = true)]
async fn who_waits_for_a_slot_does_not_ask_a_server_that_was_closed_meanwhile() {
    let vod = Arc::new(Vod::ts(20));
    let server = serve(&vod, |_, _| Some(turned_away(429, Some("3600")))).await;
    let folder = support::folder("rate-slot");
    let request = StreamRequest::new(server.url("/v/index.m3u8"));
    let (net, options) = (patient_net(), FetchOptions::default());
    net.limiter().set_max_per_host(1);
    let fetched = fetch(&net, &request, &folder, &options);
    assert_about(limited(soon("the end", fetched).await), HOUR);
    assert_eq!(segments_asked(&server).len(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn what_is_complete_is_kept_and_the_next_fetch_goes_on() {
    let vod = Arc::new(Vod::ts(20));
    let refuses = Arc::new(AtomicBool::new(true));
    let server = serve(&vod, {
        let refuses = Arc::clone(&refuses);
        move |_, before| {
            let refuses = before >= 8 && refuses.load(Ordering::SeqCst);
            refuses.then(|| turned_away(503, Some("3600")))
        }
    })
    .await;
    let folder = support::folder("rate-kept");
    match run(&server, &folder, &FetchOptions::default()).await {
        Err(StreamError::RateLimited { wait, answer }) => {
            assert_eq!(answer.status().unwrap().as_u16(), 503);
            assert_about(wait, HOUR);
        }
        other => panic!("expected a limit, got {other:?}"),
    }
    assert_eq!(kept(&folder).unwrap().pieces, 8);
    // Each worker is refused once at the most.
    let asked = segments_asked(&server).len();
    assert!(asked <= 8 + PARALLEL, "{asked}");

    server.forget();
    refuses.store(false, Ordering::SeqCst);
    let fetched = run(&server, &folder, &FetchOptions::default()).await;
    assert_complete(&fetched.unwrap(), &vod);
    assert_eq!(segments_asked(&server).len(), 12);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_one_that_is_served_brings_the_pieces_of_the_others() {
    let vod = Arc::new(Vod::ts(20));
    let refused = Arc::new(Notify::new());
    // The first request is held until all others are turned away.
    let server = serve(&vod, {
        let (vod, refused) = (Arc::clone(&vod), Arc::clone(&refused));
        move |request, before| match before {
            0 => Some(vod.reply(request).after(&refused)),
            1..PARALLEL => {
                if before == PARALLEL - 1 {
                    refused.notify_one();
                }
                Some(turned_away(429, Some("3600")))
            }
            _ => None,
        }
    })
    .await;
    let folder = support::folder("rate-one");
    let fetched = run(&server, &folder, &FetchOptions::default()).await;
    assert_complete(&fetched.unwrap(), &vod);
    // Nobody else came again: each piece was asked for once, and those that
    // were refused once more.
    assert_eq!(segments_asked(&server).len(), 20 + PARALLEL - 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_short_wait_is_sat_out() {
    let vod = Arc::new(Vod::ts(12));
    let server = serve(&vod, |request, _| {
        (request.nth == 0).then(|| turned_away(429, Some("2")))
    })
    .await;
    let folder = support::folder("rate-short");
    let begun = tokio::time::Instant::now();
    let fetched = run(&server, &folder, &FetchOptions::default()).await;
    assert_complete(&fetched.unwrap(), &vod);
    assert!(
        begun.elapsed() >= Duration::from_secs(4),
        "{:?}",
        begun.elapsed()
    );
    assert_eq!(segments_asked(&server).len(), 24);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn without_a_time_the_requests_are_counted() {
    let vod = Arc::new(Vod::ts(20));
    for status in [429, 503] {
        let server = serve(&vod, move |_, _| Some(turned_away(status, None))).await;
        let folder = support::folder(&format!("rate-none-{status}"));
        let ended = run(&server, &folder, &FetchOptions::default()).await;
        match status {
            429 => assert_eq!(limited(ended), None),
            _ => assert!(
                matches!(
                    ended,
                    Err(StreamError::Piece {
                        cause: PieceError::Status(503),
                        ..
                    })
                ),
                "{ended:?}"
            ),
        }
        // Everybody once, and then one of them twice more.
        let asked = segments_asked(&server).len();
        assert!(asked <= ATTEMPTS * (PARALLEL + 2), "{status}: {asked}");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_busy_for_a_while_is_waited_for() {
    let vod = Arc::new(Vod::ts(20));
    // Longer than the client repeats a request by itself.
    let server = serve(&vod, |_, before| {
        (before < ATTEMPTS * PARALLEL).then(|| turned_away(503, None))
    })
    .await;
    let folder = support::folder("rate-while");
    let options = FetchOptions::default();
    let fetched = run(&server, &folder, &options).await;
    assert_complete(&fetched.unwrap(), &vod);
    assert_eq!(segments_asked(&server).len(), 20 + ATTEMPTS * PARALLEL);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_playlist_is_asked_for_once_when_the_server_wants_an_hour() {
    for (wait, asked) in [(Some("3600"), 1), (None, ATTEMPTS)] {
        let server = Server::start(move |_| turned_away(429, wait)).await;
        let folder = support::folder("rate-playlist");
        let ended = limited(run(&server, &folder, &FetchOptions::default()).await);
        match wait {
            Some(_) => assert_about(ended, HOUR),
            None => assert_eq!(ended, None),
        }
        assert_eq!(server.requests().len(), asked);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_refuses_the_index_is_not_asked_for_the_file() {
    let manifest = "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" \
         mediaPresentationDuration=\"PT12S\"><Period><AdaptationSet mimeType=\"video/mp4\">\
         <Representation id=\"v\" bandwidth=\"1000\"><BaseURL>all.mp4</BaseURL>\
         <SegmentBase indexRange=\"100-199\"><Initialization range=\"0-99\"/></SegmentBase>\
         </Representation></AdaptationSet></Period></MPD>";
    let server = Server::start(move |request| match request.path() {
        "/d/v.mpd" => Reply::ok(manifest),
        _ => turned_away(429, Some("3600")),
    })
    .await;
    let folder = support::folder("rate-index");
    let request = StreamRequest::new(server.url("/d/v.mpd"));
    let (net, options) = (patient_net(), FetchOptions::default());
    let fetched = dash::fetch(&net, &request, "v", &folder, &options);
    assert_about(limited(soon("the end", fetched).await), HOUR);
    assert_eq!(server.targets(), ["/d/v.mpd", "/d/all.mp4"]);
    std::fs::remove_dir_all(&folder).unwrap();
}
