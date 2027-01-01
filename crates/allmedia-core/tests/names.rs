//! Whose file has which name: downloads that want the same one, files that
//! turn up at a download's place, and names that are given back.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, sync::atomic::Ordering, time::Duration};

use allmedia_core::{
    AddRequest, Core, CoreConfig, CoreHandle, DiskProblem, JobId, JobState, JobView,
};
use allmedia_extract::ExtractError;
use allmedia_testkit::{Gate, Page, Server, ServerConfig, body_salted, serve, serve_pages};
use support::{av::*, *};

/// Long enough for [`hold_back`] with one connection.
const LONG: usize = 2048 * KIB;

/// More than the sound of [`Setup::with_parts`], which is there in no time.
const SOME_OF_PARTS: u64 = 512 * KIB as u64;

struct Setup {
    dir: TestDir,
    cfg: CoreConfig,
    server: Server,
    core: CoreHandle,
}

impl Setup {
    async fn new(name: &str) -> Self {
        let server = serve(ServerConfig::new(LONG)).await;
        let dir = temp_dir(name);
        let mut cfg = config(&dir);
        cfg.connections = Some(1);
        cfg.database = Some(dir.join("amd.sqlite3"));
        cfg.waits.looks = [10, 20, 40].map(Duration::from_millis);
        let core = Core::spawn(cfg.clone()).await.unwrap();
        Self {
            dir,
            cfg,
            server,
            core,
        }
    }

    /// Its page `/watch/1` has a video and a sound that are joined.
    async fn with_parts(name: &str) -> (Self, Site) {
        let mut s = Self::new(name).await;
        let site = Site::new(|_| Err(ExtractError::NotFound));
        s.serve_parts(&site);
        s.cfg.extractors = site.registry();
        s.core.shutdown().await.unwrap();
        s.core = Core::spawn(s.cfg.clone()).await.unwrap();
        (s, site)
    }

    fn serve_parts(&self, site: &Site) {
        let pair = vec![
            h264("v", 1080, self.server.url_for("/v.mp4")),
            aac("a", self.server.url_for("/a.m4a")),
        ];
        site.set(move |url| page(url, "Sunset", pair.clone()));
        let video = padded(fixture("h264.mp4"), 4 * LONG);
        self.server.add_body("/v.mp4", video, "\"v\"");
        self.server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
    }

