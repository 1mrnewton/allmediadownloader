//! A link is looked at before there is a place for its download.
//!
//! The pages are real ones on a server that counts, and holds each of them
//! until the test lets it go.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::Path, sync::Arc};

use allmedia_core::{
    AddRequest, Ask, Choice, CookiesFrom, Core, CoreConfig, CoreEvent, CoreHandle, FailureKind,
    JobId, JobState, JobView, QueueId,
};
use allmedia_extract::ExtractError;
use allmedia_testkit::{Gate, Server, ServerConfig, serve};
use support::{av::*, clock::Fed, torrents::Torrent, *};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::broadcast::Receiver,
    time::timeout,
};

/// The size of every video.
const SIZE: usize = 100 * KIB;

/// A server with pages that have a video each, and a core with one place,
/// which another download takes for as long as the test wants.
struct Setup {
    server: Server,
    config: CoreConfig,
    core: CoreHandle,
    first: JobId,
    /// Ends that one.
    gate: Gate,
    dir: TestDir,
}

impl Setup {
    async fn new(name: &str) -> Self {
        Self::with(name, |_| ()).await
    }

    async fn with(name: &str, change: impl FnOnce(&mut CoreConfig)) -> Self {
        let server = serve(ServerConfig::new(300 * KIB)).await;
        let gate = server.hold(server.url().path(), 0);
        let dir = temp_dir(name);
        let config = Self::config(&dir, change);
        let core = Core::spawn(config.clone()).await.unwrap();
        let first = core.add(AddRequest::new(server.url())).await.unwrap();
        wait_for(&core, first, "its place", is(JobState::Downloading)).await;
        Self {
            server,
            config,
            core,
            first,
            gate,
            dir,
        }
    }

    fn config(dir: &Path, change: impl FnOnce(&mut CoreConfig)) -> CoreConfig {
        let mut config = config(dir);
        config.database = Some(dir.join("amd.sqlite3"));
        config.connections = Some(1);
        config.max_active = Some(1);
        change(&mut config);
        config
    }

    /// Page `name` of the server, with the video `/name.mp4`.
    fn page(&self, name: &str) -> String {
        self.server.add_file(&format!("/{name}.mp4"), SIZE, "\"v\"");
        self.page_with(name, &format!("/{name}.mp4"));
        self.server
            .set_header(&path(name), "Content-Type", "text/html");
        self.server.url_for(&path(name)).into()
    }

