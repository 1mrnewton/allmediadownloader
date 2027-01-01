//! A download whose link has expired goes on with one that the browser gets on
//! the same page, or that the user pastes. The servers are this test, and
//! nobody opens the pages.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Added, CaughtPage, Core, CoreConfig, CoreError, CoreHandle, FailureKind, FreshLink,
    JobId, JobRange, JobState, JobView,
};
use allmedia_testkit::{Server, ServerConfig, body_salted, serve};
use cutlass_isobmff::{Demux, IsoBmff, SliceSource};
use support::{
    av::{PIECES, fixture, movie, playlist, serve_stream, streamed},
    clock::Fed,
    *,
};

const PAGE: &str = "https://files.example/get/42";
const LEN: usize = 2048 * KIB;
const TAG: &str = "\"a\"";
const HALF_AN_HOUR: i64 = 30 * 60;

struct Bench {
    server: Server,
    core: CoreHandle,
    clock: Fed,
    cfg: CoreConfig,
    dir: TestDir,
}

/// A link that was caught on a page, as the browser hands it over.
fn caught(link: &str, page: &str) -> AddRequest {
    let page = CaughtPage {
        url: page.into(),
        wants_link: true,
        ..CaughtPage::default()
    };
    AddRequest {
        page: Some(page),
        ..AddRequest::new(link)
    }
}

impl Bench {
    async fn new(name: &str) -> Self {
        Self::with(name, |_| {}).await
    }

    async fn with(name: &str, set: impl FnOnce(&mut CoreConfig)) -> Self {
        let dir = temp_dir(&format!("fresh-{name}"));
        let clock = Fed::new(1_000_000, |_| 0);
        let mut cfg = config(&dir);
        cfg.clock = Arc::new(clock.clone());
        cfg.database = Some(dir.join("jobs.db"));
        set(&mut cfg);
        let server = serve(ServerConfig::new(16)).await;
        // After a 403 the engine asks a few times again.
        server.state.expired_status.store(410, Ordering::SeqCst);
        Self {
            server,
            core: Core::spawn(cfg.clone()).await.unwrap(),
            clock,
            cfg,
            dir,
        }
    }

    fn link(&self, path: &str) -> String {
        self.server.url_for(path).into()
    }

    /// A download of `path`, which expires when a quarter of it is there.
    async fn expired(&self, path: &str, page: Option<&str>) -> JobId {
        let len = self.server.state.requests_to(path).len();
        assert_eq!(len, 0, "a link for each");
        let link = self.link(path);
        let request = match page {
            Some(page) => caught(&link, page),
            None => AddRequest::new(link),
        };
        let gate = self.server.hold(path, 300 * KIB as u64);
        let id = self.core.add(request).await.unwrap();
        wait_for(&self.core, id, "progress", |j| {
            j.downloaded >= 512 * KIB as u64
        })
        .await;
        self.server.expire(path);
        gate.open();
        expect_failure(&self.core, id, FailureKind::LinkExpired).await;
        id
    }

    async fn fresh_link(&self, id: JobId) -> Option<FreshLink> {
        job(&self.core, id).await.details.fresh_link
    }

    async fn is_awaited(&self, id: JobId) -> bool {
        self.fresh_link(id).await.is_some_and(|l| l.is_awaited)
    }

    async fn add(&self, path: &str, page: &str) -> Added {
        let request = caught(&self.link(path), page);
        self.core.add_or_go_on(request).await.unwrap()
    }

    async fn completes(&self, id: JobId, content: &[u8]) -> JobView {
        let done = wait_for(&self.core, id, "completion", is(JobState::Completed)).await;
        assert!(std::fs::read(done.dest.as_ref().unwrap()).unwrap() == content);
        done
    }

    /// The pieces that were asked for of `path`. A look at what a link is asks
    /// for its first byte, or for no range and hangs up.
    fn asked_of(&self, path: &str) -> Vec<(u64, u64)> {
        let requests = self.server.state.requests_to(path);
        let ranges = requests.iter().filter_map(|r| r.header("range"));
        let ranges = ranges.filter(|range| *range != "bytes=0-0");
        let bounds = ranges.map(|range| {
            let bounds = range.strip_prefix("bytes=").and_then(|r| r.split_once('-'));
            let (first, last) = bounds.unwrap_or_else(|| panic!("asked for {range}"));
            (first.parse().unwrap(), last.parse().unwrap())
        });
        bounds.collect()
    }
}

