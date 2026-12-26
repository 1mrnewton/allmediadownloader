//! Which bytes of a download are on disk: told while it runs, while it
//! rests, and after a restart.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreEvent, CoreHandle, JobId, JobProgress, JobRange, JobState,
    JobView,
};
use allmedia_extract::ExtractError;
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{av::*, *};
use tokio::sync::broadcast::{Receiver, error::RecvError};

const MIB: usize = 1024 * KIB;

struct Setup {
    cfg: CoreConfig,
    server: Server,
    site: Site,
    core: CoreHandle,
    _dir: TestDir,
}

async fn setup(name: &str, size: usize, connections: usize) -> Setup {
    let server = serve(ServerConfig::new(size)).await;
    let site = Site::new(|_| Err(ExtractError::NotFound));
    let dir = temp_dir(name);
    let mut cfg = config(&dir);
    cfg.connections = Some(connections);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    cfg.resume_on_start = false;
    let core = Core::spawn(cfg.clone()).await.unwrap();
    Setup {
        cfg,
        server,
        site,
        core,
        _dir: dir,
    }
}

impl Setup {
    /// Slow enough to be seen on its way, whatever the machine. The rest
    /// comes at once when a test says so.
    fn slow(&self, yes: bool) {
        let delay = if yes { 40 } else { 0 };
        self.server
            .state
            .chunk_delay_ms
            .store(delay, Ordering::SeqCst);
    }

