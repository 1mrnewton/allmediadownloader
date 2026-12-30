//! DASH streams, from a page with a link to a manifest to one finished file.
//! The stream is real, and the results are read back.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Choice, Core, CoreConfig, CoreError, CoreHandle, DEFAULT_FORMAT, DiskProblem,
    FailureKind, Inspection, JobId, JobState, JobView,
};
use allmedia_extract::{
    Url,
    types::{Format, Protocol},
};
use allmedia_testkit::{Page, Server, ServerConfig, serve, serve_pages_logged};
use cutlass_isobmff::{Demux, Edit, IsoBmff, MediaKind, SliceSource};
use support::{av::*, *};

/// The ids of the stream's tracks.
const BIG: &str = "0";
const SMALL: &str = "1";
const SOUND: &str = "2";

/// The files of the stream of `fixtures/dash`, without its manifest.
const FILES: [&str; 16] = [
    "init-0.m4s",
    "0-1.m4s",
    "0-2.m4s",
    "0-3.m4s",
    "0-4.m4s",
    "init-1.m4s",
    "1-1.m4s",
    "1-2.m4s",
    "1-3.m4s",
    "1-4.m4s",
    "init-2.m4s",
    "2-1.m4s",
    "2-2.m4s",
    "2-3.m4s",
    "2-4.m4s",
    "2-5.m4s",
];

fn film(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dash");
    std::fs::read(folder.join(name)).unwrap()
}

fn manifest() -> String {
    String::from_utf8(film("film.mpd")).unwrap()
}

/// What a finished file has: how high its picture is, and when the picture
/// and the sound start and end, in milliseconds. `None` for what is not
/// there.
#[derive(Debug, PartialEq)]
struct Made {
    height: Option<u32>,
    video: Option<(i64, i64)>,
    sound: Option<(i64, i64)>,
}

fn made(file: &Path) -> Made {
    let bytes = std::fs::read(file).unwrap();
    let mut source = SliceSource::new(&bytes);
    let mut file = IsoBmff::open(&mut source).unwrap();
    let mut made = Made {
        height: None,
        video: None,
        sound: None,
    };
    // The timescale of the whole movie, which waits are given in.
    let mvhd = bytes.windows(4).position(|four| four == b"mvhd").unwrap();
    assert_eq!(bytes[mvhd + 4], 0, "a short header");
    let movie = u32::from_be_bytes(*bytes[mvhd + 16..].first_chunk().unwrap());
    // An edit list says how long to wait with a track, in milliseconds, and
    // what is left out of its front, in ticks.
    let starts = |edits: &[Edit]| match edits {
        [] => (0, 0),
        [all] => (0, all.media_time.unwrap()),
        [wait, all] if wait.media_time.is_none() => {
            let wait = wait.segment_duration as i64 * 1000 / i64::from(movie);
            (wait, all.media_time.unwrap())
        }
        other => panic!("{other:?}"),
    };
    let mut tracks = Vec::new();
    for stream in file.streams() {
        let mut is_video = false;
        if let MediaKind::Video(params) = &stream.params.kind {
            made.height = Some(params.height);
            is_video = true;
        }
        tracks.push((stream.params.track_id, is_video, starts(&stream.edits)));
    }
    while let Some(packet) = file.read_packet(&mut source).unwrap() {
        assert!(!packet.payload.is_empty());
        let of = |(id, ..): &&(u32, bool, (i64, i64))| *id == packet.track_id;
        let (_, is_video, (wait, hidden)) = tracks.iter().find(of).unwrap();
        let ms = |ticks: i64| wait + (ticks - hidden) * 1000 / i64::from(packet.timescale.0);
        let (from, to) = (ms(packet.pts), ms(packet.pts + packet.duration as i64));
        let span = if *is_video {
            &mut made.video
        } else {
            &mut made.sound
        };
        let (start, end) = span.get_or_insert((from, to));
        *start = (*start).min(from);
        *end = (*end).max(to);
    }
    made
}

/// Two moments, give or take one frame of the picture.
#[track_caller]
fn is_about(found: i64, wanted: i64) {
    assert!((found - wanted).abs() <= 45, "{found} is not {wanted}");
}