    /// From now on the page has this video.
    fn page_with(&self, name: &str, video: &str) {
        let html = format!(r#"<title>Film {name}</title><video src="{video}"></video>"#);
        self.server.add_body(&path(name), html.into(), "\"p\"");
    }

    /// Adds page `name`, which is read at once or as soon as others were.
    async fn add(&self, name: &str) -> JobId {
        self.core
            .add(AddRequest::new(self.page(name)))
            .await
            .unwrap()
    }

    /// Adds it with a page that the server holds.
    async fn add_held(&self, name: &str) -> (JobId, Gate) {
        let gate = self.server.hold(&path(name), 0);
        (self.add(name).await, gate)
    }

    /// Adds page `name` and waits until it was read.
    async fn read(&self, name: &str) -> JobId {
        let id = self.add(name).await;
        self.was_read(id).await;
        id
    }

    /// Waits until a job has been read and waits for its place.
    async fn was_read(&self, id: JobId) -> JobView {
        let was_read = |j: &JobView| j.state == JobState::Queued && j.total.is_some();
        wait_for(&self.core, id, "the page", was_read).await
    }

    /// How often page `name` was asked for.
    fn looks(&self, name: &str) -> usize {
        self.server.state.requests_to(&path(name)).len()
    }

    async fn state(&self, id: JobId) -> JobState {
        job(&self.core, id).await.state
    }

    async fn completes(&self, id: JobId) -> JobView {
        wait_for(&self.core, id, "the end", is(JobState::Completed)).await
    }

    /// The other download ends, and there is a place.
    async fn make_room(&self) {
        self.gate.open();
        self.completes(self.first).await;
    }

    async fn restart(&mut self) {
        self.core.shutdown().await.unwrap();
        self.core = Core::spawn(self.config.clone()).await.unwrap();
    }
}

fn path(name: &str) -> String {
    format!("/page/{name}")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_choice_is_offered_while_all_places_are_taken() {
    let s = Setup::new("reading-choice").await;
    let request = AddRequest {
        ask: Ask::Always,
        ..AddRequest::new(s.page("a"))
    };
    let id = s.core.add(request).await.unwrap();
    let asks = wait_for(&s.core, id, "the question", |j| j.details.awaiting_choice).await;
    assert_eq!(asks.state, JobState::Paused);
    assert_eq!(asks.details.title.as_deref(), Some("Film a"));
    assert_eq!(s.state(s.first).await, JobState::Downloading);

    // Who has chosen waits for a place, and there the page is read again.
    let choice = Choice::Selector("b".into());
    s.core.choose(id, choice).await.unwrap();
    assert_eq!(s.state(id).await, JobState::Queued);
    assert_eq!(s.looks("a"), 1);
    s.make_room().await;
    s.completes(id).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_waits_with_what_was_read_and_begins_with_that() {
    let s = Setup::new("reading-waits").await;
    let id = s.add("a").await;
    let waits = s.was_read(id).await;
    assert_eq!(waits.details.title.as_deref(), Some("Film a"));
    assert_eq!(waits.name, "Film a.mp4");
    assert_eq!(waits.total, Some(SIZE as u64));
    assert_eq!(waits.details.queue_position, Some(1));
    assert!(waits.details.format.is_some());
    assert_eq!((waits.dest, waits.downloaded), (None, 0));
    assert!(!s.dir.join("downloads").join("Film a.mp4").exists());
    assert_eq!(s.state(s.first).await, JobState::Downloading);
    assert_eq!(s.looks("a"), 1);

    s.make_room().await;
    let done = s.completes(id).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap().len(), SIZE);
    assert_eq!(s.looks("a"), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_more_than_three_pages_are_read_at_once_and_the_oldest_first() {
    const PAGES: usize = 20;
    let s = Setup::new("reading-three").await;
    // Half of them are in another queue, which has places of its own.
    let other = s.core.add_queue("Other", 1).await.unwrap();
    s.core.stop_queue(other).await.unwrap();
    let names: Vec<String> = (0..PAGES).map(|n| n.to_string()).collect();
    let gates: Vec<Gate> = names
        .iter()
        .map(|name| s.server.hold(&path(name), 0))
        .collect();
    let requests = names.iter().enumerate().map(|(n, name)| AddRequest {
        queue: Some(if n % 2 == 0 { QueueId::MAIN } else { other }),
        ..AddRequest::new(s.page(name))
    });
    let added = s.core.add_many(requests.collect()).await.unwrap();
    let ids: Vec<JobId> = added.jobs.into_iter().map(Result::unwrap).collect();

    let asked = || -> Vec<String> {
        let log = s.server.state.request_log.lock().unwrap();
        let pages = log.iter().filter_map(|r| r.path.strip_prefix("/page/"));
        pages.map(str::to_owned).collect()
    };
    for (n, gate) in gates.iter().enumerate() {
        // `n` of them have been read.
        let begun = PAGES.min(n + 3);
        wait_until("the next page", || asked().len() == begun).await;
        for gate in &gates[n..begun] {
            gate.holds(1).await;
        }
        let jobs = s.core.list().await.unwrap();
        let reading: Vec<JobId> = (jobs.iter())
            .filter(|j| j.state == JobState::Probing)
            .map(|j| j.id)
            .collect();
        assert_eq!(reading, ids[n..begun]);
        assert_eq!(asked().len(), begun, "three at once, never more");
        gate.open();
        s.was_read(ids[n]).await;
    }
    // Three are asked for together, in whatever order they get there.
    let mut first = asked();
    assert_eq!(first[3..], names[3..]);
    first[..3].sort();
    assert_eq!(first[..3], names[..3]);
    assert_eq!(s.state(s.first).await, JobState::Downloading);
    s.core.shutdown().await.unwrap();
}

/// A server that takes requests and never answers.
struct Mute(TcpListener);

impl Mute {
    async fn new() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!("http://{}/page", listener.local_addr().unwrap());
        (Self(listener), link)
    }

    /// The next request.
    async fn asked(&self) -> TcpStream {
        let (mut socket, _) = timeout(LONGEST_WAIT, self.0.accept())
            .await
            .expect("nobody asks")
            .unwrap();
        assert!(socket.read(&mut [0; 4096]).await.unwrap() > 0);
        socket
    }

    async fn is_asked_by_nobody(&self) {
        let more = timeout(std::time::Duration::from_millis(50), self.0.accept());
        assert!(more.await.is_err());
    }
}

/// Whoever has asked has gone away.
async fn is_over(mut socket: TcpStream) {
    let end = timeout(LONGEST_WAIT, async {
        while matches!(socket.read(&mut [0; 4096]).await, Ok(n) if n > 0) {}
    });
    end.await.expect("the request still runs");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_goes_on_after_a_pause_a_removal_or_a_shutdown() {
    let mut s = Setup::new("reading-stops").await;
    let (mute, link) = Mute::new().await;
    let id = s.core.add(AddRequest::new(&link)).await.unwrap();
    let request = mute.asked().await;
    assert_eq!(s.state(id).await, JobState::Probing);
    s.core.pause(id).await.unwrap();
    assert_eq!(s.state(id).await, JobState::Paused);
    is_over(request).await;
    // While it is paused nobody reads it.
    s.read("other").await;
    assert_eq!(s.state(id).await, JobState::Paused);

    s.core.resume(id).await.unwrap();
    let request = mute.asked().await;
    assert_eq!(s.state(id).await, JobState::Probing);
    s.core.remove(id, true).await.unwrap();
    is_over(request).await;
    assert_eq!(s.core.list().await.unwrap().len(), 2);

    let id = s.core.add(AddRequest::new(&link)).await.unwrap();
    let request = mute.asked().await;
    s.restart().await;
    is_over(request).await;
    // It was not read to the end, so that begins again.
    let request = mute.asked().await;
    assert_eq!(s.state(id).await, JobState::Probing);
    s.core.shutdown().await.unwrap();
    is_over(request).await;
    mute.is_asked_by_nobody().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn of_a_file_only_its_name_and_size_are_fetched_before_its_turn() {
    /// What a server can send before it notices that nobody listens is much
    /// less.
    const LARGE: usize = 32 * 1024 * KIB;
    let s = Setup::new("reading-file").await;
    let body = s.server.add_file("/large.bin", LARGE, "\"l\"");
    let id = (s.core)
        .add(AddRequest::new(s.server.url_for("/large.bin")))
        .await
        .unwrap();
    let waits = s.was_read(id).await;
    assert_eq!(
        (waits.name.as_str(), waits.total),
        ("large.bin", Some(LARGE as u64))
    );
    let asked = s.server.state.requests_to("/large.bin").len();
    // Others come and go meanwhile.
    for name in ["a", "b"] {
        let other = s.read(name).await;
        s.core.remove(other, true).await.unwrap();
    }
    assert_eq!(s.state(id).await, JobState::Queued);
    assert_eq!(s.server.state.requests_to("/large.bin").len(), asked);
    let sent = s.server.state.bytes_served_on("/large.bin");
    assert!(sent < LARGE as u64 / 2, "{sent}");

    s.make_room().await;
    let done = s.completes(id).await;
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *body);
    s.core.shutdown().await.unwrap();
}

/// How often it was told that everything has finished.
fn ends(events: &mut Receiver<CoreEvent>) -> usize {
    let told = std::iter::from_fn(|| events.try_recv().ok());
    told.filter(|event| matches!(event, CoreEvent::AllFinished(_)))
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn in_a_stopped_queue_a_page_is_read_and_nothing_downloaded() {
    let s = Setup::with("reading-stopped", |config| config.timetable = true).await;
    let queue = s.core.add_queue("Night", 1).await.unwrap();
    s.core.stop_queue(queue).await.unwrap();
    let mut events = s.core.subscribe();
    let gate = s.server.hold(&path("a"), 0);
    let request = AddRequest {
        queue: Some(queue),
        ..AddRequest::new(s.page("a"))
    };
    let id = s.core.add(request).await.unwrap();
    gate.holds(1).await;
    // Once more is no fault, and no reason to go on with it to its end.
    s.core.stop_queue(queue).await.unwrap();

    // The last download ends. Not everything has, for a page is being read.
    s.make_room().await;
    assert_eq!(s.state(id).await, JobState::Probing);
    assert_eq!(ends(&mut events), 0);
    gate.open();
    let waits = s.was_read(id).await;
    assert_eq!(waits.details.title.as_deref(), Some("Film a"));
    s.core.list().await.unwrap();
    assert_eq!(ends(&mut events), 1);
    assert_eq!(s.state(id).await, JobState::Queued);
    assert!(s.server.state.bytes_served_on("/a.mp4") <= 1);

    s.core.start_queue(queue).await.unwrap();
    s.completes(id).await;
    assert_eq!(s.looks("a"), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_leads_nowhere_ends_nothing_in_a_stopped_queue() {
    let s = Setup::with("reading-bad-link", |config| config.timetable = true).await;
    let queue = s.core.add_queue("Night", 1).await.unwrap();
    s.core.stop_queue(queue).await.unwrap();
    let mut events = s.core.subscribe();
    s.make_room().await;
    s.core.list().await.unwrap();
    assert_eq!(ends(&mut events), 1);

    // Nobody has asked for a download since, and the computer may not go to
    // sleep for this.
    let bad = |name: &str, queue| {
        let gate = s.server.hold(&path(name), 0);
        let link = s.page(name);
        s.server.add_body(&path(name), b"no page".to_vec(), "\"n\"");
        let request = AddRequest {
            queue: Some(queue),
            ..AddRequest::new(link)
        };
        (gate, request)
    };
    let (gate, request) = bad("a", queue);
    gate.open();
    let id = s.core.add(request).await.unwrap();
    wait_for_failure(&s.core, id).await;
    s.core.list().await.unwrap();
    assert_eq!(ends(&mut events), 0);

    // It is the end of one in a queue that runs, also if a link is still read
    // in the other by then.
    let (held, request) = bad("b", queue);
    let last = s.core.add(request).await.unwrap();
    held.holds(1).await;
    let (gate, request) = bad("c", QueueId::MAIN);
    gate.open();
    let id = s.core.add(request).await.unwrap();
    wait_for_failure(&s.core, id).await;
    s.core.list().await.unwrap();
    assert_eq!(ends(&mut events), 0);
    held.open();
    wait_for_failure(&s.core, last).await;
    s.core.list().await.unwrap();
    assert_eq!(ends(&mut events), 1);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_read_is_good_for_ten_minutes() {
    let clock = Fed::new(1_800_000_000, |_| 0);
    let s = Setup::with("reading-old", |config| {
        config.clock = Arc::new(clock.clone());
    })
    .await;
    let old = s.read("old").await;
    clock.set(clock.shows() + 1);
    let new = s.read("new").await;
    clock.set(clock.shows() + 10 * 60);
    s.make_room().await;
    s.completes(old).await;
    s.completes(new).await;
    assert_eq!((s.looks("old"), s.looks("new")), (2, 1));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn cookies_that_were_removed_are_not_sent_when_the_download_begins() {
    let s = Setup::new("reading-cookies").await;
    let login = |value: &str| {
        let json = format!(
            r#"[{{"name":"sid","value":"{value}","domain":"127.0.0.1","hostOnly":true,
                 "path":"/","secure":false,"httpOnly":true,"session":true}}]"#
        );
        CookiesFrom::Extension(json.into_bytes())
    };
    let sent = |path: &str, from: usize| -> Vec<Option<String>> {
        let asked = s.server.state.requests_to(path).split_off(from);
        let cookies = asked.iter().map(|r| r.header("cookie").map(str::to_owned));
        cookies.collect()
    };
    let import = async |value| s.core.import_cookies(login(value), "127.0.0.1").await;
    import("old").await.unwrap();
    // A page with its video, and an ordinary file.
    let of_page = s.read("a").await;
    s.server.add_file("/file.zip", SIZE, "\"z\"");
    let file = s.server.url_for("/file.zip");
    let file = s.core.add(AddRequest::new(file)).await.unwrap();
    s.was_read(file).await;
    let paths = ["/page/a", "/a.mp4", "/file.zip"];
    let before = paths.map(|path| {
        let sent = sent(path, 0);
        assert!(!sent.is_empty());
        assert!(sent.iter().all(|c| c.as_deref() == Some("sid=old")));
        sent.len()
    });

    assert_eq!(s.core.remove_cookies("127.0.0.1").await.unwrap(), 1);
    s.core.start_now(of_page).await.unwrap();
    s.completes(of_page).await;
    for (path, before) in paths.iter().zip(before).take(2) {
        let sent = sent(path, before);
        assert!(!sent.is_empty() && sent.iter().all(Option::is_none));
    }
    // Others that were handed over in the meantime go with it instead.
    import("new").await.unwrap();
    s.make_room().await;
    s.completes(file).await;
    let sent = sent("/file.zip", before[2]);
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|c| c.as_deref() == Some("sid=new")));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_read_again_if_its_link_is_refused_by_then() {
    let s = Setup::new("reading-refused").await;
    let id = s.read("a").await;
    let other = s.server.add_file("/fresh.mp4", SIZE, "\"v\"");
    s.page_with("a", "/fresh.mp4");
    s.core.pause(s.first).await.unwrap();
    s.server.expire("/a.mp4");
    let done = s.completes(id).await;
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *other);
    assert_eq!(s.looks("a"), 2);
    s.core.shutdown().await.unwrap();
}

/// A site whose pages offer a video at `/v<sign>` and its sound at `/a<sign>`.
fn offer_pair(server: &Server, site: &Site, sign: &str) {
    let [video, sound] = ["v", "a"].map(|name| format!("/{name}{sign}"));
    server.add_body(&video, fixture("h264.mp4"), "\"v\"");
    server.add_body(&sound, fixture("aac.m4a"), "\"a\"");
    let pair = [
        h264("v", 720, server.url_for(&video)),
        aac("a", server.url_for(&sound)),
    ];
    site.set(move |url| page(url, "Pair", pair.to_vec()));
}

/// A core with a job for a page of `site` that was read and waits.
async fn with_pair(name: &str, site: &Site) -> (Setup, JobId) {
    let s = Setup::with(name, |config| config.extractors = site.registry()).await;
    offer_pair(&s.server, site, "1");
    let link = s.server.url_for("/watch/1");
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let was_read = |j: &JobView| j.state == JobState::Queued && j.details.title.is_some();
    wait_for(&s.core, id, "the page", was_read).await;
    assert_eq!(site.extractions(), 1);
    (s, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_read_again_if_a_link_of_a_pair_is_refused_by_then() {
    // Which of its links have run out.
    for refused in [&["/v1"][..], &["/a1"], &["/v1", "/a1"]] {
        let site = Site::new(|_| Err(ExtractError::LoginRequired));
        let (s, id) = with_pair("reading-refused-pair", &site).await;
        offer_pair(&s.server, &site, "2");
        refused.iter().for_each(|path| s.server.expire(path));
        s.core.pause(s.first).await.unwrap();
        let done = s.completes(id).await;
        let file = std::fs::read(done.dest.unwrap()).unwrap();
        assert_eq!(movie(&file), joined(), "{refused:?}");
        assert_eq!(site.extractions(), 2, "{refused:?}");
        s.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pair_without_fresh_links_fails_for_the_reason_of_its_page() {
    let site = Site::new(|_| Err(ExtractError::LoginRequired));
    let (s, id) = with_pair("reading-no-pair", &site).await;
    site.set(|_| Err(ExtractError::LoginRequired));
    ["/v1", "/a1"].iter().for_each(|path| s.server.expire(path));
    s.core.pause(s.first).await.unwrap();
    expect_failure(&s.core, id, FailureKind::SignInNeeded).await;
    assert_eq!(site.extractions(), 2);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pair_whose_page_is_read_again_can_be_paused() {
    let site = Site::new(|_| Err(ExtractError::LoginRequired));
    let (s, id) = with_pair("reading-pause-pair", &site).await;
    site.go_silent(true);
    s.server.expire("/v1");
    s.core.pause(s.first).await.unwrap();
    wait_until("the second look", || site.extractions() == 2).await;
    s.core.pause(id).await.unwrap();
    wait_for(&s.core, id, "the pause", is(JobState::Paused)).await;

    site.go_silent(false);
    offer_pair(&s.server, &site, "2");
    s.core.resume(id).await.unwrap();
    let done = s.completes(id).await;
    assert_eq!(movie(&std::fs::read(done.dest.unwrap()).unwrap()), joined());
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_job_that_is_still_read_gets_its_place() {
    let s = Setup::new("reading-order").await;
    let (a, page) = s.add_held("a").await;
    let b = s.read("b").await;
    let video = s.server.hold("/a.mp4", 0);
    s.make_room().await;
    assert_eq!(s.state(a).await, JobState::Probing);
    assert_eq!(s.state(b).await, JobState::Queued);
    page.open();
    wait_for(&s.core, a, "its place", is(JobState::Downloading)).await;
    assert_eq!(s.state(b).await, JobState::Queued);
    video.open();
    s.completes(b).await;
    assert_eq!(s.state(a).await, JobState::Completed);

    // One that is not to go on gives the place up.
    let (c, _page) = s.add_held("c").await;
    let d = s.read("d").await;
    s.core.pause(c).await.unwrap();
    s.completes(d).await;
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_started_by_hand_is_read_next_and_needs_no_place() {
    let s = Setup::new("reading-by-hand").await;
    let mut held = Vec::new();
    for name in ["a", "b", "c", "d"] {
        held.push(s.add_held(name).await);
    }
    let last = s.add("e").await;
    for (id, _) in &held[..3] {
        assert_eq!(s.state(*id).await, JobState::Probing);
    }
    s.core.start_now(last).await.unwrap();
    assert_eq!(s.state(last).await, JobState::Queued, "three are read");
    held[0].1.open();
    s.completes(last).await;
    assert_eq!((s.looks("d"), s.looks("e")), (1, 1));

    // One that was read goes on with that, and one that is read just now when
    // it is over.
    s.core.start_now(held[0].0).await.unwrap();
    s.completes(held[0].0).await;
    s.core.start_now(held[1].0).await.unwrap();
    held[1].1.open();
    s.completes(held[1].0).await;
    assert_eq!((s.looks("a"), s.looks("b")), (1, 1));
    assert_eq!(s.state(s.first).await, JobState::Downloading);
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_restart_only_what_was_never_read_is() {
    let mut s = Setup::new("reading-restart").await;
    let read = s.read("read").await;
    // There is nothing to ask about a file, and it was looked at for that.
    s.server.add_file("/file.zip", SIZE, "\"z\"");
    let file = AddRequest {
        ask: Ask::AsSet,
        ..AddRequest::new(s.server.url_for("/file.zip"))
    };
    let file = s.core.add(file).await.unwrap();
    s.was_read(file).await;
    let (new, page) = s.add_held("new").await;
    page.holds(1).await;
    let asked = s.server.state.requests_to("/file.zip").len();

    s.restart().await;
    wait_until("the page", || s.looks("new") == 2).await;
    assert_eq!(s.state(new).await, JobState::Probing);
    page.open();
    s.was_read(new).await;
    let waits = job(&s.core, read).await;
    assert_eq!(waits.state, JobState::Queued);
    assert_eq!(
        (waits.name.as_str(), waits.total),
        ("Film read.mp4", Some(SIZE as u64))
    );
    assert_eq!(s.looks("read"), 1);
    assert_eq!(s.server.state.requests_to("/file.zip").len(), asked);
    // What was found is not saved: the page is read again for the download.
    s.make_room().await;
    for id in [read, file, new] {
        s.completes(id).await;
    }
    assert_eq!((s.looks("read"), s.looks("new")), (2, 2));
    s.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_to_a_torrent_file_is_known_for_one_before_its_turn() {
    let s = Setup::new("reading-torrent").await;
    let torrent = Torrent::single("Sent.bin", SIZE);
    s.server
        .add_body("/a.torrent", torrent.metainfo.to_bytes(), "\"t\"");
    let link = s.server.url_for("/a.torrent");
    let id = s.core.add(AddRequest::new(link)).await.unwrap();
    let is_torrent = |j: &JobView| j.state == JobState::Queued && j.details.torrent.is_some();
    wait_for(&s.core, id, "the torrent", is_torrent).await;
    assert_eq!(s.state(s.first).await, JobState::Downloading);
    s.core.shutdown().await.unwrap();
}