    /// From here on a request that fails is repeated at once, for a download
    /// that is to fail. [`hold_back`] is no way to catch one of these: a
    /// [`Gate`] is.
    async fn repeats_at_once(&mut self) {
        self.cfg.waits.retry = Some(Duration::from_millis(10));
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.cfg.clone()).await.unwrap();
    }

    async fn half_way_of_parts(&self) -> JobId {
        hold_back(&self.server);
        let id = self.add("/watch/1").await;
        let some = |j: &JobView| j.downloaded > SOME_OF_PARTS;
        wait_for(&self.core, id, "some of it", some).await;
        id
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join("downloads").join(name)
    }

    fn files(&self) -> Vec<String> {
        files_in(&self.dir.join("downloads"))
    }

    fn read(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.path(name)).unwrap()
    }

    /// A download of the server's file that has some of it.
    async fn half_way(&self) -> JobId {
        hold_back(&self.server);
        let id = self.add("/file.bin").await;
        wait_for(&self.core, id, "some of it", |j| j.downloaded > 0).await;
        id
    }

    async fn add(&self, path: &str) -> JobId {
        let link = self.server.url_for(path);
        self.core.add(AddRequest::new(link)).await.unwrap()
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "completion", is(JobState::Completed)).await
    }

    async fn pauses(&self, id: JobId) -> JobView {
        self.core.pause(id).await.unwrap();
        wait_for(&self.core, id, "pause", is(JobState::Paused)).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_whose_link_has_no_name_gets_the_ending_of_its_type() {
    let base = serve_pages(vec![
        Page::new("/1001", "image/png", b"\x89PNG\r\n\x1a\n...".as_slice()),
        Page::new("/", "application/pdf", "%PDF-1.7 ..."),
        Page::new("/2002", "application/octet-stream", "anything"),
    ])
    .await;
    let dir = temp_dir("names-of-types");
    let core = Core::spawn(config(&dir)).await.unwrap();
    for (path, name) in [
        ("/1001", "1001.png"),
        ("/", "download.pdf"),
        ("/2002", "2002"),
    ] {
        let request = AddRequest::new(format!("{base}{path}"));
        let id = core.add(request).await.unwrap();
        let job = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(job.name, name, "{path}");
    }
    let files = files_in(&dir.join("downloads"));
    assert_eq!(files, ["1001.png", "2002", "download.pdf"]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_gives_a_name_with_one_ending() {
    let (s, site) = Setup::with_parts("names-dots").await;
    let whole = vec![mp4("one", 360, s.server.url_for("/v.mp4"))];
    let parts = vec![
        h264("v", 1080, s.server.url_for("/v.mp4")),
        aac("a", s.server.url_for("/a.m4a")),
    ];
    for (title, formats, name) in [
        ("One file.", whole.clone(), "One file.mp4"),
        ("Two parts...", parts.clone(), "Two parts.mp4"),
        ("One.MP4", whole.clone(), "One.mp4"),
        ("Two.mp4", parts.clone(), "Two.mp4"),
        // Nothing is left of the title: the site, and what it calls it.
        ("...", whole, "testsite 1.mp4"),
        (" . ", parts, "testsite 1 (1).mp4"),
    ] {
        site.set(move |url| page(url, title, formats.clone()));
        let id = s.add("/watch/1").await;
        assert_eq!(s.completes(id).await.name, name, "{title}");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_with_named_characters_is_read_as_a_browser_reads_it() {
    let clip = r#"<video src="/clip.mp4"></video>"#;
    let titled = |title: &str| format!("<title>{title}</title>{clip}");
    let base = serve_pages(vec![
        Page::new(
            "/named",
            "text/html",
            titled("M&uuml;nchen &ndash; it&rsquo;s here&hellip;"),
        ),
        Page::new("/numbered", "text/html", titled("Day 1 &#150; Day 2")),
        Page::new("/clip.mp4", "video/mp4", "video"),
    ])
    .await;
    let dir = temp_dir("names-characters");
    let core = Core::spawn(config(&dir)).await.unwrap();
    for (path, title) in [
        ("/named", "München – it’s here…"),
        ("/numbered", "Day 1 – Day 2"),
    ] {
        let request = AddRequest::new(format!("{base}{path}"));
        let id = core.add(request).await.unwrap();
        let job = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(job.name, format!("{title}.mp4"));
        assert_eq!(job.details.title.as_deref(), Some(title));
        assert!(job.dest.unwrap().is_file());
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_apps_that_want_one_name_get_two() {
    let server = serve(ServerConfig::new(KIB)).await;
    let links = ["/a/clip.bin", "/b/clip.bin"];
    // Of one length, so that nothing but the bytes tells them apart.
    let bodies = [
        server.add_body(links[0], body_salted(600 * KIB, 1), "\"a\""),
        server.add_body(links[1], body_salted(600 * KIB, 2), "\"b\""),
    ];
    assert!(bodies[0] != bodies[1]);
    let dir = temp_dir("names-two-apps");
    let mut cores = Vec::new();
    for name in ["one", "two"] {
        let mut cfg = config(&dir);
        cfg.database = Some(dir.join(format!("{name}.sqlite3")));
        cores.push(Core::spawn(cfg).await.unwrap());
    }
    for round in 0..50 {
        let folder = dir.join(format!("downloads-{round}"));
        let get = async |which: usize| {
            let mut request = AddRequest::new(server.url_for(links[which]));
            request.dir = Some(folder.clone());
            let core = &cores[which];
            let id = core.add(request).await.unwrap();
            wait_for(core, id, "completion", is(JobState::Completed)).await
        };
        let (one, two) = tokio::join!(get(0), get(1));
        for (job, body) in [(&one, &bodies[0]), (&two, &bodies[1])] {
            let dest = job.dest.as_ref().unwrap();
            assert!(std::fs::read(dest).unwrap() == **body, "{round}: {dest:?}");
            assert_eq!(dest.file_name().unwrap().to_str(), Some(&*job.name));
        }
        assert_eq!(files_in(&folder), ["clip (1).bin", "clip.bin"], "{round}");
    }
    for core in cores {
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_apps_that_make_a_file_of_parts_get_two_names() {
    let server = serve(ServerConfig::new(KIB)).await;
    server.add_body("/v.mp4", fixture("h264.mp4"), "\"v\"");
    server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
    server.add_file("/one.mp4", 100 * KIB, "\"one\"");
    let pair = [
        h264("v", 1080, server.url_for("/v.mp4")),
        aac("a", server.url_for("/a.m4a")),
    ];
    let whole = mp4("one", 360, server.url_for("/one.mp4"));
    // Two pairs, and a pair with a file that is there in one piece.
    for (round, second) in [pair.to_vec(), vec![whole]]
        .iter()
        .cycle()
        .take(10)
        .enumerate()
    {
        let dir = temp_dir(&format!("names-parts-{round}"));
        let mut cores = Vec::new();
        for formats in [pair.to_vec(), second.clone()] {
            let site = Site::new(move |url| page(url, "Sunset", formats.clone()));
            let mut cfg = config(&dir);
            cfg.database = Some(dir.join(format!("{}.sqlite3", cores.len())));
            cfg.extractors = site.registry();
            cores.push(Core::spawn(cfg).await.unwrap());
        }
        let link = format!("{}/watch/1", server.base);
        let get = async |core: &CoreHandle| {
            let id = core.add(AddRequest::new(&link)).await.unwrap();
            wait_for(core, id, "completion", is(JobState::Completed)).await
        };
        let (one, two) = tokio::join!(get(&cores[0]), get(&cores[1]));
        let bytes = |job: &JobView| std::fs::read(job.dest.as_ref().unwrap()).unwrap();
        assert_eq!(movie(&bytes(&one)), joined());
        if second.len() == 2 {
            assert_eq!(movie(&bytes(&two)), joined());
        } else {
            assert_eq!(bytes(&two).len(), 100 * KIB);
        }
        let files = files_in(&dir.join("downloads"));
        assert_eq!(files, ["Sunset (1).mp4", "Sunset.mp4"], "{round}");
        for core in cores {
            core.shutdown().await.unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_moves_on_can_be_one_another_job_waits_for() {
    let s = Setup::new("names-race").await;
    let other = s.server.add_file("/b/file.bin", LONG, "\"b\"");
    let first = s.half_way().await;
    let second = s.add("/b/file.bin").await;
    let waiting = wait_for(&s.core, second, "some of it", |j| j.downloaded > 0).await;
    assert_eq!(waiting.name, "file (1).bin");

    // The first ends as `file (1).bin`, which is the second's to be.
    std::fs::write(s.path("file.bin"), "mine").unwrap();
    s.pauses(second).await;
    let_through(&s.server);
    let done = s.completes(first).await;
    assert_eq!(done.name, "file (1).bin");
    s.core.resume(second).await.unwrap();
    let moved = s.completes(second).await;

    assert_eq!(s.read("file.bin"), b"mine");
    assert_eq!(s.read(&done.name), *s.server.body);
    assert_eq!(moved.dest, Some(s.path(&moved.name)));
    assert_ne!(moved.name, done.name);
    assert_eq!(s.read(&moved.name), *other);

    // Each takes its own file along and no other.
    s.core.remove(first, true).await.unwrap();
    assert_eq!(s.files().len(), 2);
    assert_eq!(s.read(&moved.name), *other);
    s.core.remove(second, true).await.unwrap();
    assert_eq!(s.files(), ["file.bin"]);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_complete_job_leaves_the_partial_file_of_another_alone() {
    let s = Setup::new("names-complete").await;
    let id = s.add("/file.bin").await;
    s.completes(id).await;
    // The user has moved the file, and another app downloads one like it.
    std::fs::remove_file(s.path("file.bin")).unwrap();
    std::fs::write(s.path("file.bin.amdpart"), "theirs").unwrap();
    s.core.remove(id, true).await.unwrap();
    assert_eq!(s.read("file.bin.amdpart"), b"theirs");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_was_given_back_can_be_gone() {
    let mut s = Setup::new("names-given-back").await;
    s.server.state.ranges.store(false, Ordering::SeqCst);
    s.server.state.chunk_delay_ms.store(5, Ordering::SeqCst);
    let id = s.add("/file.bin").await;
    wait_until("the partial file", || {
        std::fs::metadata(s.path("file.bin.amdpart")).is_ok_and(|m| m.len() > 0)
    })
    .await;
    // Without ranges nothing can be kept, so neither is the name.
    assert_eq!(s.pauses(id).await.downloaded, 0);
    assert_eq!(s.files(), [""; 0]);

    std::fs::write(s.path("file.bin.amdpart"), "theirs").unwrap();
    s.core.shutdown().await.unwrap();
    s.server.state.chunk_delay_ms.store(0, Ordering::SeqCst);
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "file (1).bin");
    assert_eq!(s.read(&done.name), *s.server.body);
    assert_eq!(s.read("file.bin.amdpart"), b"theirs");
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_that_took_the_place_of_the_jobs_is_not_its_own() {
    let s = Setup::new("names-swapped").await;
    let swapped = async || {
        let id = s.half_way().await;
        assert!(s.pauses(id).await.downloaded > 0);
        let_through(&s.server);
        // The user deletes it, and another app downloads something else.
        std::fs::remove_file(s.path("file.bin.amdpart")).unwrap();
        std::fs::write(s.path("file.bin.amdpart"), "theirs").unwrap();
        id
    };
    let id = swapped().await;
    s.core.remove(id, true).await.unwrap();
    assert_eq!(s.read("file.bin.amdpart"), b"theirs");
    std::fs::remove_file(s.path("file.bin.amdpart")).unwrap();

    let id = swapped().await;
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "file (1).bin");
    assert!(s.read(&done.name) == *s.server.body);
    assert_eq!(s.read("file.bin.amdpart"), b"theirs");
    s.core.shutdown().await.unwrap();
}

/// The file is the job's own, and not what was saved about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_is_written_anew_stays_the_jobs_after_a_crash() {
    let s = Setup::new("names-anew").await;
    let id = s.half_way().await;
    assert!(s.pauses(id).await.downloaded > 0);
    // From now on the server knows no ranges.
    let_through(&s.server);
    s.server.state.ranges.store(false, Ordering::SeqCst);
    s.server.state.chunk_delay_ms.store(20, Ordering::SeqCst);
    s.core.resume(id).await.unwrap();
    let part = s.path("file.bin.amdpart");
    let size = || std::fs::metadata(&part).map_or(0, |m| m.len());
    wait_until("the old data is gone", || size() < LONG as u64).await;
    wait_until("new data", || size() > 0).await;
    wait_for(&s.core, id, "a save", |j| j.downloaded == 0).await;

    // What is on disk at this moment is what a crash leaves.
    let after = temp_dir("names-anew-after");
    copy(&s.dir, &after);
    // The same file, for a crash makes no copy of it.
    let kept = after.join("downloads/file.bin.amdpart");
    std::fs::remove_file(&kept).unwrap();
    std::fs::hard_link(&part, &kept).unwrap();
    s.core.shutdown().await.unwrap();
    std::fs::remove_dir_all(s.dir.join("downloads")).unwrap();
    std::fs::rename(after.join("downloads"), s.dir.join("downloads")).unwrap();
    s.server.state.chunk_delay_ms.store(0, Ordering::SeqCst);
    let mut cfg = s.cfg.clone();
    cfg.database = Some(after.join("amd.sqlite3"));
    let core = Core::spawn(cfg).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.name, "file.bin");
    assert!(s.read("file.bin") == *s.server.body);
    assert_eq!(s.files(), ["file.bin"]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_replaced_only_when_asked_and_only_by_a_complete_one() {
    let s = Setup::new("names-replace").await;
    let (dest, body) = (s.path("a.bin"), s.server.body.clone());
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    let old = || std::fs::write(&dest, "old").unwrap();
    let request = |name: Option<&str>, replace| {
        let mut request = AddRequest::new(s.server.url());
        request.filename = name.map(str::to_owned);
        request.replace = replace;
        request
    };
    old();
    let numbered = s.core.add(request(Some("a.bin"), false)).await.unwrap();
    assert_eq!(s.completes(numbered).await.name, "a (1).bin");
    assert_eq!(s.read("a.bin"), b"old");

    hold_back(&s.server);
    let id = s.core.add(request(Some("a.bin"), true)).await.unwrap();
    let running = wait_for(&s.core, id, "some of it", |j| j.downloaded > 0).await;
    assert_eq!(running.dest.as_ref(), Some(&dest));
    assert_eq!(s.read("a.bin"), b"old");
    // Also after a pause.
    s.pauses(id).await;
    let_through(&s.server);
    s.core.resume(id).await.unwrap();
    assert_eq!(s.completes(id).await.name, "a.bin");
    assert!(s.read("a.bin") == *body);

    // A name nobody has given, or not like this, is not given up.
    std::fs::write(s.path("file.bin"), "old").unwrap();
    std::fs::write(s.path("b_c.bin"), "old").unwrap();
    for (name, kept) in [(None, "file.bin"), (Some("b/c.bin"), "b_c.bin")] {
        let id = s.core.add(request(name, true)).await.unwrap();
        assert_ne!(s.completes(id).await.name, kept);
        assert_eq!(s.read(kept), b"old");
    }
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_made_of_parts_replaces_too_but_no_other_than_the_named() {
    let server = serve(ServerConfig::new(KIB)).await;
    server.add_body("/v.mp4", fixture("h264.mp4"), "\"v\"");
    server.add_body("/a.m4a", fixture("aac.m4a"), "\"a\"");
    let pair = vec![
        h264("v", 1080, server.url_for("/v.mp4")),
        aac("a", server.url_for("/a.m4a")),
    ];
    let site = Site::new(move |url| page(url, "Sunset", pair.clone()));
    let dir = temp_dir("names-replace-parts");
    let mut cfg = config(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let downloads = dir.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    // The result could turn out to need this extension. As long as it does
    // not, the file is in nobody's way.
    std::fs::write(downloads.join("Sunset.mkv"), "mine").unwrap();
    std::fs::write(downloads.join("Sunset.mp4"), "old").unwrap();
    let get = async || {
        let mut request = AddRequest::new(format!("{}/watch/1", server.base));
        request.filename = Some("Sunset.mp4".into());
        request.replace = true;
        let id = core.add(request).await.unwrap();
        wait_for(&core, id, "completion", is(JobState::Completed)).await
    };
    assert_eq!(get().await.name, "Sunset.mp4");
    let made = std::fs::read(downloads.join("Sunset.mp4")).unwrap();
    assert_eq!(movie(&made), joined());
    assert_eq!(files_in(&downloads), ["Sunset.mkv", "Sunset.mp4"]);
    assert_eq!(
        std::fs::read(downloads.join("Sunset.mkv")).unwrap(),
        b"mine"
    );
    core.shutdown().await.unwrap();
}

/// Where a job is caught.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    /// The server has not answered the first request.
    Look,
    /// The name is reserved, and no data has come.
    Start,
    /// The same with a server that knows no ranges.
    StartUnranged,
    /// Some data has come, which can't be kept without ranges.
    Data,
}

impl At {
    /// A core with a job that stays at this point. One that is `to_fail` does
    /// so soon after its server changed, and after the gate was opened.
    async fn catch(self, name: &str, to_fail: bool) -> (Setup, JobId, Option<Gate>) {
        let mut s = Setup::new(name).await;
        if to_fail {
            s.repeats_at_once().await;
        }
        let gate = match self {
            Self::Look => None,
            // Every answer ends after its headers, for some 15 s.
            Self::Start if !to_fail => None,
            Self::Start | Self::StartUnranged => Some(s.server.hold("/file.bin", 0)),
            // More than the engine gathers before it writes.
            Self::Data => Some(s.server.hold("/file.bin", 300 * KIB as u64)),
        };
        let state = &s.server.state;
        state.ranges.store(self == Self::Start, Ordering::SeqCst);
        match self {
            Self::Look => state.header_delay_ms.store(60_000, Ordering::SeqCst),
            _ if gate.is_none() => state.drops_left.store(usize::MAX, Ordering::SeqCst),
            _ => {}
        }
        let id = s.add("/file.bin").await;
        let size = || std::fs::metadata(s.path("file.bin.amdpart")).map(|m| m.len());
        match self {
            Self::Look => wait_until("a request", || requests(&s.server) > 0).await,
            Self::Data => wait_until("some data", || size().is_ok_and(|len| len > 0)).await,
            _ => wait_until("the name", || size().is_ok()).await,
        }
        (s, id, gate)
    }
}

fn requests(server: &Server) -> usize {
    server.state.requests.load(Ordering::SeqCst)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_stops_with_nothing_leaves_no_file() {
    for at in [At::Look, At::Start, At::StartUnranged, At::Data] {
        for end in ["remove", "pause", "failure", "shutdown"] {
            let what = format!("{at:?}-{end}");
            let name = format!("names-left-{what}");
            let (mut s, id, gate) = at.catch(&name, end == "failure").await;
            match end {
                "remove" => {
                    s.core.remove(id, false).await.unwrap();
                    wait_until(&what, || s.files().is_empty()).await;
                }
                "pause" => assert_eq!(s.pauses(id).await.downloaded, 0, "{what}"),
                "failure" => {
                    *s.server.state.valid_path.lock().unwrap() = "/gone".into();
                    s.server.cut_connections();
                    if let Some(gate) = gate {
                        gate.open();
                    }
                    if at == At::Look {
                        // One that never gets past the first look.
                        s.core.remove(id, false).await.unwrap();
                        let id = s.add("/file.bin").await;
                        wait_for_failure(&s.core, id).await;
                    } else {
                        let (failed, _) = wait_for_failure(&s.core, id).await;
                        assert_eq!(failed.downloaded, 0, "{what}");
                    }
                }
                _ => {}
            }
            if end != "shutdown" {
                assert_eq!(s.files(), [""; 0], "{what}");
            }
            s.core.shutdown().await.unwrap();
            assert_eq!(s.files(), [""; 0], "{what}");
            // Nor does a job that waits bring one back.
            s.cfg.resume_on_start = false;
            s.core = Core::spawn(s.cfg.clone()).await.unwrap();
            s.core.shutdown().await.unwrap();
            assert_eq!(s.files(), [""; 0], "{what}, started again");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_of_a_file_made_of_parts_is_reserved_while_it_runs() {
    let (mut s, _site) = Setup::with_parts("names-of-parts").await;
    let id = s.half_way_of_parts().await;
    let some = SOME_OF_PARTS;
    let (work, name) = (format!(".amd-{id}"), "Sunset.mp4.amdpart".to_owned());
    assert_eq!(s.files(), [work.clone(), name.clone()]);
    assert_eq!(s.read(&name), b"");
    // The name is given back, and what was downloaded is kept.
    assert!(s.pauses(id).await.downloaded > some);
    assert_eq!(s.files(), [work.as_str()]);

    s.core.resume(id).await.unwrap();
    wait_until("the name once more", || s.files().contains(&name)).await;
    s.core.shutdown().await.unwrap();
    assert_eq!(s.files(), [work.as_str()]);

    // Another app has the name when it goes on.
    std::fs::write(s.path(&name), "theirs").unwrap();
    let_through(&s.server);
    s.core = Core::spawn(s.cfg.clone()).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(done.name, "Sunset (1).mp4");
    assert_eq!(movie(&s.read(&done.name)), joined());
    assert_eq!(s.files(), ["Sunset (1).mp4", name.as_str()]);
    assert_eq!(s.read(&name), b"theirs");
    s.core.shutdown().await.unwrap();
}

/// The partial file of a download made of parts only keeps the name, so one
/// with something in it is never its own, however the download ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_file_with_data_is_not_that_of_a_download_made_of_parts() {
    ends_beside_a_file_of_another("names-parts-swapped", false).await;
}

/// The same after the folder was deleted, with what was downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn nor_is_one_in_a_folder_that_was_made_anew() {
    ends_beside_a_file_of_another("names-parts-no-folder", true).await;
}

async fn ends_beside_a_file_of_another(dir: &str, without_folder: bool) {
    let name = "Sunset.mp4.amdpart";
    for end in ["remove", "pause", "failure", "shutdown"] {
        let what = format!("{end}, folder deleted: {without_folder}");
        let (mut s, site) = Setup::with_parts(dir).await;
        let id = s.half_way_of_parts().await;
        if without_folder {
            // In one step, because the download goes on writing.
            let deleted = s.dir.join("deleted");
            std::fs::rename(s.dir.join("downloads"), &deleted).unwrap();
            std::fs::remove_dir_all(deleted).unwrap();
            std::fs::create_dir(s.dir.join("downloads")).unwrap();
        } else {
            std::fs::remove_file(s.path(name)).unwrap();
        }
        std::fs::write(s.path(name), "theirs").unwrap();
        match end {
            "remove" => drop(s.core.remove(id, true).await.unwrap()),
            // It may see before that its files are gone, and fail.
            "pause" if without_folder => {
                let paused = s.core.pause(id).await;
                let has_ended = |j: &JobView| match j.state {
                    JobState::Failed { .. } => true,
                    _ => paused.is_ok() && j.state == JobState::Paused,
                };
                wait_for(&s.core, id, "pause or failure", has_ended).await;
            }
            "pause" => drop(s.pauses(id).await),
            "failure" => {
                site.set(|_| Err(ExtractError::NotFound));
                s.server.expire("/v.mp4");
                s.server.cut_connections();
                wait_for_failure(&s.core, id).await;
            }
            _ => {}
        }
        // By then a removal is through as well.
        s.core.shutdown().await.unwrap();
        assert_eq!(s.read(name), b"theirs", "{what}");
        if end == "remove" {
            assert_eq!(s.files(), [name], "{what}");
            continue;
        }

        let_through(&s.server);
        s.serve_parts(&site);
        s.cfg.resume_on_start = false;
        s.core = Core::spawn(s.cfg.clone()).await.unwrap();
        s.core.resume(id).await.unwrap();
        let has_ended =
            |j: &JobView| matches!(j.state, JobState::Completed | JobState::Failed { .. });
        let done = wait_for(&s.core, id, "end", has_ended).await;
        // One that had saved how far it was does not start over without its
        // folder. Whether it had is a matter of when the folder went.
        if without_folder && done.state != JobState::Completed {
            let problem = done.details.facts.disk;
            assert_eq!(problem, Some(DiskProblem::Away), "{what}: {done:?}");
            assert_eq!(s.files(), [name], "{what}");
            assert_eq!(s.read(name), b"theirs", "{what}");
            s.core.shutdown().await.unwrap();
            continue;
        }
        assert_eq!(done.state, JobState::Completed, "{what}");
        assert_eq!(done.name, "Sunset (1).mp4", "{what}");
        assert_eq!(movie(&s.read(&done.name)), joined(), "{what}");
        assert_eq!(s.files(), ["Sunset (1).mp4", name], "{what}");
        assert_eq!(s.read(name), b"theirs", "{what}");
        s.core.shutdown().await.unwrap();
    }
}