/// The file has the picture of this height and the sound, both from the
/// start to `end` milliseconds.
#[track_caller]
fn is_whole(file: &Path, height: u32, end: i64) {
    let made = made(file);
    assert_eq!(made.height, Some(height));
    let (video, sound) = (made.video.unwrap(), made.sound.unwrap());
    is_about(video.0, sound.0);
    is_about(video.1 - video.0, end);
    is_about(sound.1 - sound.0, end);
}

/// Serves the stream in `folder`, and `manifest` as `film.mpd` in it.
fn serve_film(server: &Server, folder: &str, manifest: &str) -> Url {
    for name in FILES {
        server.add_body(&format!("{folder}{name}"), film(name), "\"piece\"");
    }
    let path = format!("{folder}film.mpd");
    server.add_body(&path, manifest.as_bytes().to_vec(), "\"mpd\"");
    server.url_for(&path)
}

/// The formats an extractor makes of the manifest at `url`.
fn tracks(url: &Url) -> Vec<Format> {
    let of = |id: &str, format: Format| Format {
        id: format!("dash-{id}"),
        protocol: Protocol::Dash,
        track: Some(id.to_owned()),
        ..format
    };
    vec![
        of(SMALL, h264("", 180, url.clone())),
        of(BIG, h264("", 720, url.clone())),
        of(SOUND, aac("", url.clone())),
    ]
}

struct Setup {
    server: Server,
    site: Site,
    formats: Arc<Mutex<Vec<Format>>>,
    cfg: CoreConfig,
    core: CoreHandle,
    dir: TestDir,
}

