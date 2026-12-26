//! Cancelling before the first piece is there: once the fetch has said that
//! it is cancelled, nothing of it is left and nothing more happens.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use allmedia_net::Net;
use allmedia_stream::{Cancel, FetchOptions, Fetched, StreamError, StreamRequest, dash, fetch};
use support::{Reply, Server, playlist};

/// How many times a fetch is cancelled.
const ROUNDS: usize = 300;

/// The latest a fetch is cancelled after its start, also when the machine was
/// slow to get one going. So this is what bounds the time the test takes.
const LATEST: Duration = Duration::from_millis(50);

const PLAYLIST: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
    #EXTINF:4,\nseg-0.ts\n#EXTINF:4,\nseg-1.ts\n#EXT-X-ENDLIST\n";

const MANIFEST: &str = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
    mediaPresentationDuration="PT8S"><Period><AdaptationSet mimeType="video/mp4">
    <Representation id="v" bandwidth="1000"><SegmentTemplate media="seg-$Number$.m4s"
    initialization="init.mp4" startNumber="0" duration="4"/></Representation>
    </AdaptationSet></Period></MPD>"#;

/// Numbers that look random and are the same in every run.
struct Numbers(u64);

impl Numbers {
    /// From 0 up to `end`, without it.
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % end.max(1)
    }
}

/// A stream of two pieces or three, as HLS or as DASH. Under `/held/` no
/// piece ever comes, under `/open/` all do.
async fn stream(
    server: &Server,
    net: &Net,
    round: usize,
    under: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    if round.is_multiple_of(2) {
        let request = StreamRequest::new(server.url(&format!("/{under}/index.m3u8")));
        fetch(net, &request, folder, options).await
    } else {
        let request = StreamRequest::new(server.url(&format!("/{under}/manifest.mpd")));
        dash::fetch(net, &request, "v", folder, options).await
    }
}

/// Waits to the microsecond, and asleep for nearly all of it: who sleeps is
/// woken a little late, so only the end is waited out awake.
fn wait(time: Duration) {
    const AWAKE: Duration = Duration::from_micros(200);
    let started = Instant::now();
    loop {
        let left = time.saturating_sub(started.elapsed());
        if left.is_zero() {
            return;
        }
        match left.checked_sub(AWAKE) {
            Some(asleep) if !asleep.is_zero() => std::thread::sleep(asleep),
            _ => std::thread::yield_now(),
        }
    }
}

/// Looks often, but sleeps in between.
fn wait_for(what: impl Fn() -> bool) {
    while !what() {
        std::thread::sleep(Duration::from_micros(20));
    }
}

fn names(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fetch_cancelled_at_any_moment_leaves_no_folder_and_no_lock() {
    let lists = Arc::new(AtomicUsize::new(0));
    let pieces = Arc::new(AtomicUsize::new(0));
    let server = Server::start({
        let (lists, pieces) = (Arc::clone(&lists), Arc::clone(&pieces));
        move |request| {
            let path = request.path();
            if path.ends_with(".m3u8") || path.ends_with(".mpd") {
                lists.fetch_add(1, Ordering::SeqCst);
            } else {
                pieces.fetch_add(1, Ordering::SeqCst);
            }
            match path {
                "/held/index.m3u8" | "/open/index.m3u8" => playlist(PLAYLIST),
                "/held/manifest.mpd" | "/open/manifest.mpd" => Reply::ok(MANIFEST),
                _ if path.starts_with("/held/") => {
                    Reply::ok("never").delay(Duration::from_secs(3600))
                }
                _ => Reply::ok(support::bytes(path.len(), 500)),
            }
        }
    })
    .await;
    let net = support::net();
    let place = support::folder("cancel");
    // A folder that is not there, and one above it that is not either.
    let folder = place.join("show/video");

    // How long it takes from the start to the first request for a piece. The
    // time in the middle: one that was held up says nothing about the others.
    let mut times = Vec::new();
    for round in 0..20 {
        let options = FetchOptions::default();
        let (before, started) = (pieces.load(Ordering::SeqCst), Instant::now());
        let (_, took) = tokio::join!(
            stream(&server, &net, round, "held", &folder, &options),
            async {
                while pieces.load(Ordering::SeqCst) == before {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                let took = started.elapsed();
                options.cancel.cancel();
                took
            }
        );
        times.push(took);
    }
    times.sort_unstable();
    let whole = times[times.len() / 2].min(LATEST);

    let mut numbers = Numbers(0x2545_f491_4f6c_dd1d);
    let (mut before_the_folder, mut with_the_folder) = (0, 0);
    for round in 0..ROUNDS {
        // A folder the caller made is there afterwards too, and empty.
        let was_there = round % 6 >= 4;
        if was_there {
            std::fs::create_dir_all(&folder).unwrap();
        }

        let cancel = Cancel::new();
        let options = FetchOptions {
            cancel: cancel.clone(),
            ..FetchOptions::default()
        };
        // At any time from the start on, or close to one of the two moments
        // that matter: the playlist was asked for, and soon after that the
        // folder is there. From a thread of its own, because the timer of the
        // runtime knows only whole milliseconds.
        let after = Duration::from_nanos(numbers.below(whole.as_nanos() as u64));
        let close = Duration::from_micros(numbers.below(1500));
        let stopper = std::thread::spawn({
            let (lists, folder) = (Arc::clone(&lists), folder.clone());
            let listed = lists.load(Ordering::SeqCst);
            move || {
                match round / 6 % 3 {
                    0 => wait(after),
                    1 => {
                        wait_for(|| lists.load(Ordering::SeqCst) > listed);
                        wait(close);
                    }
                    _ => {
                        wait_for(|| lists.load(Ordering::SeqCst) > listed && folder.exists());
                        wait(close);
                    }
                }
                let there = folder.exists();
                cancel.cancel();
                there
            }
        });
        let ended = stream(&server, &net, round, "held", &folder, &options).await;
        assert!(
            matches!(ended, Err(StreamError::Cancelled)),
            "round {round}: {ended:?}"
        );

        let left = || {
            let shown = if was_there { &folder } else { &place };
            assert_eq!(names(shown), [""; 0], "round {round}");
        };
        left();
        match stopper.join().unwrap() {
            _ if was_there => {}
            true => with_the_folder += 1,
            false => before_the_folder += 1,
        }
        // Nor does anything come later.
        if round % 3 == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
            left();
        }

        // The next fetch gets the folder at once: it does not wait at all.
        let at_once = FetchOptions {
            folder_wait: Duration::ZERO,
            ..FetchOptions::default()
        };
        let fetched = stream(&server, &net, round, "open", &folder, &at_once).await;
        let fetched = fetched.unwrap_or_else(|error| panic!("round {round}: {error}"));
        assert_eq!(fetched.segments.len(), 2);
        assert!(fetched.segments.iter().all(|path| path.exists()));
        std::fs::remove_dir_all(place.join("show")).unwrap();
    }
    assert!(
        before_the_folder > 0 && with_the_folder > 0,
        "{before_the_folder} before the folder was there, {with_the_folder} after"
    );
    println!("{before_the_folder} before the folder was there, {with_the_folder} after");
    std::fs::remove_dir_all(&place).unwrap();
}
