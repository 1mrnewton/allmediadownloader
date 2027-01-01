//! Downloads made of several parts: a video and its sound in two files, and
//! HLS streams. The parts are real, and the results are read back.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreEvent, CoreHandle, FailureKind, JobId, JobState, JobView,
    MediaRouter,
};
use allmedia_extract::{ExtractError, Url, types::Format};
use allmedia_media::{AudioCodec, MediaError};
use allmedia_store::{JobRecord, ProgressUpdate, Store};
use allmedia_testkit::{Gate as Hold, Page, Server, ServerConfig, serve, serve_pages_logged};
use support::{av::*, *};
use tokio::time::timeout;

const VIDEO: &str = "/v.mp4?sig=1";
const SOUND: &str = "/a.m4a?sig=1";

/// A database that cannot be told that a job is complete until it has the
/// setting `max_active`: with it, the app is cut off right after a file got
/// its place. It is the first version of the schema, and
///
/// ```sql
/// CREATE TRIGGER refuse_completion BEFORE UPDATE OF state ON jobs
/// WHEN NEW.state LIKE '%completed%'
/// AND NOT EXISTS (SELECT 1 FROM settings WHERE key = 'max_active')
/// BEGIN SELECT RAISE(ABORT, 'database or disk is full'); END;
/// ```
const REFUSES_COMPLETION: &[u8] = include_bytes!("fixtures/refuses-completion.sqlite3");

/// Long enough to be stopped on the way: see [`Setup::half_way`] and
/// [`hold_back`].
const LONG: usize = 9 * 1024 * KIB;

/// One site with one page, and the core that downloads from it.
struct Setup {
    server: Server,
    site: Site,
    /// What the page offers.
    formats: Arc<Mutex<Vec<Format>>>,
    cfg: CoreConfig,
    core: CoreHandle,
    /// What keeps a video from getting any further: see [`Setup::half_way`].
    held: Mutex<Vec<Hold>>,
    dir: TestDir,
}

impl Setup {
    /// The core starts with what `change` makes of the config.
    async fn new(name: &str, change: impl FnOnce(&mut CoreConfig)) -> Self {
        let server = serve(ServerConfig::new(KIB)).await;
        let formats = Arc::new(Mutex::new(Vec::new()));
        let site = Site::new({
            let formats = formats.clone();
            move |url| page(url, "Sunset", formats.lock().unwrap().clone())
        });
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        assert_eq!(cfg.format, None, "the best there is");
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.extractors = site.registry();
        change(&mut cfg);
        let core = Core::spawn(cfg.clone()).await.unwrap();
        Self {
            server,
            site,
            formats,
            cfg,
            core,
            held: Mutex::default(),
            dir,
        }
    }

    /// The page offers a video of `len` bytes and its sound.
    fn offer_pair(&self, len: usize) {
        let video = padded(fixture("h264.mp4"), len);
        self.server.add_body(VIDEO, video, "\"v\"");
        self.server.add_body(SOUND, fixture("aac.m4a"), "\"a\"");
        self.offer(vec![
            h264("v1080", 1080, self.server.url_for(VIDEO)),
            aac("sound", self.server.url_for(SOUND)),
        ]);
    }

    /// The same, with sound that is not what it is taken for: its codec is
    /// not said, and it is MP3.
    fn offer_odd_pair(&self) {
        self.offer_pair(200 * KIB);
        self.server.add_body(SOUND, mp3_in_mp4(), "\"mp3\"");
        self.formats.lock().unwrap()[1].acodec = None;
    }

    fn offer(&self, formats: Vec<Format>) {
        *self.formats.lock().unwrap() = formats;
    }

    async fn add(&self) -> JobId {
        let page = format!("{}/watch/1", self.server.base);
        self.core.add(AddRequest::new(page)).await.unwrap()
    }

    /// A job for a pair whose sound is complete. The server sends no more than
    /// 1 MiB of the video on each connection until [`Setup::go_on`].
    async fn half_way(&self) -> JobId {
        self.offer_pair(LONG);
        let hold = self.server.hold(VIDEO, 1024 * KIB as u64);
        self.held.lock().unwrap().push(hold);
        let id = self.add().await;
        // It has this name when all of it is there.
        let sound = self.work(id).join("part-1.media");
        wait_until("the sound", || sound.exists()).await;
        let sound = fixture("aac.m4a").len() as u64;
        wait_for(&self.core, id, "some of the video", |j| {
            j.downloaded > sound + 256 * KIB as u64
        })
        .await;
        id
    }

    /// The server sends all of the video again. Of the transfers it held,
    /// nothing more comes.
    fn go_on(&self) {
        self.server.cut_connections();
        for hold in self.held.lock().unwrap().drain(..) {
            hold.open();
        }
    }

    /// Where the parts of a job are.
    fn work(&self, id: JobId) -> PathBuf {
        self.dir.join(format!("downloads/.amd-{id}"))
    }

    /// The core stops and another one starts with the same database.
    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }

    /// The finished file is this movie, and it is the only thing there.
    async fn is_all_there_is(&self, id: JobId, expected: &Movie) -> JobView {
        let done = self.completes(id).await;
        let bytes = std::fs::read(done.dest.as_ref().unwrap()).unwrap();
        assert_eq!(movie(&bytes), *expected);
        assert_eq!(bytes.len() as u64, done.downloaded);
        assert_eq!(done.total, Some(done.downloaded));
        assert_eq!(self.files(), [done.name.as_str()]);
        done
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.dir.join("downloads"))
    }

    fn requests_to(&self, path: &str) -> usize {
        self.server.state.requests_to(path).len()
    }
}