impl Setup {
    async fn new(name: &str, change: impl FnOnce(&mut CoreConfig)) -> Self {
        let server = serve(ServerConfig::new(KIB)).await;
        let formats = Arc::new(Mutex::new(Vec::new()));
        let site = Site::new({
            let formats = formats.clone();
            move |url| page(url, "Film", formats.lock().unwrap().clone())
        });
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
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
            dir,
        }
    }

    /// The page offers the stream with this manifest, served in `folder`.
    fn offer(&self, folder: &str, manifest: &str) {
        let url = serve_film(&self.server, folder, manifest);
        *self.formats.lock().unwrap() = tracks(&url);
    }

    /// The last piece of the best picture takes its time, wherever it is
    /// served from.
    fn slow_down(&self, folder: &str) {
        let path = format!("{folder}0-4.m4s");
        let body = padded(film("0-4.m4s"), 4 * 1024 * KIB);
        self.server.add_body(&path, body, "\"piece\"");
        self.server
            .set_chunk_delay(&path, Duration::from_millis(100));
    }

    async fn add(&self) -> JobId {
        let page = format!("{}/watch/1", self.server.base);
        self.core.add(AddRequest::new(page)).await.unwrap()
    }

    /// A job for the stream in `folder` that has everything but the piece
    /// that takes its time.
    async fn half_way(&self, folder: &str) -> JobId {
        self.offer(folder, &manifest());
        self.slow_down(folder);
        let id = self.add().await;
        let work = self.dir.join(format!("downloads/.amd-{id}"));
        // The list of the pieces that are complete, one in a line.
        let complete = |part: &str| {
            let list = std::fs::read_to_string(work.join(part).join("stream.state"));
            list.map_or(0, |list| list.matches(".m4s ").count())
        };
        // Each with its initialization section. The note about the sound is
        // the last thing that is written for it.
        wait_until("the other pieces", || {
            work.join("part-1.pieces").exists()
                && (complete("part-0"), complete("part-1")) == (4, 6)
        })
        .await;
        id
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }

    /// The finished file is there, whole, and nothing beside it.
    async fn is_all_there_is(&self, id: JobId, height: u32) -> JobView {
        let done = self.completes(id).await;
        is_whole(done.dest.as_ref().unwrap(), height, 2000);
        assert_eq!(self.files(), [done.name.as_str()]);
        done
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.dir.join("downloads"))
    }

    fn requests_to(&self, path: &str) -> usize {
        self.server.state.requests_to(path).len()
    }

    /// How often each file of the stream in `folder` was asked for.
    fn requests_in(&self, folder: &str) -> Vec<(&'static str, usize)> {
        FILES
            .map(|name| (name, self.requests_to(&format!("{folder}{name}"))))
            .into()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_a_manifest_becomes_one_file_with_the_best_picture_and_the_sound() {
    // The app's own extractors, on a page as a site writes one.
    let html = r#"<title>Colour bars</title><video src="/film/film.mpd"></video>"#;
    let mut pages = vec![
        Page::new("/post/1", "text/html", html),
        Page::new("/film/film.mpd", "application/dash+xml", manifest()),
    ];
    for name in FILES {
        let path = format!("/film/{name}");
        pages.push(Page::new(&path, "video/mp4", film(name)));
    }
    let site = serve_pages_logged(pages).await;
    let dir = temp_dir("dash-page");
    let mut cfg = config(&dir);
    assert_eq!(cfg.format, None, "the best there is");
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg).await.unwrap();
    let link = format!("{}/post/1", site.base);

    let Inspection::Media { info, pick, .. } = core.inspect(&link).await.unwrap() else {
        panic!("not media");
    };
    assert_eq!(info.formats.len(), 3, "{:?}", info.formats);
    assert_eq!(pick.unwrap().ids, ["dash-0", "dash-2"]);

    let looked = site.requests_to("/film/film.mpd").len();
    let id = core.add(AddRequest::new(&link)).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "Colour bars.mp4");
    assert_eq!(done.details.format.as_deref(), Some("720p mp4"));
    is_whole(done.dest.as_ref().unwrap(), 720, 2000);
    assert_eq!(
        done.downloaded,
        std::fs::metadata(done.dest.unwrap()).unwrap().len()
    );
    assert_eq!(files_in(&dir.join("downloads")), ["Colour bars.mp4"]);
    // Once to list the formats and once to choose; both parts go by that.
    assert_eq!(site.requests_to("/film/film.mpd").len() - looked, 2);
    assert!(site.requests_to("/film/1-1.m4s").is_empty());

    // The bare link of the manifest is as good, and a smaller picture is
    // had by asking for it.
    let mut request = AddRequest::new(format!("{}/film/film.mpd", site.base));
    request.format = Some("b[height<=360]/bv[height<=360]+ba".into());
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    is_whole(done.dest.as_ref().unwrap(), 180, 2000);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn one_track_alone_becomes_a_file_too() {
    let s = Setup::new("dash-alone", |_| {}).await;
    s.offer("/film/", &manifest());
    for (choice, name, height) in [("ba", "Film.m4a", None), ("dash-1", "Film.mp4", Some(180))] {
        let mut request = AddRequest::new(format!("{}/watch/1", s.server.base));
        request.format = Some(choice.into());
        let id = s.core.add(request).await.unwrap();
        let done = s.completes(id).await;
        assert_eq!(done.name, name);
        let made = made(&done.dest.unwrap());
        assert_eq!(made.height, height);
        assert_eq!(made.sound.is_some(), height.is_none());
        s.core.remove(id, true).await.unwrap();
        assert_eq!(s.files(), [""; 0]);
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_from_a_manifest_and_a_sound_in_a_file_are_joined() {
    let s = Setup::new("dash-mixed", |_| {}).await;
    s.offer("/film/", &manifest());
    s.server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
    s.formats.lock().unwrap()[2] = aac("sound", s.server.url_for("/a.m4a"));
    let id = s.add().await;
    let done = s.completes(id).await;
    let made = made(&done.dest.unwrap());
    assert_eq!(made.height, Some(720));
    is_about(made.video.unwrap().0, made.sound.unwrap().0);
    assert_eq!(s.files(), ["Film.mp4"]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_stream_goes_on_after_a_restart() {
    let mut s = Setup::new("dash-resume", |_| {}).await;
    let id = s.half_way("/film/").await;
    s.core.pause(id).await.unwrap();
    let paused = wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    assert!(paused.downloaded > 0);
    assert!(paused.details.total_is_estimate);
    assert_eq!(s.files(), [format!(".amd-{id}")]);

    s.restart().await;
    let still = job(&s.core, id).await;
    assert!(still.details.total_is_estimate);
    assert_eq!(
        (still.state, still.downloaded),
        (JobState::Paused, paused.downloaded)
    );
    s.server.set_chunk_delay("/film/0-4.m4s", Duration::ZERO);
    let before = s.requests_in("/film/");
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, 720).await;
    for ((name, before), (_, now)) in before.into_iter().zip(s.requests_in("/film/")) {
        assert_eq!(now > before, name == "0-4.m4s", "{name}: {before}, {now}");
    }
    s.core.shutdown().await.unwrap();
}

/// Puts what is on disk at this moment in the place of what the core leaves
/// when it stops, as a crash does.
async fn crash(s: &Setup, name: &str) {
    let after = temp_dir(name);
    copy(&s.dir, &after);
    s.core.shutdown().await.unwrap();
    // The database is closed a moment later, and must not be overwritten
    // before that.
    let journal = s.dir.join("amd.sqlite3-wal");
    wait_until("the database is closed", || !journal.exists()).await;
    std::fs::remove_dir_all(s.dir.join("downloads")).unwrap();
    copy(&after, &s.dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_crash_leaves_is_gone_on_with() {
    let s = Setup::new("dash-crash", |_| {}).await;
    let id = s.half_way("/film/").await;
    wait_for(&s.core, id, "some progress", |j| j.downloaded > 0).await;
    // Progress is saved now and then; what is on disk is what counts.
    crash(&s, "dash-crash-after").await;

    s.server.set_chunk_delay("/film/0-4.m4s", Duration::ZERO);
    let before = s.requests_in("/film/");
    let s = Setup {
        core: Core::spawn(s.cfg.clone()).await.unwrap(),
        ..s
    };
    s.is_all_there_is(id, 720).await;
    for ((name, before), (_, now)) in before.into_iter().zip(s.requests_in("/film/")) {
        assert_eq!(now > before, name == "0-4.m4s", "{name}: {before}, {now}");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_before_the_first_save_costs_no_piece_that_is_there() {
    let mut s = Setup::new("dash-unsaved", |cfg| {
        cfg.save_interval = Duration::from_secs(3600);
        cfg.resume_on_start = false;
    })
    .await;
    let id = s.half_way("/film/").await;
    crash(&s, "dash-unsaved-after").await;
    let store = allmedia_store::Store::open(&s.dir.join("amd.sqlite3")).unwrap();
    let stored = store.get_job(id).await.unwrap().unwrap();
    assert_eq!((stored.downloaded, stored.resume), (0, None));
    drop(store);

    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    let found = job(&s.core, id).await;
    let pieces = ["init-0", "0-1", "0-2", "0-3"].iter();
    let sound = ["init-2", "2-1", "2-2", "2-3", "2-4", "2-5"].iter();
    let there: usize = (pieces.chain(sound))
        .map(|name| film(&format!("{name}.m4s")).len())
        .sum();
    assert_eq!(
        (found.state, found.downloaded),
        (JobState::Paused, there as u64)
    );

    s.server.set_chunk_delay("/film/0-4.m4s", Duration::ZERO);
    let before = s.requests_in("/film/");
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, 720).await;
    for ((name, before), (_, now)) in before.into_iter().zip(s.requests_in("/film/")) {
        assert_eq!(now > before, name == "0-4.m4s", "{name}: {before}, {now}");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_with_files_leaves_nothing() {
    let gate = Gate::shut();
    let router = gate.router();
    let s = Setup::new("dash-remove", |cfg| cfg.media = Some(router)).await;
    let gone = async |id| {
        s.core.remove(id, true).await.unwrap();
        wait_until("an empty folder", || s.files().is_empty()).await;
        assert!(s.core.list().await.unwrap().is_empty());
    };
    // During the download, and paused.
    let id = s.half_way("/film/").await;
    gone(id).await;
    let id = s.half_way("/film/").await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    gone(id).await;

    // While the file is being made: the tracks are laid out by then.
    s.offer("/film/", &manifest());
    s.server.set_chunk_delay("/film/0-4.m4s", Duration::ZERO);
    let id = s.add().await;
    wait_until("the finish has begun", || gate.begun() == 1).await;
    assert!(!s.files().is_empty());
    gone(id).await;

    gate.open();
    let id = s.add().await;
    s.completes(id).await;
    gone(id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_link_that_runs_out_in_the_middle_is_got_from_the_page() {
    let s = Setup::new("dash-refresh", |_| {}).await;
    let id = s.half_way("/1/").await;
    // A fresh manifest is under another link, and so are its pieces.
    let fresh = serve_film(&s.server, "/2/", &manifest());
    *s.formats.lock().unwrap() = tracks(&fresh);
    assert_eq!(s.site.extractions(), 1);
    for name in FILES.iter().chain(&["film.mpd"]) {
        s.server.expire(&format!("/1/{name}"));
    }

    s.is_all_there_is(id, 720).await;
    assert_eq!(s.site.extractions(), 2);
    assert_eq!(s.requests_to("/2/film.mpd"), 1);
    let again: Vec<_> = (s.requests_in("/2/").into_iter())
        .filter(|(_, requests)| *requests > 0)
        .collect();
    assert_eq!(again, [("0-4.m4s", 1)], "only what was missing");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_runs_out_during_a_pause_costs_nothing() {
    let mut s = Setup::new("dash-paused-refresh", |_| {}).await;
    let id = s.half_way("/1/").await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    s.restart().await;
    s.offer("/2/", &manifest());
    for name in FILES.iter().chain(&["film.mpd"]) {
        s.server.expire(&format!("/1/{name}"));
    }
    s.core.resume(id).await.unwrap();
    s.is_all_there_is(id, 720).await;
    let again: Vec<_> = (s.requests_in("/2/").into_iter())
        .filter(|(_, requests)| *requests > 0)
        .collect();
    assert_eq!(again, [("0-4.m4s", 1)], "only what was missing");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_speed_limit_holds_for_a_stream() {
    let s = Setup::new("dash-speed", |_| {}).await;
    s.offer("/film/", &manifest());
    let body = padded(film("0-4.m4s"), 1024 * KIB);
    s.server.add_body("/film/0-4.m4s", body, "\"piece\"");
    s.core.set_speed_limit(16 * KIB as u64).await.unwrap();
    let id = s.add().await;
    // At this speed it takes a minute, on any machine.
    wait_for(&s.core, id, "some progress", |j| j.downloaded > 0).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let held = job(&s.core, id).await;
    assert_eq!(held.state, JobState::Downloading);
    assert!(held.downloaded < 512 * KIB as u64, "{}", held.downloaded);
    s.core.set_speed_limit(0).await.unwrap();
    s.is_all_there_is(id, 720).await;
    s.core.shutdown().await.unwrap();
}

/// The manifest with `head` at the start of each of its sets.
fn protected() -> String {
    let widevine =
        r#"<ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>"#;
    manifest().replace("<Representation ", &format!("{widevine}<Representation "))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_protected_stream_is_refused_as_such_and_leaves_nothing() {
    let s = Setup::new("dash-drm", |_| {}).await;
    // The page does not say it: the manifest does, when it is read.
    s.offer("/film/", &protected());
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::Drm).await;
    assert!(reason.contains("DRM"), "{reason}");
    assert_eq!(s.files(), [""; 0]);
    assert!(s.requests_in("/film/").iter().all(|(_, asked)| *asked == 0));

    // A choice of one of its formats ends the same way.
    let mut request = AddRequest::new(format!("{}/watch/2", s.server.base));
    request.ask = Ask::Always;
    let id = s.core.add(request).await.unwrap();
    wait_for(&s.core, id, "the question", |j| j.details.awaiting_choice).await;
    let choice = Choice::Formats(vec!["dash-1".into(), "dash-2".into()]);
    match s.core.choose(id, choice).await {
        Err(CoreError::Failed(why)) => assert_eq!(why.kind, FailureKind::Drm),
        Ok(()) => {
            expect_failure(&s.core, id, FailureKind::Drm).await;
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.files(), [""; 0]);

    // It became protected during a pause: what was there is of no use.
    let id = s.half_way("/later/").await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "pause", is(JobState::Paused)).await;
    s.offer("/later/", &protected());
    s.core.resume(id).await.unwrap();
    expect_failure(&s.core, id, FailureKind::Drm).await;
    assert_eq!(s.files(), [""; 0]);
    // Nobody is told that there is something to go on from.
    assert_eq!(job(&s.core, id).await.downloaded, 0);

    // Or in the middle of the download, when the fresh link is read.
    let id = s.half_way("/old/").await;
    s.offer("/new/", &protected());
    for name in FILES.iter().chain(&["film.mpd"]) {
        s.server.expire(&format!("/old/{name}"));
    }
    expect_failure(&s.core, id, FailureKind::Drm).await;
    assert_eq!(s.files(), [""; 0]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_stream_is_refused_with_clear_words() {
    let s = Setup::new("dash-live", |_| {}).await;
    s.offer("/film/", &manifest().replace("\"static\"", "\"dynamic\""));
    let id = s.add().await;
    let (failed, reason) = wait_for_failure(&s.core, id).await;
    assert!(reason.contains("live"), "{reason}: {failed:?}");
    assert_eq!(s.files(), [""; 0]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_better_pair_that_needs_ffmpeg_gives_way_and_alone_says_so() {
    let s = Setup::new("dash-odd", |_| {}).await;
    let set = |kind: &str, id: &str, codec: &str, size: &str| {
        format!(
            r#"<AdaptationSet mimeType="{kind}/mp4"><Representation id="{id}" codecs="{codec}"
               bandwidth="900000" {size}><BaseURL>{id}.mp4</BaseURL></Representation></AdaptationSet>"#
        )
    };
    // Codecs that Cutlass does not copy.
    let odd = [
        set(
            "video",
            "mpeg4",
            "mp4v.20.9",
            r#"width="3840" height="2160""#,
        ),
        set("audio", "dolby", "ec-3", ""),
    ]
    .concat();
    let both = manifest().replace("</Period>", &format!("{odd}</Period>"));
    s.offer("/film/", &both);
    let url = s.server.url_for("/film/film.mpd");
    let of = |id: &str, codec: &str, format: Format| Format {
        id: id.into(),
        protocol: Protocol::Dash,
        track: Some(id.into()),
        vcodec: format.vcodec.is_some().then(|| codec.into()),
        acodec: format.acodec.is_some().then(|| codec.into()),
        ..format
    };
    let others = [
        of("mpeg4", "mp4v.20.9", h264("", 2160, url.clone())),
        of("dolby", "ec-3", aac("", url)),
    ];
    s.formats.lock().unwrap().extend(others.clone());
    let id = s.add().await;
    s.is_all_there_is(id, 720).await;

    *s.formats.lock().unwrap() = others.into();
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
    assert!(reason.contains("ffmpeg"), "{reason}");
    assert_eq!(s.requests_to("/film/mpeg4.mp4"), 0);
    s.core.shutdown().await.unwrap();
}

/// The stream twice, as two periods. The second starts where the first ends,
/// its pieces are in a folder of their own, and its clock starts at zero
/// again. `sound` is what the sound of the
/// second is given instead of a clock that starts with the period.
fn twice(sound: Option<&str>) -> String {
    let text = manifest();
    let (from, to) = (text.find("<Period").unwrap(), text.find("</MPD>").unwrap());
    let period = &text[from..to];
    let mut second = period.replace(
        r#"<Period id="0" start="PT0.0S">"#,
        r#"<Period id="1" start="PT2.0S">"#,
    );
    second = second.replace(r#"media=""#, r#"media="again/"#);
    if let Some(sound) = sound {
        let at = second.find(r#"timescale="48000""#).unwrap();
        second.insert_str(at, &format!("{sound} "));
    }
    let first = period.replace(r#"start="PT0.0S""#, r#"start="PT0.0S" duration="PT2.0S""#);
    text.replace(period, &(first + &second))
        .replace("PT2.0S\"\n\tmaxSegment", "PT4.0S\"\n\tmaxSegment")
}

#[tokio::test(flavor = "multi_thread")]
async fn several_periods_become_one_file_in_step() {
    let s = Setup::new("dash-periods", |_| {}).await;
    serve_film(&s.server, "/film/again/", "");
    s.offer("/film/", &twice(None));
    let id = s.add().await;
    let done = s.completes(id).await;
    is_whole(done.dest.as_ref().unwrap(), 720, 4000);
    assert_eq!(s.files(), ["Film.mp4"]);
    s.core.remove(id, true).await.unwrap();

    // The sound of the second period would begin before that of the first is
    // over: nobody can tell what goes with what.
    s.offer("/film/", &twice(Some(r#"presentationTimeOffset="96000""#)));
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::NeedsStreams).await;
    assert!(reason.contains("several parts"), "{reason}");
    assert_eq!(s.files(), [""; 0]);

    // The second period starts while the last segment of each track still
    // plays: 0.2 seconds of the picture and 0.13 of the sound are too much.
    let early = twice(None)
        .replacen("<S d=\"2816\" />", "", 1)
        .replace(r#"start="PT2.0S""#, r#"start="PT1.8S""#)
        .replace(r#"duration="PT2.0S""#, r#"duration="PT1.8S""#);
    s.offer("/film/", &early);
    let id = s.add().await;
    let reason = expect_failure(&s.core, id, FailureKind::NeedsStreams).await;
    assert!(reason.contains("several parts"), "{reason}");
    assert_eq!(s.files(), [""; 0]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_picture_alone_ends_with_its_periods_too() {
    let s = Setup::new("dash-periods-alone", |cfg| cfg.format = Some("bv".into())).await;
    serve_film(&s.server, "/film/again/", "");
    // The last half second of the first period is still listed, but the second
    // period has begun by then.
    let early = twice(None)
        .replace(r#"start="PT2.0S""#, r#"start="PT1.5S""#)
        .replace(r#"duration="PT2.0S""#, r#"duration="PT1.5S""#);
    s.offer("/film/", &early);
    let id = s.add().await;
    let done = s.completes(id).await;
    let made = made(done.dest.as_ref().unwrap());
    assert_eq!((made.height, made.sound), (Some(720), None));
    let (start, end) = made.video.unwrap();
    is_about(end - start, 3500);
    s.core.remove(id, true).await.unwrap();

    // Nothing comes after the last period, and it ends all the same.
    s.offer("/film/", &manifest().replace("PT2.0S", "PT1.5S"));
    let id = s.add().await;
    let done = s.completes(id).await;
    let made = self::made(done.dest.as_ref().unwrap());
    let (start, end) = made.video.unwrap();
    assert_eq!(end - start, 1500);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_cannot_fit_is_refused_with_what_it_needs() {
    let s = Setup::new("dash-no-room", |_| {}).await;
    // Some petabytes, by what the manifest says about the best picture.
    let rate = format!("bandwidth=\"{}\"", u64::MAX / 1000);
    let huge = manifest().replace("bandwidth=\"34000\"", &rate);
    assert_ne!(huge, manifest());
    s.offer("/film/", &huge);
    let id = s.add().await;
    expect_failure(&s.core, id, FailureKind::Disk).await;
    let failed = job(&s.core, id).await;
    let Some(DiskProblem::Full { room: Some(room) }) = failed.details.facts.disk else {
        panic!("{:?}", failed.details.facts);
    };
    assert!(room.free > 0 && room.needed > room.free, "{room:?}");
    let asked = s.requests_in("/film/");
    assert!(asked.iter().all(|(_, times)| *times == 0), "{asked:?}");
    assert_eq!(s.files(), [""; 0]);
    s.core.shutdown().await.unwrap();
}

/// Runs ffmpeg or ffprobe and gives what it says.
fn tool(program: &str, dir: &Path, args: &[&str]) -> String {
    let ran = std::process::Command::new(program)
        .args(["-v", "error"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success() && said.is_empty(), "{program}: {said}");
    String::from_utf8(ran.stdout).unwrap()
}

/// Every way ffmpeg writes a DASH stream, with the real ffmpeg behind
/// Cutlass and with Cutlass alone.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn the_streams_ffmpeg_makes_become_whole_files() {
    const H264: &str = "-c:v libx264 -g 12 -bf 2 -c:a aac";
    const VP9: &str = "-c:v libvpx-vp9 -deadline realtime -g 12 -c:a libopus";
    let ways = [
        ("number", H264, "-use_timeline 0", false),
        ("timeline", H264, "-use_timeline 1", false),
        ("single", H264, "-single_file 1", false),
        ("sidx", H264, "-single_file 1 -global_sidx 1", false),
        ("list", H264, "-use_template 0 -use_timeline 0", false),
        ("webm", VP9, "-dash_segment_type webm", false),
        (
            "webm-single",
            VP9,
            "-dash_segment_type webm -single_file 1",
            false,
        ),
        ("vp9-mp4", VP9, "-dash_segment_type mp4 -strict -2", true),
    ];
    for has_ffmpeg in [false, true] {
        let name = format!("dash-real-{has_ffmpeg}");
        let s = Setup::new(&name, |cfg| {
            cfg.extractors = CoreConfig::new("").extractors;
            if has_ffmpeg {
                cfg.media = None;
            }
        })
        .await;
        for (name, codecs, how, needs_ffmpeg) in ways {
            let dir = s.dir.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let sources = "-f lavfi -i testsrc2=d=5:s=320x240:r=24 -f lavfi -i sine=d=5:r=48000";
            let line = format!("{sources} {codecs} {how} -seg_duration 1 -f dash film.mpd");
            tool("ffmpeg", &dir, &line.split(' ').collect::<Vec<_>>());
            for file in files_in(&dir) {
                let body = std::fs::read(dir.join(&file)).unwrap();
                s.server.add_body(&format!("/{name}/{file}"), body, "\"f\"");
            }
            let link = s.server.url_for(&format!("/{name}/film.mpd"));
            let id = s.core.add(AddRequest::new(link)).await.unwrap();
            if needs_ffmpeg && !has_ffmpeg {
                expect_failure(&s.core, id, FailureKind::NeedsFfmpeg).await;
                assert_eq!(s.files(), [""; 0], "{name}");
                continue;
            }
            let done = s.completes(id).await;
            let file = done.dest.unwrap();
            let file = file.to_str().unwrap();
            let show = [
                "-show_entries",
                "packet=codec_type,pts_time",
                "-of",
                "csv=p=0",
            ];
            let packets = tool("ffprobe", &s.dir, &[&show[..], &[file]].concat());
            for kind in ["video", "audio"] {
                let times: Vec<f64> = (packets.lines())
                    .filter_map(|line| line.strip_prefix(kind)?.trim_matches(',').parse().ok())
                    .collect();
                let first = times.iter().copied().fold(f64::INFINITY, f64::min);
                let last = times.iter().copied().fold(0.0, f64::max);
                eprintln!(
                    "{has_ffmpeg} {name} {kind}: {first} to {last}, {}",
                    done.name
                );
                assert!(first.abs() < 0.09 && (4.85..5.1).contains(&last), "{name}");
            }
            // It decodes without a complaint.
            tool(
                "ffmpeg",
                &s.dir,
                &["-xerror", "-i", file, "-f", "null", "-"],
            );
            assert_eq!(s.files(), [done.name.as_str()], "{name}");
            s.core.remove(id, true).await.unwrap();
        }
        s.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tracks_that_are_whole_files_need_no_joining() {
    let s = Setup::new("dash-files", |_| {}).await;
    let set = |kind: &str, id: &str, codec: &str| {
        format!(
            r#"<AdaptationSet mimeType="{kind}/mp4"><Representation id="{id}" codecs="{codec}"
               bandwidth="9000"><BaseURL>{id}.mp4</BaseURL></Representation></AdaptationSet>"#
        )
    };
    let sets = set("video", BIG, "avc1.64000a") + &set("audio", SOUND, "mp4a.40.2");
    let manifest = format!(
        r#"<MPD type="static" mediaPresentationDuration="PT1S"><Period>{sets}</Period></MPD>"#
    );
    // As they are for playing at once, and in fragments.
    for (picture, sound) in [
        ("h264.mp4", "aac.m4a"),
        ("h264.frag.mp4", "aac.frag.m4a"),
        ("h264.frag.mp4", "aac.m4a"),
    ] {
        s.offer("/film/", &manifest);
        for (id, name) in [(BIG, picture), (SOUND, sound)] {
            let path = format!("/film/{id}.mp4");
            s.server
                .add_body(&path, fixture(name), &format!("\"{name}\""));
        }
        for (choice, ends) in [(DEFAULT_FORMAT, (1, 1)), ("ba", (0, 1)), ("bv", (1, 0))] {
            let mut request = AddRequest::new(format!("{}/watch/1", s.server.base));
            request.format = Some(choice.into());
            let id = s.core.add(request).await.unwrap();
            let done = s.completes(id).await;
            let file = done.dest.unwrap();
            let read = movie(&std::fs::read(&file).unwrap());
            assert_eq!((read.video.len(), read.sound.len()), ends, "{choice}");
            if ends == (1, 1) {
                assert_eq!(read, joined());
                let made = made(&file);
                // The first frame of this picture says 80 ms, and nothing in
                // the file takes that back.
                let late = if picture == "h264.frag.mp4" { 80 } else { 0 };
                is_about(made.video.unwrap().0, late);
                is_about(made.sound.unwrap().0, 0);
            }
            s.core.remove(id, true).await.unwrap();
            assert_eq!(s.files(), [""; 0]);
        }
    }
    s.core.shutdown().await.unwrap();
}