fn content(len: usize) -> Vec<u8> {
    // What `Server::add_file` serves, wherever.
    body_salted(len, 101)
}

fn files(dir: &Path) -> Vec<String> {
    support::av::files_in(&dir.join("downloads"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_goes_on_with_the_link_that_its_page_gives() {
    const LEN: u64 = 20 * 1024 * 1024;
    let b = Bench::new("goes-on").await;
    let (old, new) = ("/dl/film.bin?sig=1", "/dl/film.bin?sig=2");
    b.server.add_file(old, LEN as usize, TAG);
    // Four connections with a quarter each: they get three fifths.
    let gate = b.server.hold(old, LEN / 4 * 3 / 5);
    let request = AddRequest {
        headers: vec![("Cookie".into(), "session=old".into())],
        ..caught(&b.link(old), PAGE)
    };
    let id = b.core.add(request).await.unwrap();
    gate.holds(4).await;
    let some = |j: &JobView| j.downloaded >= LEN / 100 * 55;
    wait_for(&b.core, id, "three fifths", some).await;
    b.server.expire(old);
    gate.open();
    expect_failure(&b.core, id, FailureKind::LinkExpired).await;
    let saved = job(&b.core, id).await.details.ranges.unwrap();

    let offered = b.fresh_link(id).await.unwrap();
    assert!(offered.has_page && !offered.is_awaited);
    assert_eq!(b.core.wait_for_fresh_link(id).await.unwrap(), PAGE);
    assert!(b.is_awaited(id).await);

    b.server.add_file(new, LEN as usize, TAG);
    let request = AddRequest {
        headers: vec![("Cookie".into(), "session=new".into())],
        ..caught(&b.link(new), PAGE)
    };
    let added = b.core.add_or_go_on(request).await.unwrap();
    assert_eq!((added.id, added.goes_on), (id, true));
    let done = b.completes(id, &content(LEN as usize)).await;
    assert_eq!(done.downloaded, LEN);
    assert_eq!(b.core.list().await.unwrap().len(), 1);
    assert_eq!(files(&b.dir), ["film.bin"]);
    assert_eq!(b.fresh_link(id).await, None);

    // Only what was missing.
    let asked = b.asked_of(new);
    let had = |(first, last): &(u64, u64)| {
        let had = |saved: &JobRange| saved.start <= *last && *first < saved.end;
        saved.iter().any(had)
    };
    assert!(
        !asked.is_empty() && !asked.iter().any(had),
        "{asked:?} {saved:?}"
    );
    let requests = b.server.state.requests_to(new);
    let of_new = |r: &allmedia_testkit::RequestRecord| r.header("cookie") == Some("session=new");
    assert!(requests.iter().all(of_new));
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_file_from_the_page_is_an_ordinary_download() {
    let b = Bench::new("another").await;
    b.server.add_file("/a.bin?1", LEN, TAG);
    let id = b.expired("/a.bin?1", Some(PAGE)).await;
    b.core.wait_for_fresh_link(id).await.unwrap();
    let before = job(&b.core, id).await;

    // Another size, another ETag, and no ETag with other bytes.
    let other = b.server.add_file("/other.bin", LEN + 1, TAG);
    let tagged = b.server.add_file("/a.bin?2", LEN, "\"b\"");
    let bare = b.server.add_body("/a.bin?3", body_salted(LEN, 7), "");
    for (path, content) in [
        ("/other.bin", other),
        ("/a.bin?2", tagged),
        ("/a.bin?3", bare),
    ] {
        let added = b.add(path, PAGE).await;
        assert!(added.id != id && !added.goes_on, "{path}");
        b.completes(added.id, &content).await;
        let after = job(&b.core, id).await;
        assert_eq!(after.state, before.state, "{path}");
        assert_eq!(after.downloaded, before.downloaded, "{path}");
        assert!(b.is_awaited(id).await, "{path}");
    }

    // Nobody says what it is, but it has the bytes.
    b.server.add_file("/a.bin?4", LEN, "");
    let added = b.add("/a.bin?4", PAGE).await;
    assert_eq!((added.id, added.goes_on), (id, true));
    b.completes(id, &content(LEN)).await;
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_and_the_order_decide_which_job_a_link_is_for() {
    let b = Bench::new("pages").await;
    b.server.add_file("/a.bin?1", LEN, TAG);
    b.server.add_file("/b.bin?1", LEN / 2 * 3, TAG);
    b.server.add_file("/c.bin?1", LEN, TAG);
    let [a, big, last] = [
        b.expired("/a.bin?1", Some(PAGE)).await,
        b.expired("/b.bin?1", Some(PAGE)).await,
        b.expired("/c.bin?1", Some(PAGE)).await,
    ];
    for id in [a, big, last] {
        b.core.wait_for_fresh_link(id).await.unwrap();
    }

    // Not from this page.
    b.server.add_file("/a.bin?2", LEN, TAG);
    for page in [
        "https://other.example/get/42",
        "https://files.example:81/get/42",
    ] {
        assert!(!b.add("/a.bin?2", page).await.goes_on, "{page}");
    }
    let link = b.link("/a.bin?2");
    assert!(
        !b.core
            .add_or_go_on(AddRequest::new(link))
            .await
            .unwrap()
            .goes_on
    );

    // The one whose file it is, from a page whose address has changed.
    b.server.add_file("/b.bin?2", LEN / 2 * 3, TAG);
    let page = format!("{PAGE}?visit=2#top");
    assert_eq!(b.add("/b.bin?2", &page).await.id, big);
    // Both could be: the one that was asked last, then the other.
    b.server.add_file("/d.bin", LEN, TAG);
    let batch = [
        caught(&b.link("/d.bin"), "https://files.example/session/7"),
        caught(&b.link("/a.bin?2"), PAGE),
        caught(&b.link("/d.bin"), PAGE),
    ];
    let batch = b.core.add_many(batch.into()).await.unwrap();
    assert_eq!(batch.go_on, [last, a]);
    let ids: Vec<_> = batch.jobs.into_iter().map(Result::unwrap).collect();
    assert_eq!(ids[..2], [last, a]);
    for id in [a, last, ids[2]] {
        b.completes(id, &content(LEN)).await;
    }
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_waits_until_time_resume_removal_or_a_restart() {
    let mut b = Bench::new("ends").await;
    b.server.add_file("/a.bin?1", LEN, TAG);
    let id = b.expired("/a.bin?1", Some(PAGE)).await;

    b.core.wait_for_fresh_link(id).await.unwrap();
    b.clock.set(b.clock.shows() + HALF_AN_HOUR - 1);
    assert!(b.is_awaited(id).await);
    // Asked again, it waits as long again.
    b.core.wait_for_fresh_link(id).await.unwrap();
    b.clock.set(b.clock.shows() + HALF_AN_HOUR - 1);
    assert!(b.is_awaited(id).await);
    b.clock.set(b.clock.shows() + 1);
    let deadline = tokio::time::Instant::now() + LONGEST_WAIT;
    while b.is_awaited(id).await {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    b.server.add_file("/a.bin?2", LEN, TAG);
    assert!(!b.add("/a.bin?2", PAGE).await.goes_on);

    b.core.wait_for_fresh_link(id).await.unwrap();
    b.core.resume(id).await.unwrap();
    wait_for_failure(&b.core, id).await;
    assert!(!b.is_awaited(id).await);

    b.core.wait_for_fresh_link(id).await.unwrap();
    b.core.shutdown().await.unwrap();
    b.core = Core::spawn(b.cfg.clone()).await.unwrap();
    let offered = b.fresh_link(id).await.unwrap();
    assert!(offered.has_page && !offered.is_awaited);

    b.core.wait_for_fresh_link(id).await.unwrap();
    b.core.remove(id, true).await.unwrap();
    assert!(!b.add("/a.bin?2", PAGE).await.goes_on);
    let gone = b.core.wait_for_fresh_link(id).await;
    assert!(matches!(gone, Err(CoreError::NoSuchJob(_))));
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_link_has_to_lead_to_the_same_file() {
    let b = Bench::new("by-hand").await;
    b.server.add_file("/a.bin?1", LEN, TAG);
    let id = b.expired("/a.bin?1", None).await;
    let before = job(&b.core, id).await;
    assert!(!b.fresh_link(id).await.unwrap().has_page);
    let page = b.core.wait_for_fresh_link(id).await;
    assert!(matches!(page, Err(CoreError::NotAllowed(_))), "{page:?}");

    b.server.add_file("/other.bin", 512 * KIB, TAG);
    b.server.add_file("/a.bin?2", LEN, "\"b\"");
    let refused = async |path: &str| b.core.use_link(id, &b.link(path)).await.unwrap_err();
    let error = refused("/other.bin").await;
    assert_eq!(
        error.to_string(),
        "this link leads to another file: 512.0 KB instead of 2.0 MB"
    );
    let error = refused("/a.bin?2").await;
    assert_eq!(error.to_string(), "this link leads to another file");
    assert!(matches!(refused("/gone").await, CoreError::Failed(_)));
    let nothing = b.core.use_link(id, "no link").await;
    assert!(
        matches!(nothing, Err(CoreError::InvalidUrl(_))),
        "{nothing:?}"
    );
    let video = "https://rr1.googlevideo.com/videoplayback?id=1";
    let video = b.core.use_link(id, video).await;
    assert!(matches!(video, Err(CoreError::NotAllowed(_))), "{video:?}");
    let after = job(&b.core, id).await;
    assert_eq!(
        (after.state, after.downloaded),
        (before.state, before.downloaded)
    );

    b.server.add_file("/mirror/a.bin", LEN, TAG);
    let link = b.link("/mirror/a.bin");
    b.core.use_link(id, &link).await.unwrap();
    b.completes(id, &content(LEN)).await;
    assert!(
        b.asked_of("/mirror/a.bin")
            .iter()
            .all(|(first, _)| *first > 0)
    );
    let done = b.core.use_link(id, &link).await;
    assert!(matches!(done, Err(CoreError::NotAllowed(_))), "{done:?}");
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_goes_on_with_the_same_stream() {
    let b = Bench::new("stream").await;
    let stream = "/hls/index.m3u8?sig=1";
    serve_stream(&b.server, "/hls/", "?sig=1");
    let held = "/hls/seg1.m4s?sig=1";
    let gate = b.server.hold(held, 0);
    let id = b.core.add(caught(&b.link(stream), PAGE)).await.unwrap();
    gate.holds(1).await;
    wait_for(&b.core, id, "progress", |j| j.downloaded > 0).await;
    for name in ["index.m3u8", "init.mp4", "seg0.m4s", "seg1.m4s", "seg2.m4s"] {
        b.server.expire(&format!("/hls/{name}?sig=1"));
    }
    gate.open();
    wait_for_failure(&b.core, id).await;
    b.core.wait_for_fresh_link(id).await.unwrap();

    // The file of a page is no stream.
    b.server.add_file("/a.bin", LEN, TAG);
    assert!(!b.add("/a.bin", PAGE).await.goes_on);
    serve_stream(&b.server, "/hls/", "?sig=2");
    let added = b.add("/hls/index.m3u8?sig=2", PAGE).await;
    assert_eq!((added.id, added.goes_on), (id, true));
    let done = wait_for(&b.core, id, "completion", is(JobState::Completed)).await;
    let bytes = std::fs::read(done.dest.unwrap()).unwrap();
    assert_eq!(movie(&bytes).video, streamed().video);
    b.core.shutdown().await.unwrap();
}

/// A piece of a second video: it is as long as the first one's, and shows
/// something else.
fn of_another(mut piece: Vec<u8>) -> Vec<u8> {
    if let Some(media) = piece.windows(4).position(|four| four == b"mdat") {
        piece[media + 4..].iter_mut().for_each(|byte| *byte ^= 0x55);
    }
    piece
}

/// Everything there is to see and hear in an MP4 file: its samples, by track.
fn samples(file: &[u8]) -> BTreeMap<u32, Vec<Vec<u8>>> {
    let mut source = SliceSource::new(file);
    let mut file = IsoBmff::open(&mut source).unwrap();
    let mut samples = BTreeMap::<_, Vec<_>>::new();
    while let Some(packet) = file.read_packet(&mut source).unwrap() {
        let of_track = samples.entry(packet.track_id).or_default();
        of_track.push(packet.payload.clone());
    }
    samples
}

fn pieces(change: impl Fn(Vec<u8>) -> Vec<u8>) -> Vec<Vec<u8>> {
    let piece = |name| change(fixture(&format!("segments/{name}")));
    PIECES.map(piece).into()
}

/// Another video whose pieces have the names of [`serve_stream`]'s. Its three
/// segments last `seconds` each.
fn serve_another(server: &Server, folder: &str, query: &str, seconds: &str) {
    for (name, piece) in PIECES.iter().zip(pieces(of_another)) {
        server.add_body(&format!("{folder}{name}{query}"), piece, "");
    }
    let list = playlist("", query).replace("#EXTINF:0.4", &format!("#EXTINF:{seconds}"));
    let path = format!("{folder}index.m3u8{query}");
    server.add_body(&path, list.into_bytes(), "");
}

impl Bench {
    /// A download of the stream at `<folder>index.m3u8<query>`, whose links
    /// expire when all but one of its pieces are there.
    async fn expired_stream(&self, folder: &str, query: &str, page: &str) -> JobView {
        serve_stream(&self.server, folder, query);
        let gate = self.server.hold(&format!("{folder}seg1.m4s{query}"), 0);
        let link = self.link(&format!("{folder}index.m3u8{query}"));
        let id = self.core.add(caught(&link, page)).await.unwrap();
        gate.holds(1).await;
        let all = pieces(|piece| piece);
        let there = all.iter().map(Vec::len).sum::<usize>() - all[2].len();
        wait_for(&self.core, id, "all but one", |j| {
            j.downloaded == there as u64
        })
        .await;
        for name in PIECES.iter().chain(&["index.m3u8"]) {
            self.server.expire(&format!("{folder}{name}{query}"));
        }
        gate.open();
        expect_failure(&self.core, id, FailureKind::LinkExpired).await;
        self.core.wait_for_fresh_link(id).await.unwrap();
        job(&self.core, id).await
    }

    /// The job has failed and waits, with everything that it had.
    async fn still_waits(&self, before: &JobView, what: &str) {
        let after = job(&self.core, before.id).await;
        assert_eq!(after.state, before.state, "{what}");
        assert_eq!(after.downloaded, before.downloaded, "{what}");
        assert!(self.is_awaited(before.id).await, "{what}");
    }

    async fn has_exactly(&self, id: JobId, wanted: &[Vec<u8>]) {
        let done = wait_for(&self.core, id, "completion", is(JobState::Completed)).await;
        let file = std::fs::read(done.dest.unwrap()).unwrap();
        assert!(samples(&file) == samples(&wanted.concat()));
    }
}

/// Links to another video whose pieces have the same names: where they are, how
/// long each of its segments is, and the page they come from. The job has
/// [`EPISODE`] from [`WATCH`].
const OTHER_VIDEOS: [(&str, &str, &str, &str); 6] = [
    // The same link but for the query.
    ("/play/", "?id=2", "0.9", "https://tv.example/watch/two"),
    ("/play/", "?id=3", "0.9", WATCH),
    // Equally long.
    ("/ep2/", "", "0.4", "https://tv.example/watch?v=2"),
    ("/ep3/", "", "0.4", WATCH),
    // Both.
    ("/play/", "?id=4", "0.4", "https://tv.example/watch?v=4"),
    ("/play/", "?id=5", "0.4", WATCH),
];
const EPISODE: (&str, &str) = ("/play/", "?id=1");
const WATCH: &str = "https://tv.example/watch?v=1";

#[tokio::test(flavor = "multi_thread")]
async fn another_stream_from_the_browser_is_an_ordinary_download() {
    let b = Bench::new("other-streams").await;
    let before = b.expired_stream(EPISODE.0, EPISODE.1, WATCH).await;
    for (folder, query, seconds, page) in OTHER_VIDEOS {
        let what = format!("{folder}{query} from {page}");
        serve_another(&b.server, folder, query, seconds);
        let added = b.add(&format!("{folder}index.m3u8{query}"), page).await;
        assert!(!added.goes_on, "{what}");
        b.has_exactly(added.id, &pieces(of_another)).await;
        b.still_waits(&before, &what).await;
    }

    // Its own is known by its bytes, wherever it comes from.
    serve_stream(&b.server, "/moved/", "?s=1");
    let elsewhere = "https://tv.example/player";
    let added = b.add("/moved/index.m3u8?s=1", elsewhere).await;
    assert_eq!((added.id, added.goes_on), (before.id, true));
    b.has_exactly(before.id, &pieces(|piece| piece)).await;
    // What it had was asked for once at most, to compare it.
    let asked = |name: &str| b.asked_of(&format!("/moved/{name}?s=1")).len();
    assert_eq!(PIECES.map(asked).iter().max(), Some(&1));
    assert_eq!(asked("init.mp4"), 0);
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_stream_by_hand_is_refused() {
    let b = Bench::new("other-streams-by-hand").await;
    let before = b.expired_stream(EPISODE.0, EPISODE.1, WATCH).await;
    for (folder, query, seconds, _) in OTHER_VIDEOS {
        let what = format!("{folder}{query}, {seconds}");
        serve_another(&b.server, folder, query, seconds);
        let link = b.link(&format!("{folder}index.m3u8{query}"));
        let answer = b.core.use_link(before.id, &link).await;
        let is_another = matches!(answer, Err(CoreError::AnotherFile { .. }));
        assert!(is_another, "{what}: {answer:?}");
        b.still_waits(&before, &what).await;
    }

    serve_stream(&b.server, "/moved/", "");
    let link = b.link("/moved/index.m3u8");
    b.core.use_link(before.id, &link).await.unwrap();
    b.has_exactly(before.id, &pieces(|piece| piece)).await;
    b.core.shutdown().await.unwrap();
}

/// Its first piece was refused already, so nothing is on disk that a link could
/// be compared with.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_with_nothing_on_disk_takes_a_link_from_its_very_page_alone() {
    let b = Bench::new("empty-stream").await;
    serve_stream(&b.server, EPISODE.0, EPISODE.1);
    for name in PIECES {
        b.server
            .expire(&format!("{}{name}{}", EPISODE.0, EPISODE.1));
    }
    let link = b.link(&format!("{}index.m3u8{}", EPISODE.0, EPISODE.1));
    let id = b.core.add(caught(&link, WATCH)).await.unwrap();
    expect_failure(&b.core, id, FailureKind::LinkExpired).await;
    b.core.wait_for_fresh_link(id).await.unwrap();
    for (folder, query, seconds, page) in OTHER_VIDEOS {
        // As long as the job's, or with its path, and from its page: that has
        // to do here.
        if page == WATCH {
            continue;
        }
        serve_another(&b.server, folder, query, seconds);
        let added = b.add(&format!("{folder}index.m3u8{query}"), page).await;
        assert!(!added.goes_on, "{folder}{query} from {page}");
        assert!(b.is_awaited(id).await);
    }
    // Of another length, also from there.
    serve_another(&b.server, "/play/", "?id=3", "0.9");
    assert!(!b.add("/play/index.m3u8?id=3", WATCH).await.goes_on);
    serve_stream(&b.server, "/moved/", "");
    let added = b.add("/moved/index.m3u8", WATCH).await;
    assert_eq!((added.id, added.goes_on), (id, true));
    b.has_exactly(id, &pieces(|piece| piece)).await;
    b.core.shutdown().await.unwrap();
}

/// Serves the DASH stream of the fixtures in `folder`, with each piece as
/// `change` makes it. Returns the names and sizes.
fn serve_film(
    server: &Server,
    folder: &str,
    change: impl Fn(Vec<u8>) -> Vec<u8>,
) -> BTreeMap<String, u64> {
    let mut sizes = BTreeMap::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dash");
    for entry in std::fs::read_dir(fixtures).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let body = std::fs::read(entry.path()).unwrap();
        let size = body.len() as u64;
        server.add_body(&format!("{folder}{name}"), change(body), "");
        sizes.insert(name, size);
    }
    sizes
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tracks_of_another_manifest_are_known_by_their_bytes_too() {
    let b = Bench::new("other-films").await;
    let same = |piece| piece;
    // What the job has to be in the end.
    serve_film(&b.server, "/copy/", same);
    let copy = b.core.add(AddRequest::new(b.link("/copy/film.mpd")));
    let copy = wait_for(
        &b.core,
        copy.await.unwrap(),
        "a copy",
        is(JobState::Completed),
    )
    .await;
    let film = samples(&std::fs::read(copy.dest.unwrap()).unwrap());
    let has_film = async |id| {
        let done = wait_for(&b.core, id, "completion", is(JobState::Completed)).await;
        samples(&std::fs::read(done.dest.unwrap()).unwrap()) == film
    };

    let sizes = serve_film(&b.server, "/1/", same);
    let gate = b.server.hold("/1/0-4.m4s", 0);
    let id = b
        .core
        .add(caught(&b.link("/1/film.mpd"), WATCH))
        .await
        .unwrap();
    gate.holds(1).await;
    // All of the sound, and all but the end of the picture.
    let is_there = |name: &str| {
        let is_best = !name.starts_with("1-") && name != "init-1.m4s";
        is_best && name.ends_with(".m4s") && name != "0-4.m4s"
    };
    let there = sizes.iter().filter(|(name, _)| is_there(name));
    let there = there.map(|(_, size)| size).sum::<u64>();
    wait_for(&b.core, id, "all but one", |j| j.downloaded == there).await;
    for name in sizes.keys() {
        b.server.expire(&format!("/1/{name}"));
    }
    gate.open();
    expect_failure(&b.core, id, FailureKind::LinkExpired).await;
    b.core.wait_for_fresh_link(id).await.unwrap();
    let before = job(&b.core, id).await;

    serve_film(&b.server, "/2/", of_another);
    let by_hand = b.core.use_link(id, &b.link("/2/film.mpd")).await;
    let is_another = matches!(by_hand, Err(CoreError::AnotherFile { .. }));
    assert!(is_another, "{by_hand:?}");
    b.still_waits(&before, "by hand").await;
    let added = b.add("/2/film.mpd", WATCH).await;
    assert!(!added.goes_on);
    assert!(!has_film(added.id).await);
    b.still_waits(&before, "from the browser").await;

    serve_film(&b.server, "/3/", same);
    let added = b.add("/3/film.mpd", WATCH).await;
    assert_eq!((added.id, added.goes_on), (id, true));
    assert!(has_film(id).await);
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_never_worked_is_replaced_by_one_of_the_same_name() {
    let b = Bench::new("never").await;
    let id = b.core.add(caught(&b.link("/a.bin?1"), PAGE)).await.unwrap();
    expect_failure(&b.core, id, FailureKind::Server).await;
    b.core.wait_for_fresh_link(id).await.unwrap();
    b.server.add_file("/other.bin", LEN, TAG);
    assert!(!b.add("/other.bin", PAGE).await.goes_on);
    b.server.add_file("/session/2/a.bin", LEN, TAG);
    // The name alone says too little about a file from another page.
    let elsewhere = "https://files.example/get/43";
    assert!(!b.add("/session/2/a.bin", elsewhere).await.goes_on);
    let added = b.add("/session/2/a.bin", PAGE).await;
    assert_eq!((added.id, added.goes_on), (id, true));
    b.completes(id, &content(LEN)).await;
    b.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_download_can_get_its_link_too_and_stays_paused_if_told_to() {
    let one_at_a_time = |cfg: &mut CoreConfig| cfg.max_active = Some(1);
    let b = Bench::with("paused", one_at_a_time).await;
    b.server.add_file("/a.bin?1", LEN, TAG);
    let id = b.expired("/a.bin?1", Some(PAGE)).await;
    // Tried again, and paused before its turn: the server was not asked.
    b.server.add_file("/other.bin", LEN, TAG);
    let gate = b.server.hold("/other.bin", 0);
    let other = AddRequest::new(b.link("/other.bin"));
    let other = b.core.add(other).await.unwrap();
    wait_for(&b.core, other, "its place", is(JobState::Downloading)).await;
    b.core.resume(id).await.unwrap();
    assert_eq!(b.fresh_link(id).await, None);
    b.core.pause(id).await.unwrap();
    wait_for(&b.core, id, "a pause", is(JobState::Paused)).await;
    b.core.wait_for_fresh_link(id).await.unwrap();
    b.server.add_file("/a.bin?2", LEN, TAG);
    let request = AddRequest {
        paused: true,
        ..caught(&b.link("/a.bin?2"), PAGE)
    };
    let added = b.core.add_or_go_on(request).await.unwrap();
    assert_eq!((added.id, added.goes_on), (id, true));
    wait_for(&b.core, id, "a pause", is(JobState::Paused)).await;
    b.core.resume(id).await.unwrap();
    gate.open();
    b.completes(other, &content(LEN)).await;
    b.completes(id, &content(LEN)).await;
    b.core.shutdown().await.unwrap();
}