fn gated(gate: &Gate) -> impl FnOnce(&mut CoreConfig) {
    let router = gate.router();
    move |cfg| cfg.media = Some(router)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_video_and_its_sound_become_one_file() {
    let s = Setup::new("parts-pair", |_| {}).await;
    let mut events = s.core.subscribe();
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    let done = s.is_all_there_is(id, &joined()).await;
    assert_eq!(done.name, "Sunset.mp4");
    assert_eq!(done.details.format.as_deref(), Some("1080p mp4"));

    // On the way it was one download: what it told adds up over both parts.
    let whole = (200 * KIB + fixture("aac.m4a").len()) as u64;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Progress(batch) = event {
            for progress in batch {
                assert!(progress.downloaded <= whole, "{progress:?}");
                assert!(progress.total.is_none_or(|total| total == whole));
            }
        }
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_becomes_one_file() {
    let s = Setup::new("parts-hls", |_| {}).await;
    let stream = serve_stream(&s.server, "/hls/", "");
    s.offer(vec![hls("hls-720", 720, stream)]);
    let id = s.add().await;
    let done = s.is_all_there_is(id, &streamed()).await;
    assert_eq!(done.name, "Sunset.mp4");
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));
    assert_eq!(
        movie(&std::fs::read(done.dest.unwrap()).unwrap())
            .sound
            .len(),
        1
    );
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_playlist_of_a_plain_link_becomes_one_file() {
    // As a user pastes it, with nothing said about codecs.
    let mut pages = vec![Page::new(
        "/live/show.m3u8",
        "application/vnd.apple.mpegurl",
        playlist("", ""),
    )];
    for piece in PIECES {
        let body = fixture(&format!("segments/{piece}"));
        pages.push(Page::new(&format!("/live/{piece}"), "video/mp4", body));
    }
    let server = serve_pages_logged(pages).await;
    let s = Setup::new("parts-link", |_| {}).await;
    let link = format!("{}/live/show.m3u8", server.base);
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let done = s.is_all_there_is(id, &streamed()).await;
    assert!(done.name.ends_with(".mp4"), "{}", done.name);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_stream_of_only_pictures_or_only_sound_is_taken_as_it_is() {
    let s = Setup::new("parts-link-alone", |_| {}).await;
    for (name, video, sound) in [("h264.frag.mp4", 1, 0), ("aac.frag.m4a", 0, 1)] {
        let file = fixture(name);
        // The first fragment starts where the length of its box is.
        let split = file.windows(4).position(|w| w == b"moof").unwrap() - 4;
        let folder = format!("/{name}");
        let (init, media) = file.split_at(split);
        for (piece, body) in [("init.mp4", init), ("seg.m4s", media)] {
            let path = format!("{folder}/{piece}");
            s.server.add_body(&path, body.to_vec(), "\"p\"");
        }
        let list = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:9\n\
                    #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:9,\nseg.m4s\n#EXT-X-ENDLIST\n";
        let path = format!("{folder}/index.m3u8");
        s.server.add_body(&path, list.into(), "\"l\"");
        let link = s.server.url_for(&path);
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        let done = s.completes(id).await;
        let made = movie(&std::fs::read(done.dest.unwrap()).unwrap());
        assert_eq!((made.video.len(), made.sound.len()), (video, sound));
    }
    assert_eq!(s.files().len(), 2, "{:?}", s.files());
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_pair_goes_on_after_a_restart() {
    // One for the picture, which is held, and one for the sound beside it.
    let two = |cfg: &mut CoreConfig| cfg.connections = Some(2);
    let mut s = Setup::new("parts-resume", two).await;
    let id = s.half_way().await;
    s.core.pause(id).await.unwrap();
    let paused = wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    let sound = fixture("aac.m4a").len();
    assert_eq!(paused.total, Some((LONG + sound) as u64));
    assert_eq!(s.files(), [format!(".amd-{id}")]);

    s.restart().await;
    let still = job(&s.core, id).await;
    assert_eq!(
        (still.state, still.downloaded),
        (JobState::Paused, paused.downloaded)
    );
    s.go_on();
    let from = s.server.state.range_log.lock().unwrap().len();
    let sound_before = s.requests_to(SOUND);
    let video_before = s.server.state.bytes_served_on(VIDEO);
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, &joined()).await;

    // The sound was complete, and nothing was asked for again of what was
    // there of the video. How it came is not said: the picture has both
    // connections if the sound was there before it began.
    assert_eq!(s.requests_to(SOUND), sound_before);
    let had = paused.details.ranges.expect("what is there");
    let asked = ranges_since(&s.server, from);
    let first = |range: &String| {
        let (first, _) = range.strip_prefix("bytes=")?.split_once('-')?;
        first.parse::<u64>().ok()
    };
    assert!(!asked.is_empty());
    for range in &asked {
        let first = first(range).unwrap();
        let is_there = had.iter().any(|h| (h.start..h.end).contains(&first));
        assert!(!is_there, "{range} of {had:?}");
    }
    let rest = LONG as u64 - (paused.downloaded - sound as u64);
    let served = s.server.state.bytes_served_on(VIDEO) - video_before;
    assert!(served >= rest, "{served} of {rest}");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_stream_goes_on_under_a_fresh_link() {
    let mut s = Setup::new("parts-hls-resume", |_| {}).await;
    let old = serve_stream(&s.server, "/hls/", "?sig=1");
    // The last segment is not to be had before the pause.
    let body = padded(fixture("segments/seg2.m4s"), 4 * 1024 * KIB);
    let last = "/hls/seg2.m4s?sig=1";
    s.server.add_body(last, body.clone(), "\"piece\"");
    s.server.hold(last, 1024 * KIB as u64);
    s.offer(vec![hls("hls-720", 720, old)]);
    let id = s.add().await;
    // A piece that is in this list, with the end of its line, is not asked
    // for again. Bytes would not tell: those of the last one count from the
    // start.
    let list = s.work(id).join("part-0/stream.state");
    wait_until("the other pieces", || {
        let list = std::fs::read_to_string(&list).unwrap_or_default();
        let complete = ["init.mp4", "seg-000000.m4s", "seg-000001.m4s"];
        complete.iter().all(|name| {
            let mut lines = list.split_inclusive('\n');
            lines.any(|line| line.starts_with(name) && line.ends_with('\n'))
        })
    })
    .await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;

    s.restart().await;
    let fresh = serve_stream(&s.server, "/hls/", "?sig=2");
    s.server.add_body("/hls/seg2.m4s?sig=2", body, "\"piece\"");
    s.offer(vec![hls("hls-720", 720, fresh)]);
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, &streamed()).await;
    for piece in &PIECES[..3] {
        assert_eq!(s.requests_to(&format!("/hls/{piece}?sig=2")), 0, "{piece}");
    }
    assert!(s.requests_to("/hls/seg2.m4s?sig=2") > 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_with_files_leaves_nothing() {
    let gate = Gate::shut();
    let s = Setup::new("parts-remove", gated(&gate)).await;
    let gone = async |id| {
        s.core.remove(id, true).await.unwrap();
        wait_until("an empty folder", || s.files().is_empty()).await;
        assert!(s.core.list().await.unwrap().is_empty());
    };
    // During the download.
    let id = s.half_way().await;
    gone(id).await;

    // Paused, with nothing running.
    let id = s.half_way().await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    assert!(!s.files().is_empty());
    gone(id).await;

    // While the file is being made.
    s.go_on();
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    wait_for(&s.core, id, "the finish", is(JobState::Finalizing)).await;
    wait_until("the finish has begun", || gate.begun() == 1).await;
    assert!(!s.files().is_empty());
    gone(id).await;

    // Finished.
    gate.open();
    let id = s.add().await;
    s.completes(id).await;
    gone(id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_during_the_finish_ends_in_time_and_the_job_completes_later() {
    let gate = Gate::shut();
    let mut s = Setup::new("parts-shutdown", |cfg| {
        gated(&gate)(cfg);
        // Nobody gives up on a finish that does not stop.
        cfg.waits.shutdown = Duration::from_secs(3600);
    })
    .await;
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    let finishing = wait_for(&s.core, id, "the finish", is(JobState::Finalizing)).await;
    let whole = (200 * KIB + fixture("aac.m4a").len()) as u64;
    assert_eq!(
        (finishing.downloaded, finishing.total),
        (whole, Some(whole))
    );
    wait_until("the finish has begun", || gate.begun() == 1).await;
    // It cannot be paused any more, only stopped.
    assert!(s.core.pause(id).await.is_err());

    // The shutdown ends because the finish was told to stop and has done so:
    // what it had begun to write is gone.
    let begun = || {
        let mut files = s.files().into_iter();
        files.any(|name| name.ends_with(".7-1.part"))
    };
    assert!(begun());
    timeout(LONGEST_WAIT, s.core.shutdown())
        .await
        .expect("the shutdown is not over after 60 s: it hangs")
        .unwrap();
    assert!(!begun());

    gate.open();
    let requests = (s.requests_to(VIDEO), s.requests_to(SOUND));
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    s.is_all_there_is(id, &joined()).await;
    assert_eq!((s.requests_to(VIDEO), s.requests_to(SOUND)), requests);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_during_the_finish_costs_only_the_finish() {
    let gate = Gate::shut();
    let s = Setup::new("parts-crash", gated(&gate)).await;
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    wait_for(&s.core, id, "the finish", is(JobState::Finalizing)).await;
    wait_until("the finish has begun", || gate.begun() == 1).await;
    // What is on disk at this moment is what a crash leaves.
    let after = temp_dir("parts-crash-after");
    copy(&s.dir, &after);
    s.core.shutdown().await.unwrap();

    let store = Store::open(&after.join("amd.sqlite3")).unwrap();
    let saved = store.get_job(id).await.unwrap().unwrap();
    assert_eq!(saved.state, JobState::Finalizing);
    drop(store);
    // The copy is the same folder to the job: it is put where it was.
    std::fs::remove_dir_all(s.dir.join("downloads")).unwrap();
    copy(&after, &s.dir);
    gate.open();
    let requests = s.requests_to(VIDEO);
    let s = Setup {
        core: Core::spawn(s.cfg.clone()).await.unwrap(),
        ..s
    };
    s.is_all_there_is(id, &joined()).await;
    assert_eq!(s.requests_to(VIDEO), requests);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_the_file_got_its_place_costs_nothing() {
    let mut s = Setup::new("parts-placed", |cfg| {
        std::fs::write(cfg.database.as_ref().unwrap(), REFUSES_COMPLETION).unwrap();
    })
    .await;
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    let done = s.completes(id).await;
    let work = format!(".amd-{id}");
    // Nothing on disk says that it is complete but the note in the folder.
    assert_eq!(s.files(), [work.as_str(), "Sunset.mp4"]);
    let left = files_in(&s.dir.join("downloads").join(&work));
    assert_eq!(left, ["assembly.lock", "output.json"], "the parts are gone");
    assert!(s.core.shutdown().await.is_err(), "it could not be saved");

    // The job runs again, and ends with the file that is there.
    let bytes = [VIDEO, SOUND].map(|part| s.server.state.bytes_served_on(part));
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    let again = s.completes(id).await;
    assert_eq!((again.dest, again.total), (done.dest, done.total));
    assert_eq!(s.files(), [work.as_str(), "Sunset.mp4"]);
    let now = [VIDEO, SOUND].map(|part| s.server.state.bytes_served_on(part));
    assert_eq!(now, bytes);

    // Once it is saved, the note is not needed any more.
    make_room(&s.cfg);
    s.core.shutdown().await.unwrap();
    assert_eq!(s.files(), ["Sunset.mp4"]);
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    assert_eq!(job(&s.core, id).await.state, JobState::Completed);
    s.core.shutdown().await.unwrap();

    // Cut off between the two: the next start removes it.
    let folder = s.dir.join("downloads").join(&work);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("assembly.lock"), "").unwrap();
    let store = Store::open(&s.dir.join("amd.sqlite3")).unwrap();
    let progress = ProgressUpdate {
        total: again.total,
        downloaded: again.downloaded,
        resume: Some("{}".into()),
    };
    store.save_progress(vec![(id, progress)]).await.unwrap();
    drop(store);
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    assert_eq!(s.files(), ["Sunset.mp4"]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_got_its_place_needs_no_page_any_more() {
    for removed in [false, true] {
        let mut s = Setup::new("parts-placed-gone", |cfg| {
            std::fs::write(cfg.database.as_ref().unwrap(), REFUSES_COMPLETION).unwrap();
        })
        .await;
        s.offer_pair(200 * KIB);
        let id = s.add().await;
        let done = s.completes(id).await;
        s.core.shutdown().await.unwrap_err();
        let looks = s.site.extractions();

        // The format has left the page, and then the page is gone.
        for gone in [false, true] {
            if gone {
                s.site.set(|url| Err(ExtractError::NoMedia(url.clone())));
            } else {
                s.offer(vec![h264("other", 720, s.server.url_for(VIDEO))]);
            }
            s.core = Core::spawn(s.cfg.clone()).await.unwrap();
            let again = job(&s.core, id).await;
            assert_eq!(again.state, JobState::Completed);
            assert_eq!((&again.dest, again.total), (&done.dest, done.total));
            assert_eq!(again.name, done.name);
            if gone && removed {
                s.core.remove(id, true).await.unwrap();
                assert_eq!(s.files(), [""; 0]);
            }
            let _ = s.core.shutdown().await;
        }
        assert_eq!(s.site.extractions(), looks, "nobody asked for the page");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_nobody_heard_of_goes_with_its_job() {
    let mut s = Setup::new("parts-placed-paused", |cfg| {
        std::fs::write(cfg.database.as_ref().unwrap(), REFUSES_COMPLETION).unwrap();
    })
    .await;
    s.offer_pair(200 * KIB);
    let id = s.add().await;
    s.completes(id).await;
    s.core.shutdown().await.unwrap_err();
    // The disk is away while the app starts, and is there again.
    let (downloads, away) = (s.dir.join("downloads"), s.dir.join("away"));
    std::fs::rename(&downloads, &away).unwrap();
    s.cfg.resume_on_start = false;
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    assert_eq!(job(&s.core, id).await.state, JobState::Paused);
    let _ = std::fs::remove_dir(&downloads);
    std::fs::rename(&away, &downloads).unwrap();
    assert_eq!(s.files(), [format!(".amd-{id}"), "Sunset.mp4".into()]);
    s.core.remove(id, true).await.unwrap();
    assert_eq!(s.files(), [""; 0]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_taken_on_the_way_is_left_alone() {
    let gate = Gate::shut();
    let s = Setup::new("parts-taken", gated(&gate)).await;
    s.offer_pair(200 * KIB);
    let downloads = s.dir.join("downloads");
    let read = |name: &str| std::fs::read(downloads.join(name)).unwrap();

    // While the file is being made.
    let id = s.add().await;
    wait_until("the finish has begun", || gate.begun() == 1).await;
    std::fs::write(downloads.join("Sunset.mp4"), "mine").unwrap();
    gate.open();
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset (1).mp4");
    assert_eq!(done.dest, Some(downloads.join("Sunset (1).mp4")));
    assert_eq!(movie(&read("Sunset (1).mp4")), joined());
    assert_eq!(read("Sunset.mp4"), b"mine");
    assert_eq!(s.files(), ["Sunset (1).mp4", "Sunset.mp4"]);

    // While a job is paused that has a number already.
    s.offer_pair(LONG);
    hold_back(&s.server);
    let id = s.add().await;
    wait_for(&s.core, id, "some of the video", |j| j.downloaded > 0).await;
    s.core.pause(id).await.unwrap();
    let paused = wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    assert_eq!(paused.name, "Sunset (2).mp4");
    std::fs::write(downloads.join("Sunset (2).mp4"), "mine too").unwrap();
    let_through(&s.server);
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset (3).mp4");
    assert_eq!(movie(&read("Sunset (3).mp4")), joined());

    // Its own file goes with it, and nobody else's.
    s.core.remove(id, true).await.unwrap();
    wait_until("the file to go", || s.files().len() == 3).await;
    assert_eq!(read("Sunset (2).mp4"), b"mine too");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_file_that_got_another_name_is_known_by_it() {
    let mut s = Setup::new("parts-taken-file", |_| {}).await;
    let body = s.server.add_file("/360.mp4", LONG, "\"f\"");
    hold_back(&s.server);
    s.offer(vec![mp4("360", 360, s.server.url_for("/360.mp4"))]);
    let id = s.add().await;
    wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
    let taken = s.dir.join("downloads/Sunset.mp4");
    std::fs::write(&taken, "mine").unwrap();
    let_through(&s.server);
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset (1).mp4");
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *body);

    s.restart().await;
    assert_eq!(job(&s.core, id).await.name, "Sunset (1).mp4");
    s.core.remove(id, true).await.unwrap();
    wait_until("the file to go", || s.files() == ["Sunset.mp4"]).await;
    assert_eq!(std::fs::read(taken).unwrap(), b"mine");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finish_that_could_not_read_a_part_keeps_all_of_them() {
    let gate = Gate::default();
    let s = Setup::new("parts-unread", gated(&gate)).await;
    s.offer_pair(200 * KIB);
    // 24: too many open files.
    gate.fail_once(|part| MediaError::input(part, &std::io::Error::from_raw_os_error(24)));
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::Disk).await;
    assert_eq!(s.files(), [format!(".amd-{id}")]);

    let bytes = [VIDEO, SOUND].map(|path| s.server.state.bytes_served_on(path));
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, &joined()).await;
    let now = [VIDEO, SOUND].map(|path| s.server.state.bytes_served_on(path));
    assert_eq!(now, bytes, "nothing was downloaded again");
    s.core.shutdown().await.unwrap();
}

/// A whole video with a name that Cutlass does not copy.
fn dolby() -> Vec<u8> {
    let mut video = fixture("hevc.mp4");
    let entry = video.windows(4).position(|name| name == b"hvc1").unwrap();
    video[entry..entry + 4].copy_from_slice(b"dvh1");
    video
}

#[tokio::test(flavor = "multi_thread")]
async fn parts_that_only_cannot_be_copied_are_kept() {
    // Its video is Dolby Vision.
    let s = Setup::new("parts-dolby", |_| {}).await;
    s.offer_pair(200 * KIB);
    s.server.add_body(VIDEO, dolby(), "\"dolby\"");
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
    assert_eq!(s.files(), [format!(".amd-{id}")]);

    let bytes = s.server.state.bytes_served_on(VIDEO);
    s.core.resume(id).await.unwrap();
    wait_until("another look at the page", || s.site.extractions() == 2).await;
    wait_for_failure(&s.core, id).await;
    assert_eq!(s.server.state.bytes_served_on(VIDEO), bytes);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_guess_about_a_codec_goes_to_the_backend_that_can() {
    let tape = Tape::default();
    let router = tape.behind_cutlass();
    let s = Setup::new("parts-guess", |cfg| cfg.media = Some(router)).await;
    s.offer_odd_pair();
    let id = s.add().await;
    let done = s.completes(id).await;
    assert_eq!(s.files(), [done.name.as_str()]);
    assert_eq!(tape.done(), ["merge H.264 (MP4) + MP3 (M4A) into MP4"]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_wrong_guess_is_put_right_with_the_real_ffmpeg() {
    let s = Setup::new("parts-guess-real", |cfg| cfg.media = None).await;
    s.offer_pair(200 * KIB);
    s.formats.lock().unwrap()[1].acodec = None;
    for codec in ["libmp3lame", "libopus", "ac3"] {
        let sound = s.dir.join(format!("{codec}.mp4"));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-v", "error", "-f", "lavfi", "-i", "sine=d=2", "-c:a", codec,
            ])
            .arg(&sound)
            .status();
        assert!(made.unwrap().success());
        let sound = std::fs::read(sound).unwrap();
        s.server.add_body(SOUND, sound, &format!("\"{codec}\""));
        let id = s.add().await;
        let done = s.completes(id).await;
        let made = movie(&std::fs::read(done.dest.unwrap()).unwrap());
        assert_eq!((made.video.len(), made.sound.len()), (1, 1), "{codec}");
        s.core.remove(id, true).await.unwrap();
    }
    // The picture is Dolby Vision, by its name.
    s.server.add_body(VIDEO, dolby(), "\"dolby\"");
    let id = s.add().await;
    s.completes(id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_without_a_description_is_what_its_pieces_say() {
    let list = "#EXTM3U\n#EXT-X-TARGETDURATION:9\n#EXTINF:9,\n0.mp3\n#EXT-X-ENDLIST\n";
    let segment = [b"\xff\xfb\x90\x64".to_vec(), vec![0x55; 413]].concat();
    let segment = segment.repeat(20);
    // Something that only ffmpeg can tell is MP3.
    let (odd_list, odd) = (list.replace("0.mp3", "1"), b"odd".repeat(9));
    let tape = Tape::finds_only(AudioCodec::Mp3);
    let mut s = Setup::new("parts-bare", gated(&Gate::default())).await;
    s.server.add_body("/0.mp3", segment.clone(), "\"s\"");
    s.server.add_body("/index.m3u8", list.into(), "\"l\"");
    s.server
        .add_body("/odd/index.m3u8", odd_list.into(), "\"l\"");
    s.server.add_body("/odd/1", odd.clone(), "\"o\"");

    // Cutlass alone makes an MP3 of MP3.
    let link = s.server.url_for("/index.m3u8");
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "index.mp3");
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), segment);
    s.core.remove(id, true).await.unwrap();
    let link = s.server.url_for("/odd/index.m3u8");
    s.cfg.media = Some(tape.behind_cutlass());
    s.restart().await;

    // The bare link is taken for a video in a transport stream.
    let id = s.core.add(AddRequest::new(link.clone())).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), odd);
    assert_eq!(done.name, "index.mp4");
    assert_eq!(
        tape.done(),
        [
            "join segments of H.264 (MPEG-TS) + AAC (MPEG-TS) into MP4",
            "join segments of MP3 (MPEG-TS) into MP4"
        ]
    );
    s.core.remove(id, true).await.unwrap();

    // Sound that nobody said the codec of. M4A can't hold it.
    s.offer(vec![Format {
        protocol: allmedia_extract::types::Protocol::Hls,
        acodec: None,
        ..aac("sound", link)
    }]);
    let id = s.add().await;
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset.mp3");
    assert_eq!(s.files(), ["Sunset.mp3"]);
    s.core.remove(id, true).await.unwrap();
    assert_eq!(s.files(), [""; 0]);

    // Leave to replace the M4A that is there is none for an MP3.
    let downloads = s.dir.join("downloads");
    for name in ["Sunset.m4a", "Sunset.mp3"] {
        std::fs::write(downloads.join(name), "mine").unwrap();
    }
    let mut request = AddRequest::new(format!("{}/watch/1", s.server.base));
    request.filename = Some("Sunset.m4a".into());
    request.replace = true;
    let id = s.core.add(request).await.unwrap();
    assert_eq!(s.completes(id).await.name, "Sunset (1).mp3");
    s.core.remove(id, true).await.unwrap();
    assert_eq!(s.files(), ["Sunset.m4a", "Sunset.mp3"]);
    for name in s.files() {
        assert_eq!(std::fs::read(downloads.join(name)).unwrap(), b"mine");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transport_stream_becomes_an_mp4_without_ffmpeg() {
    // Cutlass is all there is.
    let s = Setup::new("parts-ts", |_| {}).await;
    let origin = movie(&fixture("ts/h264.mp4"));
    assert_eq!((origin.video.len(), origin.sound.len()), (1, 1));
    // Not every site gives its pieces a name that says what they are.
    for (folder, ext) in [("/named", ".ts"), ("/plain", ""), ("/odd", ".jpg")] {
        let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:9\n".to_owned();
        for n in 0..3 {
            let path = format!("{folder}/{n}{ext}");
            let piece = fixture(&format!("ts/h264-{n}.ts"));
            s.server.add_body(&path, piece, "\"s\"");
            list += &format!("#EXTINF:1,\n{n}{ext}\n");
        }
        let path = format!("{folder}/index.m3u8");
        let list = list + "#EXT-X-ENDLIST\n";
        s.server.add_body(&path, list.into(), "\"l\"");
        let link = s.server.url_for(&path);

        // The bare link, and as the format of a page.
        let id = s.core.add(AddRequest::new(link.clone())).await.unwrap();
        let done = s.is_all_there_is(id, &origin).await;
        assert_eq!(done.name, "index.mp4", "{folder}");
        s.core.remove(id, true).await.unwrap();
        s.offer(vec![hls("hls", 720, link)]);
        let page = format!("{}/watch{folder}", s.server.base);
        let id = s.core.add(AddRequest::new(page)).await.unwrap();
        let done = s.is_all_there_is(id, &origin).await;
        assert_eq!(done.name, "Sunset.mp4", "{folder}");
        s.core.remove(id, true).await.unwrap();
    }
    s.core.shutdown().await.unwrap();
}

/// Has ffmpeg make a stream, and gives the playlist's text and the segments,
/// which it names after their numbers.
fn made_stream(dir: &std::path::Path, args: &[&str], ext: &str) -> (String, Vec<Vec<u8>>) {
    std::fs::create_dir_all(dir).unwrap();
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error"])
        .args(args)
        .args([
            "-f",
            "segment",
            "-segment_time",
            "1",
            "-segment_list",
            "index.m3u8",
        ])
        .arg(format!("%d.{ext}"))
        .current_dir(dir)
        .status();
    assert!(made.unwrap().success());
    let list = std::fs::read_to_string(dir.join("index.m3u8")).unwrap();
    let count = list.matches("#EXTINF").count();
    let segments = (0..count).map(|n| std::fs::read(dir.join(format!("{n}.{ext}"))).unwrap());
    (list, segments.collect())
}

/// The codecs of a file's streams, by ffprobe.
fn codecs(file: &std::path::Path) -> Vec<String> {
    let found = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=codec_name"])
        .args(["-of", "csv=p=0"])
        .arg(file)
        .output()
        .unwrap();
    let mut found: Vec<_> = (String::from_utf8(found.stdout).unwrap())
        .split_whitespace()
        .map(|codec| codec.trim_end_matches(',').to_owned())
        .collect();
    found.sort();
    found
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_stream_without_a_description_becomes_one_file_with_the_real_ffmpeg() {
    const SINE: [&str; 4] = ["-f", "lavfi", "-i", "sine=d=4"];
    const PICTURE: [&str; 8] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=d=4:s=160x120:r=25",
        "-c:v",
        "libx264",
        "-g",
        "25",
    ];
    let s = Setup::new("parts-bare-real", |cfg| cfg.media = None).await;
    let sound = |codec| [&SINE[..], &["-c:a", codec]].concat();
    let both = |codec| [&SINE[..], &PICTURE, &["-c:a", codec]].concat();
    let streams = [
        ("aac", sound("aac"), "aac", &["aac"][..]),
        ("mp3", sound("libmp3lame"), "mp3", &["mp3"]),
        ("ts-aac", both("aac"), "ts", &["aac", "h264"]),
        ("ts-ac3", both("ac3"), "ts", &["ac3", "h264"]),
        ("ts-mp2", both("mp2"), "ts", &["h264", "mp2"]),
    ];
    for (name, args, ext, wanted) in streams {
        let (list, segments) = made_stream(&s.dir.join(name), &args, ext);
        assert!(segments.len() > 2, "{list}");
        for (n, segment) in segments.into_iter().enumerate() {
            let path = format!("/{name}/{n}.{ext}");
            s.server.add_body(&path, segment, "\"s\"");
        }
        let path = format!("/{name}/index.m3u8");
        s.server.add_body(&path, list.into(), "\"l\"");
        let link = s.server.url_for(&path);

        // The bare link.
        let id = s.core.add(AddRequest::new(link.clone())).await.unwrap();
        let done = s.completes(id).await;
        let file = done.dest.unwrap();
        assert_eq!(codecs(&file), wanted, "{name}");
        let made = match name {
            "aac" => "m4a",
            "mp3" => "mp3",
            "ts-mp2" => "mkv",
            _ => "mp4",
        };
        assert_eq!(file.extension().unwrap(), made, "{name}");
        assert_eq!(s.files(), [done.name], "{name}");
        s.core.remove(id, true).await.unwrap();
        assert_eq!(s.files(), [""; 0], "{name}");

        // As a sound of a page, which does not say its codec.
        if let [codec] = wanted {
            s.offer(vec![Format {
                protocol: allmedia_extract::types::Protocol::Hls,
                acodec: None,
                ..aac("sound", link)
            }]);
            let page = format!("{}/watch/{name}", s.server.base);
            let id = s.core.add(AddRequest::new(page)).await.unwrap();
            let done = s.completes(id).await;
            let ext = if *codec == "mp3" { "mp3" } else { "m4a" };
            assert_eq!(done.name, format!("Sunset.{ext}"));
            assert_eq!(codecs(&done.dest.unwrap()), wanted);
            s.core.remove(id, true).await.unwrap();
        }
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_guess_that_needs_ffmpeg_says_so_and_costs_no_download() {
    let mut s = Setup::new("parts-guess-alone", gated(&Gate::default())).await;
    s.offer_odd_pair();
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
    assert!(reason.contains("needs ffmpeg"), "{reason}");
    assert_eq!(s.files(), [format!(".amd-{id}")]);

    // The user installs it, and nothing is downloaded a second time.
    let tape = Tape::default();
    s.cfg.media = Some(tape.behind_cutlass());
    s.restart().await;
    let bytes = [VIDEO, SOUND].map(|part| s.server.state.bytes_served_on(part));
    s.core.resume(id).await.unwrap();
    s.completes(id).await;
    assert_eq!(tape.done().len(), 1);
    let again = [VIDEO, SOUND].map(|part| s.server.state.bytes_served_on(part));
    assert_eq!(again, bytes);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_that_is_damaged_is_downloaded_anew() {
    let s = Setup::new("parts-damaged", |_| {}).await;
    s.offer_pair(200 * KIB);
    let whole = fixture("h264.mp4");
    let half = whole[..whole.len() / 2].to_vec();
    s.server.add_body(VIDEO, half, "\"half\"");
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::Server).await;
    assert!(reason.starts_with("the video can't be used: "), "{reason}");
    assert!(!reason.contains(".amd"), "a hidden file is named: {reason}");
    assert_eq!(s.files(), [""; 0]);

    // The server has got over it.
    s.server.add_body(VIDEO, whole, "\"v\"");
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, &joined()).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_that_is_no_media_is_not_blamed_on_ffmpeg() {
    let s = Setup::new("parts-noise", gated(&Gate::default())).await;
    s.offer_pair(200 * KIB);
    let mut seed = 7u32;
    let noise = (0..20_000).map(|_| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as u8
    });
    for (what, body) in [("noise", noise.collect()), ("zeros", vec![0; 20_000])] {
        s.server.add_body(VIDEO, body, &format!("\"{what}\""));
        let id = s.add().await;
        let reason = expect_failure(&s.core, id, FailureKind::Server).await;
        assert!(reason.contains("not an MP4 file"), "{what}: {reason}");
        assert_eq!(s.files(), [""; 0], "{what} is kept");
        s.core.remove(id, true).await.unwrap();
    }

    // WebM is media, and worth keeping for a tool that reads it.
    let webm = [b"\x1a\x45\xdf\xa3".to_vec(), vec![0x42; 20_000]].concat();
    s.server.add_body(VIDEO, webm, "\"webm\"");
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
    assert_eq!(s.files(), [format!(".amd-{id}")]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_few_bytes_after_the_end_of_a_part_do_no_harm() {
    let s = Setup::new("parts-scrap", |_| {}).await;
    s.offer_pair(200 * KIB);
    for (video, rest) in [
        ("h264.mp4", &[0; 4][..]),
        ("h264.mp4", b"\0\0\0\0served from the cache\n"),
        ("h264.frag.mp4", &[0; 3]),
    ] {
        let body = [&fixture(video)[..], rest].concat();
        let tag = format!("\"{video} {}\"", rest.len());
        s.server.add_body(VIDEO, body, &tag);
        let id = s.add().await;
        s.is_all_there_is(id, &joined()).await;
        s.core.remove(id, true).await.unwrap();
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_part_one_backend_calls_damaged_is_left_to_the_next() {
    let tape = Tape::default();
    let s = Setup::new("parts-strict", |cfg| {
        cfg.media = Some(tape.behind_cutlass());
    })
    .await;
    s.offer_pair(200 * KIB);
    // It ends in the middle of a box, for all that Cutlass knows.
    let body = [&fixture("h264.mp4")[..], b"\0\0\x01\0meta"].concat();
    s.server.add_body(VIDEO, body, "\"cut\"");
    let id = s.add().await;
    s.completes(id).await;
    assert_eq!(tape.done().len(), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_only_ffmpeg_can_join_is_passed_over_without_it() {
    let s = Setup::new("parts-vp9", |_| {}).await;
    s.offer_pair(20 * KIB);
    let of = |mut format: Format, codec: &str| {
        if format.vcodec.is_some() {
            format.vcodec = Some(codec.into());
        } else {
            format.acodec = Some(codec.into());
        }
        format
    };
    // Out of MP4 files.
    let vp9 = h264("vp9", 2160, s.server.url_for("/v9.mp4"));
    let vp9 = of(vp9, "vp09.00.50.08");
    let opus = of(aac("opus", s.server.url_for("/opus.m4a")), "opus");
    let mut offered = s.formats.lock().unwrap().clone();
    offered.extend([vp9.clone(), opus.clone()]);
    s.offer(offered);
    let id = s.add().await;
    let done = s.is_all_there_is(id, &joined()).await;
    assert_eq!(done.details.format.as_deref(), Some("1080p mp4"));

    s.offer(vec![vp9, opus]);
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
    assert!(reason.contains("ffmpeg"), "{reason}");
    assert_eq!(s.requests_to("/v9.mp4") + s.requests_to("/opus.m4a"), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn links_that_expire_together_are_looked_up_once() {
    let s = Setup::new("parts-expired", |_| {}).await;
    let video = padded(fixture("h264.mp4"), LONG);
    let sound = padded(fixture("aac.m4a"), LONG);
    s.server.add_body(VIDEO, video.clone(), "\"v\"");
    s.server.add_body(SOUND, sound.clone(), "\"a\"");
    s.offer(vec![
        h264("v1080", 1080, s.server.url_for(VIDEO)),
        aac("sound", s.server.url_for(SOUND)),
    ]);
    hold_back(&s.server);
    let id = s.add().await;
    wait_until("some of both", || {
        [VIDEO, SOUND]
            .iter()
            .all(|path| s.server.state.bytes_served_on(path) > 600 * KIB as u64)
    })
    .await;

    // A better video has come up meanwhile. This job keeps to its own.
    s.server.add_body("/v.mp4?sig=2", video, "\"v\"");
    s.server.add_body("/a.m4a?sig=2", sound, "\"a\"");
    s.offer(vec![
        h264("v2160", 2160, s.server.url_for("/v4k.mp4")),
        aac("sound", s.server.url_for("/a.m4a?sig=2")),
        h264("v1080", 1080, s.server.url_for("/v.mp4?sig=2")),
    ]);
    let_through(&s.server);
    s.server.expire(VIDEO);
    s.server.expire(SOUND);
    let done = s.is_all_there_is(id, &joined()).await;
    assert_eq!(done.details.format.as_deref(), Some("1080p mp4"));
    assert_eq!(s.site.extractions(), 2, "one look to start, one for both");
    for path in ["/v.mp4?sig=2", "/a.m4a?sig=2"] {
        assert!(s.requests_to(path) > 0, "{path}");
    }
    assert_eq!(s.requests_to("/v4k.mp4"), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_format_that_left_the_page_is_gone_for_a_pair_too() {
    let s = Setup::new("parts-gone", |_| {}).await;
    let id = s.half_way().await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    let video = s.formats.lock().unwrap()[0].clone();
    s.offer(vec![video, aac("other", s.server.url_for(SOUND))]);
    s.core.resume(id).await.unwrap();
    let reason = expect_failure(&s.core, id, FailureKind::FormatGone).await;
    assert!(reason.contains("1080p mp4"), "{reason}");
    assert!(job(&s.core, id).await.downloaded > 0, "it is kept");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cookie_of_the_page_stays_with_its_host() {
    let s = Setup::new("parts-cookie", |_| {}).await;
    // The media is on another server: two files, and then a stream whose
    // playlist is on the page's server and whose pieces are not.
    let cdn = serve(ServerConfig::new(KIB)).await;
    cdn.add_body(VIDEO, fixture("h264.mp4"), "\"v\"");
    cdn.add_body(SOUND, fixture("aac.m4a"), "\"a\"");
    serve_stream(&cdn, "/hls/", "");
    let elsewhere = playlist("", "")
        .replace("URI=\"", &format!("URI=\"{}/hls/", cdn.base))
        .replace("\nseg", &format!("\n{}/hls/seg", cdn.base));
    s.server
        .add_body("/own/index.m3u8", elsewhere.into_bytes(), "\"l\"");

    let with_cookie = |s: &Setup| AddRequest {
        headers: vec![
            ("Cookie".into(), "session=secret".into()),
            ("Authorization".into(), "Bearer secret".into()),
        ],
        ..AddRequest::new(format!("{}/watch/1", s.server.base))
    };
    s.offer(vec![
        h264("v", 1080, cdn.url_for(VIDEO)),
        aac("a", cdn.url_for(SOUND)),
    ]);
    let id = s.core.add(with_cookie(&s)).await.unwrap();
    s.completes(id).await;
    for stream in [
        cdn.url_for("/hls/index.m3u8"),
        s.server.url_for("/own/index.m3u8"),
    ] {
        s.offer(vec![hls("hls", 720, stream)]);
        let id = s.core.add(with_cookie(&s)).await.unwrap();
        s.completes(id).await;
    }

    {
        let log = cdn.state.request_log.lock().unwrap();
        assert!(log.len() >= 2 + 1 + 4 + 4, "{}", log.len());
        for request in log.iter() {
            for name in ["Cookie", "Authorization"] {
                assert_eq!(request.header(name), None, "{}", request.path);
            }
        }
    }
    let own = s.server.state.requests_to("/own/index.m3u8");
    assert!(!own.is_empty());
    for request in own {
        assert_eq!(request.header("Cookie"), Some("session=secret"));
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_with_a_plain_aes_key_becomes_one_file() {
    // The segments of the other tests under the key in `key.bin`, each with
    // its number as the initialization vector, which is what a playlist
    // that names none means:
    //   openssl enc -aes-128-cbc -K <key> -iv <number> -in seg0.m4s
    let s = Setup::new("parts-aes", |_| {}).await;
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/aes");
    for name in ["key.bin", "seg0.m4s", "seg1.m4s", "seg2.m4s"] {
        let body = std::fs::read(folder.join(name)).unwrap();
        s.server.add_body(&format!("/aes/{name}"), body, "\"e\"");
    }
    let init = fixture("segments/init.mp4");
    s.server.add_body("/aes/init.mp4", init, "\"i\"");
    let list = playlist("", "").replacen(
        "#EXTINF",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF",
        1,
    );
    s.server
        .add_body("/aes/index.m3u8", list.into_bytes(), "\"l\"");
    s.offer(vec![hls("hls", 720, s.server.url_for("/aes/index.m3u8"))]);
    let id = s.add().await;
    s.is_all_there_is(id, &streamed()).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_protected_stream_is_named_as_one() {
    let s = Setup::new("parts-drm", |_| {}).await;
    let head = "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",\
                KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n";
    s.server
        .add_body("/drm/index.m3u8", playlist(head, "").into_bytes(), "\"l\"");
    let stream = hls("hls", 720, s.server.url_for("/drm/index.m3u8"));
    s.offer(vec![stream.clone()]);
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::Drm).await;
    assert_eq!(s.requests_to("/drm/init.mp4"), 0);
    assert_eq!(s.files(), [""; 0]);

    // What the site gives without protection is there for everybody.
    let body = s.server.add_file("/360.mp4", 10 * KIB, "\"f\"");
    s.offer(vec![stream, mp4("360", 360, s.server.url_for("/360.mp4"))]);
    let id = s.add().await;
    let done = s.completes(id).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *body);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_is_still_running_is_passed_over() {
    let s = Setup::new("parts-live", |_| {}).await;
    // Its page does not say that it is live. Its playlist has no end.
    let list = playlist("", "").replace("#EXT-X-PLAYLIST-TYPE:VOD\n", "");
    let list = list.replace("#EXT-X-ENDLIST\n", "");
    s.server
        .add_body("/live/index.m3u8", list.into_bytes(), "\"l\"");
    let stream = hls("hls", 720, s.server.url_for("/live/index.m3u8"));
    s.offer(vec![stream.clone()]);
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::Unsupported).await;
    assert!(reason.contains("live stream"), "{reason}");
    assert_eq!(s.files(), [""; 0]);

    let body = s.server.add_file("/360.mp4", 10 * KIB, "\"f\"");
    s.offer(vec![stream, mp4("360", 360, s.server.url_for("/360.mp4"))]);
    let id = s.add().await;
    let done = s.completes(id).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *body);
    assert_eq!(s.requests_to("/live/init.mp4"), 0);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn protection_that_only_the_media_tells_of_is_named_too() {
    let s = Setup::new("parts-drm-inside", |_| {}).await;
    // The video of a pair.
    s.offer_pair(200 * KIB);
    let protected = fixture("protected.mp4");
    s.server.add_body(VIDEO, protected.clone(), "\"drm\"");
    let id = s.add().await;
    let pair = expect_failure(&s.core, id, FailureKind::Drm).await;
    s.core.remove(id, true).await.unwrap();

    // A stream whose playlist names no key: its first piece describes
    // encrypted tracks.
    let stream = serve_stream(&s.server, "/quiet/", "");
    s.server.add_body("/quiet/init.mp4", protected, "\"drm\"");
    s.offer(vec![hls("hls", 720, stream)]);
    let id = s.add().await;
    let stream = expect_failure(&s.core, id, FailureKind::Drm).await;
    assert_eq!(stream, pair);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_saved_before_there_were_parts_finishes() {
    let server = serve(ServerConfig::new(300 * KIB)).await;
    let dir = temp_dir("parts-old-job");
    let downloads = dir.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    // The text is what the app wrote when it could only take single files:
    // a job for a page, paused after 100 KiB.
    let mut old = JobRecord::new(format!("{}/watch/1", server.base), &downloads);
    old.state = JobState::Paused;
    old.filename = Some("Sunset.mp4".into());
    old.dest = Some(downloads.join("Sunset.mp4"));
    old.total = Some(300 * KIB as u64);
    old.downloaded = 100 * KIB as u64;
    old.meta = Some(
        r#"{"title":"Sunset","site":"testsite","format":{"ids":["720"],"label":"720p mp4"}}"#
            .into(),
    );
    old.resume = Some(
        r#"{"total":307200,"etag":"\"v1\"","last_modified":null,"segments":[{"start":0,"end":307199,"downloaded":102400}]}"#
            .into(),
    );
    let mut part = server.body[..100 * KIB].to_vec();
    part.resize(300 * KIB, 0);
    std::fs::write(downloads.join("Sunset.mp4.amdpart"), part).unwrap();
    let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
    store.insert_job(old.clone()).await.unwrap();
    drop(store);

    let file = server.url();
    let site = Site::new(move |url| {
        // What would be taken today.
        let better = [
            h264("v", 1080, url.join("/v.mp4").unwrap()),
            aac("a", url.join("/a.m4a").unwrap()),
        ];
        let formats = better.into_iter().chain([mp4("720", 720, file.clone())]);
        page(url, "Sunset", formats.collect())
    });
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    assert!(is(JobState::Paused)(&job(&core, old.id).await));
    core.resume(old.id).await.unwrap();
    let done = wait_for(&core, old.id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *server.body);
    let asked = ranges_since(&server, 0);
    assert!(
        !asked.is_empty() && asked.iter().all(|r| range_start(r) >= 100 * KIB),
        "{asked:?}"
    );
    assert_eq!(files_in(&downloads), ["Sunset.mp4"]);
    core.shutdown().await.unwrap();
}

/// A file of `fixtures/sound`.
fn sound_file(name: &str) -> Vec<u8> {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sound");
    std::fs::read(folder.join(name)).unwrap()
}

/// The clock of a transport stream: so many ticks a second, and so many until
/// it starts anew.
const TICKS: u64 = 90_000;
const ROUND: u64 = 1 << 33;

/// How many ticks a frame of the AAC in `beside/` plays.
const FRAME: u64 = 1920;

/// The tag in front of a piece of sound that says when it plays.
fn with_time(ticks: u64, piece: &[u8]) -> Vec<u8> {
    const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
    let (head, frame) = (b"ID3\x04\0\0\0\0\0\x3f", b"PRIV\0\0\0\x35\0\0");
    [&head[..], frame, OWNER, &ticks.to_be_bytes(), piece].concat()
}

/// The frames of raw AAC, by the lengths in their headers.
fn aac_frames(mut raw: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    while let [0xff, _, _, high, middle, low, ..] = raw {
        let len = (high & 3, *middle, low >> 5);
        let len = usize::from(len.0) << 11 | usize::from(len.1) << 3 | usize::from(len.2);
        let (frame, rest) = raw.split_at(len);
        frames.push(frame);
        raw = rest;
    }
    assert!(raw.is_empty());
    frames
}

/// The sound of `beside/` in three pieces that begin with the frame `first` of
/// it, which plays at `start`, and the frame with the click.
fn pieces_with_a_click(first: usize, start: u64) -> ([Vec<u8>; 3], usize) {
    let all = ["0", "1", "2"].map(|name| sound_file(&format!("beside/{name}.aac")));
    let all = all.concat();
    let frames = &aac_frames(&all)[first..];
    let click = (0..frames.len()).max_by_key(|at| frames[*at].len());
    let third = frames.len() / 3;
    let pieces = [0, 1, 2].map(|n| {
        let end = if n == 2 {
            frames.len()
        } else {
            (n + 1) * third
        };
        let time = (start + (n * third) as u64 * FRAME) % ROUND;
        with_time(time, &frames[n * third..end].concat())
    });
    (pieces, click.unwrap())
}

/// Serves a picture of `beside/` and this sound as the two renditions of a
/// stream, and gives the link of their list.
fn serve_beside(server: &Server, folder: &str, picture: &str, sound: &[Vec<u8>]) -> Url {
    let (ext, map) = match picture {
        "mp4" => ("h264-%.m4s", "#EXT-X-MAP:URI=\"init.mp4\"\n"),
        "wraps" => ("wraps-%.ts", ""),
        _ => ("h264-%.ts", ""),
    };
    let list = |map: &str, names: Vec<String>| {
        let head = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n";
        let rows = names.iter().map(|name| format!("#EXTINF:1,\n{name}\n"));
        format!("{head}{map}{}#EXT-X-ENDLIST\n", rows.collect::<String>())
    };
    let pictures: Vec<_> = (0..3).map(|n| ext.replace('%', &n.to_string())).collect();
    for name in pictures.iter().map(String::as_str).chain(["init.mp4"]) {
        let body = sound_file(&format!("beside/{name}"));
        server.add_body(&format!("{folder}/{name}"), body, "\"v\"");
    }
    let sounds: Vec<_> = (0..sound.len()).map(|n| format!("{n}.aac")).collect();
    for (name, body) in sounds.iter().zip(sound) {
        server.add_body(&format!("{folder}/{name}"), body.clone(), "\"a\"");
    }
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"one\",DEFAULT=YES,URI=\"sound.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=90000,RESOLUTION=64x64,AUDIO=\"a\",\
        CODECS=\"avc1.64000a,mp4a.40.2\"\npicture.m3u8\n";
    for (name, text) in [
        ("master", master.to_owned()),
        ("picture", list(map, pictures)),
        ("sound", list("", sounds)),
    ] {
        server.add_body(&format!("{folder}/{name}.m3u8"), text.into(), "\"l\"");
    }
    server.url_for(&format!("{folder}/master.m3u8"))
}

/// What is inside the boxes of this kind.
fn inside<'a>(mut data: &'a [u8], kind: &[u8; 4]) -> Vec<&'a [u8]> {
    let mut found = Vec::new();
    while !data.is_empty() {
        let size = match u32::from_be_bytes(*data.first_chunk().unwrap()) {
            1 => u64::from_be_bytes(*data[8..].first_chunk().unwrap()),
            size => size.into(),
        };
        let (whole, rest) = data.split_at(usize::try_from(size).unwrap());
        if whole[4..8] == *kind {
            found.push(&whole[8..]);
        }
        data = rest;
    }
    found
}

/// When the flash of the picture is shown in a finished file, and when the
/// frame with the click begins, in seconds. All edit lists count, as they do for
/// a player.
fn flash_and_click(file: &[u8], click: usize) -> (f64, f64) {
    use cutlass_isobmff::{Demux as _, IsoBmff, SliceSource};

    let number = |data: &[u8], at: usize| u32::from_be_bytes(*data[at..].first_chunk().unwrap());
    let moov = inside(file, b"moov")[0];
    let movie = f64::from(number(inside(moov, b"mvhd")[0], 12));
    let mut source = SliceSource::new(file);
    let mut reader = IsoBmff::open(&mut source).unwrap();
    let mut packets: Vec<Vec<(f64, bool)>> = vec![Vec::new(); reader.streams().len()];
    let ids: Vec<_> = (reader.streams().iter())
        .map(|stream| stream.params.track_id)
        .collect();
    while let Some(packet) = reader.read_packet(&mut source).unwrap() {
        let track = ids.iter().position(|id| *id == packet.track_id).unwrap();
        let time = packet.pts as f64 / f64::from(packet.timescale.0);
        packets[track].push((time, packet.keyframe));
    }
    let mut found = (None, None);
    for (trak, packets) in inside(moov, b"trak").into_iter().zip(packets) {
        let media = inside(trak, b"mdia")[0];
        let scale = f64::from(number(inside(media, b"mdhd")[0], 12));
        let list = inside(trak, b"edts");
        let list = list.first().map(|edts| inside(edts, b"elst")[0]);
        let mut moved = 0.0;
        if let Some(list) = list {
            assert_eq!(list[0], 0, "times of 32 bits");
            for entry in list[8..].as_chunks::<12>().0 {
                let (lasts, from) = (number(entry, 0), number(entry, 4) as i32);
                if from >= 0 {
                    moved -= f64::from(from) / scale;
                    break;
                }
                moved += f64::from(lasts) / movie;
            }
        }
        if inside(media, b"hdlr")[0][8..12] == *b"vide" {
            let mut keys = packets.iter().filter(|(_, is_key)| *is_key);
            found.0 = keys.nth(1).map(|(time, _)| time + moved);
        } else {
            found.1 = Some(packets[click].0 + moved);
        }
    }
    (found.0.unwrap(), found.1.unwrap())
}

/// Sites that have the sound beside the picture, as HLS allows: frames of AAC
/// with a tag in front that says when they play.
async fn a_picture_and_its_raw_sound(
    name: &str,
    pictures: &[&str],
    media: impl FnOnce(&mut CoreConfig),
) {
    let s = Setup::new(name, |cfg| {
        cfg.extractors = CoreConfig::new("").extractors;
        media(cfg);
    })
    .await;
    for &picture in pictures {
        // When the first one is shown.
        let start = match picture {
            "ts" => 1_026_000,
            "wraps" => ROUND - 28_592,
            _ => 900_000,
        };
        // From the start, a little before it as an encoder does, and half a
        // second later. Once the clock starts anew between the two.
        for (first, lead) in [(0, 0), (0, FRAME), (24, 0), (24, 700)] {
            let begins = (start + first as u64 * FRAME - lead) % ROUND;
            let (pieces, click) = pieces_with_a_click(first, begins);
            let folder = format!("/{picture}-{first}-{lead}");
            let link = serve_beside(&s.server, &folder, picture, &pieces);
            let id = s.core.add(AddRequest::new(link)).await.unwrap();
            let done = s.completes(id).await;
            assert_eq!(done.name, "master.mp4", "{folder}");
            assert_eq!(s.files(), ["master.mp4"], "{folder}");
            let bytes = std::fs::read(done.dest.unwrap()).unwrap();
            let all = movie(&bytes);
            let frames = pieces.iter().map(|piece| aac_frames(&piece[73..]).len());
            assert_eq!(all.video, [75], "{folder}");
            assert_eq!(all.sound, [frames.sum::<usize>()], "{folder}");

            let (flash, heard) = flash_and_click(&bytes, click);
            // In the stream the flash is a second after the first picture.
            let late = (first + click) as f64 * FRAME as f64 - lead as f64 - TICKS as f64;
            let apart = heard - flash - late / TICKS as f64;
            assert!(apart.abs() < 0.001, "{folder}: {apart} s off");
            s.core.remove(id, true).await.unwrap();
        }
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_and_raw_sound_beside_it_stay_together_without_ffmpeg() {
    a_picture_and_its_raw_sound("parts-beside", &["ts", "wraps", "mp4"], |_| {}).await;
}

/// For what only ffmpeg can do with them.
///
/// Without the picture whose clock starts anew right behind its start: there
/// ffmpeg sees a start before zero, and the picture is a third of a second off.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_picture_and_raw_sound_beside_it_stay_together_with_ffmpeg_alone() {
    let ffmpeg = allmedia_media_ffmpeg::FfmpegBackend::find();
    let router = MediaRouter::new(vec![Arc::new(ffmpeg)]);
    let media = |cfg: &mut CoreConfig| cfg.media = Some(router);
    a_picture_and_its_raw_sound("parts-beside-real", &["ts", "mp4"], media).await;
}

/// Serves pieces under these names, and their playlist, which says no more of
/// them.
fn serve_pieces(server: &Server, folder: &str, ext: &str, pieces: &[Vec<u8>]) -> Url {
    let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n".to_owned();
    for (n, piece) in pieces.iter().enumerate() {
        server.add_body(&format!("{folder}/{n}.{ext}"), piece.clone(), "\"s\"");
        list += &format!("#EXTINF:1,\n{n}.{ext}\n");
    }
    let path = format!("{folder}/index.m3u8");
    server.add_body(&path, (list + "#EXT-X-ENDLIST\n").into(), "\"l\"");
    server.url_for(&path)
}

/// Where the frames of an MP3 of MPEG-2 at 22.05 kHz are.
fn frames_of_mp3(file: &[u8]) -> Vec<usize> {
    const KBPS: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let (mut at, mut all) = (0, Vec::new());
    while let Some([0xFF, 0xF3, third, _]) = file.get(at..at + 4) {
        all.push(at);
        at += 72_000 * KBPS[usize::from(third >> 4)] / 22_050 + usize::from(third >> 1 & 1);
    }
    assert_eq!(at, file.len());
    all
}

/// The length of a file as ffprobe sees it, if it is installed.
fn seconds_by_ffprobe(file: &std::path::Path) -> Option<f64> {
    let ran = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-of", "csv=p=0"])
        .args(["-show_entries", "format=duration"])
        .arg(file)
        .output()
        .ok()?;
    Some(
        String::from_utf8(ran.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap(),
    )
}

/// Ten seconds of silence and ten of noise: by the bitrate of the start it
/// would be half a minute.
#[tokio::test(flavor = "multi_thread")]
async fn a_joined_mp3_says_how_long_all_of_it_is() {
    let s = Setup::new("parts-vbr", |_| {}).await;
    let pieces = [0, 1, 2, 3, 4].map(|n| sound_file(&format!("vbr/{n}.mp3")));
    // The first piece says how long it is itself, and that must not stay.
    let has = |bytes: &[u8]| {
        let all = bytes.windows(4);
        all.filter(|here| [b"Xing", b"Info"].contains(&(*here).try_into().unwrap()))
            .count()
    };
    assert_eq!(has(&pieces[0]), 1);
    let link = serve_pieces(&s.server, "/vbr", "mp3", &pieces);
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let done = s.completes(id).await;
    let file = done.dest.unwrap();
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(has(&bytes), 1);

    let places = frames_of_mp3(&bytes);
    let number = |at: usize| u32::from_be_bytes(*bytes[at..].first_chunk().unwrap()) as usize;
    // Behind the header and nine bytes of side information.
    assert_eq!(&bytes[13..17], b"Xing");
    let (has, frames, size) = (number(17), number(21), number(25));
    assert_eq!((has, frames, size), (7, places.len() - 1, bytes.len()));
    let seconds = frames as f64 * 576.0 / 22_050.0;
    assert!((19.9..20.3).contains(&seconds), "{seconds}");
    if let Some(seen) = seconds_by_ffprobe(&file) {
        assert!((seen - seconds).abs() < 0.1, "{seen}");
    }
    // Where each hundredth of the time begins, as a part of 256.
    for (part, place) in bytes[29..129].iter().enumerate() {
        let frame = places[1 + part * frames / 100];
        let said = usize::from(*place) * size / 256;
        assert!(said <= frame && frame - said <= size / 256 + 1, "{part}");
    }
    s.core.shutdown().await.unwrap();
}

/// A stream that goes over from one show to the next.
fn from_stereo_to_mono() -> [Vec<u8>; 3] {
    ["stereo", "1", "2"].map(|name| sound_file(&format!("{name}.mp3")))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_mp3_that_changes_part_way_is_named_and_saved_with_ffmpeg() {
    let mut s = Setup::new("parts-change", gated(&Gate::default())).await;
    let rate = [
        sound_file("0.mp3"),
        sound_file("vbr/0.mp3"),
        sound_file("1.mp3"),
    ];
    let whole = vec![from_stereo_to_mono().concat()];
    let mut last = None;
    for (folder, pieces, what) in [
        (
            "/rate",
            &rate[..],
            "its sampling rate from 44.1 to 22.05 kHz",
        ),
        // One piece can do so too.
        ("/whole", &whole, "from stereo to mono"),
        ("/layout", &from_stereo_to_mono(), "from stereo to mono"),
    ] {
        let link = serve_pieces(&s.server, folder, "mp3", pieces);
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        let why = expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
        let wanted = format!(
            "the sound changes {what} part-way. ffmpeg can save it: install ffmpeg, or pick \
             another format"
        );
        assert_eq!(why, wanted, "{folder}");
        if let Some(before) = last.replace(id) {
            s.core.remove(before, true).await.unwrap();
        }
    }
    // The user does so, and nothing is downloaded a second time.
    let id = last.unwrap();
    let tape = Tape::default();
    s.cfg.media = Some(tape.behind_cutlass());
    s.restart().await;
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "index.mp3");
    assert_eq!(tape.done(), ["extract audio from MP3 (MP3) into MP3"]);
    assert_eq!(s.requests_to("/layout/1.mp3"), 1);
    // A frame in front could not speak for both, and there is none.
    let bytes = std::fs::read(done.dest.unwrap()).unwrap();
    assert!(!bytes.windows(4).any(|at| at == b"Info" || at == b"Xing"));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn an_mp3_that_changes_part_way_is_saved_with_the_real_ffmpeg() {
    let s = Setup::new("parts-change-real", |cfg| cfg.media = None).await;
    let link = serve_pieces(&s.server, "/layout", "mp3", &from_stereo_to_mono());
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let done = s.completes(id).await;
    let file = done.dest.unwrap();
    assert_eq!(done.name, "index.mp3");
    assert_eq!(codecs(&file), ["mp3"]);
    let seconds = seconds_by_ffprobe(&file).unwrap();
    assert!((2.85..3.05).contains(&seconds), "{seconds}");
    s.core.shutdown().await.unwrap();
}

/// Only the names of the pieces say that they are sound, and they are wrong.
#[tokio::test(flavor = "multi_thread")]
async fn pieces_that_are_named_as_sound_keep_their_picture() {
    let s = Setup::new("parts-misnamed", |_| {}).await;
    let ts = [0, 1, 2].map(|n| fixture(&format!("ts/h264-{n}.ts")));
    let origin = movie(&fixture("ts/h264.mp4"));
    for ext in ["aac", "mp3"] {
        let link = serve_pieces(&s.server, &format!("/{ext}"), ext, &ts);
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        let done = s.is_all_there_is(id, &origin).await;
        assert_eq!(done.name, "index.mp4", "{ext}");
        s.core.remove(id, true).await.unwrap();
    }
    // Where the playlist says that it is sound, that is no guess.
    let link = s.server.url_for("/aac/index.m3u8");
    s.offer(vec![Format {
        protocol: allmedia_extract::types::Protocol::Hls,
        ..aac("sound", link)
    }]);
    let id = s.add().await;
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset.m4a");
    let made = movie(&std::fs::read(done.dest.unwrap()).unwrap());
    assert_eq!((made.video, made.sound), (vec![], origin.sound));
    s.core.shutdown().await.unwrap();
}

/// Pieces come from strangers. Whatever is wrong with one is said, and nothing
/// of it is saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_piece_of_the_sound_beside_a_picture_is_named() {
    let s = Setup::new("parts-beside-broken", |cfg| {
        cfg.extractors = CoreConfig::new("").extractors;
    })
    .await;
    let (good, click) = pieces_with_a_click(0, 1_026_000);
    let with = |index: usize, piece: Vec<u8>| {
        let mut pieces = good.to_vec();
        pieces[index] = piece;
        pieces
    };
    // A tag that says it is 256 MB long.
    let mut huge = good[1].clone();
    huge[6..10].fill(0x7F);
    let empty = || with_time(0, b"");
    for (case, pieces, why) in [
        (
            "huge",
            with(1, huge.clone()),
            "piece 2 of 3 is cut off inside its tag",
        ),
        (
            "huge-first",
            with(0, huge),
            "piece 1 of 3 is cut off inside its tag",
        ),
        (
            "cut",
            with(2, good[2][..40].to_vec()),
            "piece 3 of 3 is cut off inside its tag",
        ),
        (
            "mp3",
            with(1, sound_file("1.mp3")),
            "piece 2 of 3 is MP3, and the ones before it are raw AAC",
        ),
        (
            "page",
            with(1, b"<!DOCTYPE html><p>No such file</p>".to_vec()),
            "piece 2 of 3 is a web page, not media",
        ),
        (
            "zeros",
            with(1, vec![0; 3000]),
            "piece 2 of 3 is not raw AAC",
        ),
        ("empty", vec![empty(), empty()], "there is no sound in it"),
    ] {
        let folder = format!("/{case}");
        let link = serve_beside(&s.server, &folder, "ts", &pieces);
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        let said = expect_failure(&s.core, id, FailureKind::Server).await;
        assert_eq!(said, format!("the sound can't be used: {why}"), "{case}");
        s.core.remove(id, true).await.unwrap();
        assert_eq!(s.files(), [""; 0], "{case}");
    }
    // These do no harm: no time, one that no clock has, a time that is far
    // away, a piece without sound, and one that ends in the middle of a frame.
    let raw = |n: usize| good[n][73..].to_vec();
    let cut = good[2][..good[2].len() - 5].to_vec();
    for (case, pieces, frames) in [
        ("untimed", vec![raw(0), raw(1), raw(2)], 140),
        ("timeless", with(0, with_time(u64::MAX, &raw(0))), 140),
        ("far", with(0, with_time(1 << 32, &raw(0))), 140),
        ("nothing", with(1, empty()), 94),
        ("unfinished", with(2, cut), 139),
    ] {
        let link = serve_beside(&s.server, &format!("/{case}"), "ts", &pieces);
        let id = s.core.add(AddRequest::new(link)).await.unwrap();
        let done = s.completes(id).await;
        let bytes = std::fs::read(done.dest.unwrap()).unwrap();
        let made = movie(&bytes);
        assert_eq!((made.video, made.sound), (vec![75], vec![frames]), "{case}");
        if case == "untimed" {
            // With nothing to go by both start together.
            let (flash, heard) = flash_and_click(&bytes, click);
            assert!((heard - flash - 0.0027).abs() < 0.001, "{heard} {flash}");
        }
        s.core.remove(id, true).await.unwrap();
    }
    s.core.shutdown().await.unwrap();
}