    async fn add(&self, path: &str) -> JobId {
        let link = self.server.url_for(path);
        self.core.add(AddRequest::new(link)).await.unwrap()
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn pauses(&self, id: JobId) -> JobView {
        self.core.pause(id).await.unwrap();
        wait_for(&self.core, id, "pause", is(JobState::Paused)).await
    }

    async fn completes(&self, id: JobId) -> JobView {
        self.slow(false);
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }
}

/// In order, without a gap between two that touch, and as many bytes as the
/// job says it has.
fn check(ranges: &[JobRange], downloaded: u64, total: Option<u64>) {
    for range in ranges {
        assert!(range.start <= range.end, "{ranges:?}");
        assert!(range.start < range.end || range.is_writing, "{ranges:?}");
    }
    for pair in ranges.windows(2) {
        assert!(pair[0].end < pair[1].start, "{ranges:?}");
    }
    let held: u64 = ranges.iter().map(|range| range.end - range.start).sum();
    assert_eq!(held, downloaded, "{ranges:?}");
    let last = ranges.last().map_or(0, |range| range.end);
    assert!(total.is_none_or(|total| last <= total), "{ranges:?}");
}

/// The next progress that `f` accepts. Every one on the way is checked.
async fn progress_until(
    events: &mut Receiver<CoreEvent>,
    what: &str,
    f: impl Fn(&JobProgress) -> bool,
) -> JobProgress {
    let seen = async {
        loop {
            let batch = match events.recv().await {
                Ok(CoreEvent::Progress(batch)) => batch,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => panic!("the core has stopped"),
            };
            for p in batch {
                if let Some(ranges) = &p.ranges {
                    check(ranges, p.downloaded, p.total);
                }
                if f(&p) {
                    return p;
                }
            }
        }
    };
    let limit = Duration::from_secs(20);
    match tokio::time::timeout(limit, seen).await {
        Ok(p) => p,
        Err(_) => panic!("timed out waiting for {what}"),
    }
}

fn writing(p: &JobProgress) -> usize {
    let ranges = p.ranges.as_deref().unwrap_or_default();
    ranges.iter().filter(|range| range.is_writing).count()
}

/// The ranges of a job that rests.
fn at_rest(job: &JobView) -> Arc<[JobRange]> {
    let ranges = job.details.ranges.clone().unwrap();
    check(&ranges, job.downloaded, job.total);
    assert!(ranges.iter().all(|range| !range.is_writing), "{ranges:?}");
    ranges
}

#[tokio::test(flavor = "multi_thread")]
async fn eight_connections_are_eight_ranges_running_paused_and_restarted() {
    let mut s = setup("ranges-eight", 16 * MIB, 8).await;
    s.slow(true);
    let mut events = s.core.subscribe();
    let id = s.add("/file.bin").await;
    // All of them at once, each at a place of its own.
    let all = progress_until(&mut events, "eight heads", |p| {
        writing(p) == 8 && p.downloaded > 0
    })
    .await;
    assert_eq!(all.total, Some(16 * MIB as u64));
    let starts: Vec<u64> = all.ranges.unwrap().iter().map(|r| r.start).collect();
    let even: Vec<u64> = (0..8).map(|i| i * 2 * MIB as u64).collect();
    assert_eq!(starts, even);

    let paused = s.pauses(id).await;
    assert!(paused.downloaded > 0 && paused.downloaded < 16 * MIB as u64);
    let before = at_rest(&paused);
    assert!(before.len() >= 8, "{before:?}");

    s.restart().await;
    let restarted = job(&s.core, id).await;
    assert_eq!(restarted.downloaded, paused.downloaded);
    assert_eq!(at_rest(&restarted), before);

    // It goes on from there, and never says less.
    let mut events = s.core.subscribe();
    s.core.resume(id).await.unwrap();
    let on = progress_until(&mut events, "heads", |p| writing(p) > 0).await;
    assert!(on.downloaded >= paused.downloaded, "{on:?}");

    let done = s.completes(id).await;
    assert_eq!(done.details.ranges, None, "there is nothing left to tell");
    let file = std::fs::read(done.dest.unwrap()).unwrap();
    assert!(file == *s.server.body);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_and_its_sound_are_one_row_of_ranges() {
    let mut s = setup("ranges-pair", KIB, 4).await;
    let sound = fixture("aac.m4a");
    let len = 9 * MIB as u64;
    s.server
        .add_body("/v.mp4", padded(fixture("h264.mp4"), 9 * MIB), "\"v\"");
    s.server.add_body("/a.m4a", sound.clone(), "\"a\"");
    s.server
        .set_chunk_delay("/v.mp4", Duration::from_millis(40));
    let pair = vec![
        h264("v", 1080, s.server.url_for("/v.mp4")),
        aac("a", s.server.url_for("/a.m4a")),
    ];
    s.site.set(move |url| page(url, "Sunset", pair.clone()));

    let mut events = s.core.subscribe();
    let id = s.add("/watch/1").await;
    let end = len + sound.len() as u64;
    let running = progress_until(&mut events, "all of the sound", |p| {
        let ranges = p.ranges.as_deref().unwrap_or_default();
        writing(p) > 1 && ranges.last().is_some_and(|last| last.end == end)
    })
    .await;
    assert_eq!(running.total, Some(end));

    let paused = s.pauses(id).await;
    let before = at_rest(&paused);
    assert_eq!(before.last().unwrap().end, end);
    s.restart().await;
    let restarted = job(&s.core, id).await;
    assert_eq!(restarted.downloaded, paused.downloaded);
    assert_eq!(at_rest(&restarted), before);

    s.server.set_chunk_delay("/v.mp4", Duration::ZERO);
    s.core.resume(id).await.unwrap();
    assert_eq!(s.completes(id).await.details.ranges, None);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_has_no_ranges() {
    let s = setup("ranges-stream", KIB, 4).await;
    let stream = serve_stream(&s.server, "/hls/", "");
    s.site
        .set(move |url| page(url, "Sunset", vec![hls("h", 720, stream.clone())]));
    let mut events = s.core.subscribe();
    let id = s.add("/watch/1").await;
    let done = wait_for(&s.core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.details.ranges, None);
    s.core.shutdown().await.unwrap();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Progress(batch) = event {
            assert!(batch.iter().all(|p| p.ranges.is_none()), "{batch:?}");
        }
    }
}

/// It starts over after a pause, so there is nothing to show then.
#[tokio::test(flavor = "multi_thread")]
async fn without_range_requests_a_file_is_one_range_from_the_start() {
    let s = setup("ranges-whole", 4 * MIB, 8).await;
    s.server.state.ranges.store(false, Ordering::SeqCst);
    s.slow(true);
    let mut events = s.core.subscribe();
    let id = s.add("/file.bin").await;
    let running = progress_until(&mut events, "its one head", |p| {
        writing(p) == 1 && p.downloaded > 0
    })
    .await;
    let ranges = running.ranges.unwrap();
    assert_eq!((ranges.len(), ranges[0].start), (1, 0));

    let paused = s.pauses(id).await;
    assert_eq!(paused.downloaded, 0);
    assert_eq!(paused.details.ranges, None);
    s.core.shutdown().await.unwrap();
}
