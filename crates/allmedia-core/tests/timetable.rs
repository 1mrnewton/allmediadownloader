//! What happens by itself: downloads at set times, folders by category, and
//! what follows a finished download. All by a clock that the test feeds.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    ops::Range,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use allmedia_core::{
    AddRequest, Ask, AskQuality, Change, Choice, Core, CoreConfig, CoreError, CoreEvent,
    CoreHandle, GoesTo, JobId, JobState, JobView,
    settings::{
        Category, Days, Slot, Time, WhenAllDone, WhenDone, read_sites, read_types, standard,
    },
};
use allmedia_extract::{Url, types::Format};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{
    av::{aac, files_in},
    clock::Fed,
    *,
};
use tokio::sync::broadcast::Receiver;

const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// Clocks were put forward in Berlin on Sunday, 28 March 2027 at 02:00, which
/// is 01:00 UTC, and back on Sunday, 31 October 2027 at 03:00, also 01:00 UTC.
const FORWARD: i64 = 1_806_195_600;
const BACK: i64 = 1_824_944_400;

fn berlin(at: i64) -> i32 {
    if (FORWARD..BACK).contains(&at) {
        7200
    } else {
        3600
    }
}

/// Midnight in Berlin, on the Monday of a week in which nothing is changed.
const MONDAY: i64 = FORWARD - 6 * DAY - 2 * HOUR - 14 * DAY;

fn slot(days: Days, start: &str, stop: &str, limit: Option<u32>) -> Slot {
    Slot {
        days,
        start: Time::parse(start).unwrap(),
        stop: Time::parse(stop).unwrap(),
        limit,
    }
}

/// The core with a timetable by this clock, on whose schedule these are.
fn by(clock: &Fed, dir: &TestDir) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.timetable = true;
    cfg.clock = Arc::new(clock.clone());
    cfg.connections = Some(1);
    cfg
}

async fn change(core: &CoreHandle, changes: impl IntoIterator<Item = Change>) {
    for change in changes {
        core.change_setting(change).await.unwrap();
    }
}

async fn schedule(core: &CoreHandle, slots: Vec<Slot>) {
    change(core, [Change::Times(slots), Change::Scheduled(true)]).await;
}

/// It waits for a time, and for which.
fn waits_until(job: &JobView, at: Option<i64>) -> bool {
    let told = (job.details.scheduled, job.details.starts_at);
    job.state == JobState::Queued && told == (true, at.map(|at| at * 1000))
}

/// Follows a job for the time of `over`, minute by minute. It is to run
/// exactly while one of `open` lasts, and otherwise to wait for the next one,
/// or for `after` them. Next to it is a job that the user has paused, which
/// never runs.
async fn follow(name: &str, slots: Vec<Slot>, over: Range<i64>, open: &[Range<i64>], after: i64) {
    let dir = temp_dir(name);
    let clock = Fed::new(over.start, berlin);
    // A page that never answers, so the job runs until it is stopped.
    let site = Site::new(|_| unreachable!());
    site.go_silent(true);
    let mut cfg = by(&clock, &dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    schedule(&core, slots).await;
    let paused = AddRequest {
        paused: true,
        ..AddRequest::new("https://site.example/watch/paused")
    };
    core.add(paused).await.unwrap();
    let link = AddRequest::new("https://site.example/watch/a");
    core.add(link).await.unwrap();

    for now in over.step_by(60) {
        clock.pass_to(now).await;
        let jobs = core.list().await.unwrap();
        assert_eq!(jobs[0].state, JobState::Paused, "{now}");
        assert!(!jobs[0].details.scheduled);
        let is_open = open.iter().any(|time| time.contains(&now));
        let next = open
            .iter()
            .map(|time| time.start)
            .find(|start| *start > now);
        let is_right = match is_open {
            true => jobs[1].state == JobState::Probing && !jobs[1].details.scheduled,
            false => waits_until(&jobs[1], Some(next.unwrap_or(after))),
        };
        let minute = (now - MONDAY) / MINUTE;
        assert!(is_right, "at {now}, {minute}: {:#?}", jobs[1]);
    }
    // Once for each time, and not again where one row takes over from another.
    wait_until("the last look", || site.extractions() == open.len()).await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_run_exactly_within_the_times_of_a_week() {
    let slots = vec![
        slot(Days::WEEKDAYS, "22:00", "07:00", None),
        // These touch, and nothing is on Sunday.
        slot(Days::of([5]), "10:00", "12:00", Some(5)),
        slot(Days::of([5]), "12:00", "14:30", Some(9)),
    ];
    let mut open: Vec<_> = (0..5)
        .map(|day| MONDAY + day * DAY)
        .map(|day| day + 22 * HOUR..day + 31 * HOUR)
        .collect();
    let saturday = MONDAY + 5 * DAY;
    open.push(saturday + 10 * HOUR..saturday + 14 * HOUR + 30 * MINUTE);
    let next = MONDAY + 7 * DAY + 22 * HOUR;
    let week = MONDAY..MONDAY + 8 * DAY - 3 * HOUR;
    follow("times-week", slots, week, &open, next).await;
}

/// Three rows around the hour that is lost in spring and comes twice in
/// autumn.
fn around_the_change() -> Vec<Slot> {
    vec![
        slot(Days::EVERY, "01:30", "02:10", None),
        slot(Days::EVERY, "02:20", "02:40", None),
        slot(Days::EVERY, "03:10", "04:00", None),
    ]
}

/// Times in hours and minutes after `day`.
fn times(day: i64, list: &[(i64, i64, i64, i64)]) -> Vec<Range<i64>> {
    let at = |hour, minute| day + hour * HOUR + minute * MINUTE;
    let of = |&(h, m, to_h, to_m): &_| at(h, m)..at(to_h, to_m);
    list.iter().map(of).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn when_clocks_are_put_forward_the_lost_hour_has_no_times() {
    // Midnight UTC of the day; 01:00 in Berlin.
    let day = FORWARD - HOUR;
    let mut open = times(day - DAY, &[(0, 30, 1, 10), (1, 20, 1, 40), (2, 10, 3, 0)]);
    // At 02:00 it is 03:00.
    open.extend(times(day, &[(0, 30, 1, 0), (1, 10, 2, 0)]));
    // From now on Berlin is two hours ahead.
    open.extend(times(
        day + DAY,
        &[(-1, 30, 0, 10), (0, 20, 0, 40), (1, 10, 2, 0)],
    ));
    let after = day + 2 * DAY - 30 * MINUTE;
    let over = day - DAY..day + DAY + 6 * HOUR;
    follow("times-spring", around_the_change(), over, &open, after).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn when_clocks_are_put_back_the_hour_that_comes_twice_has_its_times_twice() {
    let day = BACK - HOUR;
    let mut open = times(day - DAY, &[(-1, 30, 0, 10), (0, 20, 0, 40), (1, 10, 2, 0)]);
    open.extend(times(
        day,
        &[
            (-1, 30, 0, 10),
            (0, 20, 0, 40),
            // At 03:00 it is 02:00 again.
            (1, 0, 1, 10),
            (1, 20, 1, 40),
            (2, 10, 3, 0),
        ],
    ));
    open.extend(times(
        day + DAY,
        &[(0, 30, 1, 10), (1, 20, 1, 40), (2, 10, 3, 0)],
    ));
    let after = day + 2 * DAY + 30 * MINUTE;
    let over = day - DAY..day + DAY + 6 * HOUR;
    follow("times-autumn", around_the_change(), over, &open, after).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clock_that_is_set_counts_within_minutes() {
    let dir = temp_dir("times-set");
    let clock = Fed::new(MONDAY + 21 * HOUR, berlin);
    let site = Site::new(|_| unreachable!());
    site.go_silent(true);
    let mut cfg = by(&clock, &dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    schedule(&core, vec![slot(Days::EVERY, "22:00", "23:00", None)]).await;
    let link = AddRequest::new("https://site.example/watch/a");
    let id = core.add(link).await.unwrap();
    let tonight = MONDAY + 22 * HOUR;
    assert!(waits_until(&job(&core, id).await, Some(tonight)));

    clock.pass_to(tonight + 30 * MINUTE).await;
    assert_eq!(job(&core, id).await.state, JobState::Probing);

    // Back to where it is too early, and there it is told when it goes on.
    clock.set(tonight - 90 * MINUTE);
    clock.pass(2 * MINUTE).await;
    assert!(waits_until(&job(&core, id).await, Some(tonight)));
    clock.pass_to(tonight - 1).await;
    assert!(waits_until(&job(&core, id).await, Some(tonight)));
    clock.pass(1).await;
    assert_eq!(job(&core, id).await.state, JobState::Probing);

    // Forward past the end, as when the computer slept.
    clock.set(tonight + 5 * HOUR);
    clock.pass(2 * MINUTE).await;
    assert!(waits_until(&job(&core, id).await, Some(tonight + DAY)));
    // Into the next time.
    clock.set(tonight + DAY + MINUTE);
    clock.pass(2 * MINUTE).await;
    assert_eq!(job(&core, id).await.state, JobState::Probing);
    core.shutdown().await.unwrap();
}

async fn finish(core: &CoreHandle, id: JobId, server: &Server) {
    let done = wait_for(core, id, "the end", is(JobState::Completed)).await;
    let saved = std::fs::read(done.dest.unwrap()).unwrap();
    assert!(saved == **server.body, "another file");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_on_from_where_it_was_at_each_time() {
    let dir = temp_dir("times-progress");
    let server = serve(ServerConfig::new(1400 * KIB)).await;
    let clock = Fed::new(MONDAY, berlin);
    let core = Core::spawn(by(&clock, &dir)).await.unwrap();
    schedule(&core, vec![slot(Days::EVERY, "02:00", "05:00", None)]).await;

    let path = server.url().path().to_owned();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    // Each night the server sends this much of the file and then no more. It
    // doesn't notice that nobody is there any more.
    let gate = server.hold(&path, 300 * KIB as u64);
    let mut had = 0;
    for night in 0..4 {
        let begins = MONDAY + night * DAY + 2 * HOUR;
        let waiting = job(&core, id).await;
        assert!(waits_until(&waiting, Some(begins)), "{waiting:?}");
        assert_eq!(waiting.downloaded, had);

        let asked = server.state.range_log.lock().unwrap().len();
        clock.pass_to(begins).await;
        // It goes on with the byte after the last one it had.
        wait_until("a request", || !ranges_since(&server, asked).is_empty()).await;
        let asked = ranges_since(&server, asked);
        assert_eq!(range_start(&asked[0]) as u64, had, "{asked:?}");
        let has_more = |j: &JobView| j.state == JobState::Downloading && j.downloaded > had;
        wait_for(&core, id, "more of the file", has_more).await;

        clock.pass_to(begins + 3 * HOUR).await;
        let is_paused = |j: &JobView| waits_until(j, Some(begins + DAY));
        let paused = wait_for(&core, id, "the pause", is_paused).await;
        assert!(paused.downloaded > had, "{paused:?}");
        had = paused.downloaded;
    }
    gate.open();
    clock.pass_to(MONDAY + 4 * DAY + 2 * HOUR).await;
    finish(&core, id, &server).await;
    core.shutdown().await.unwrap();
}

/// A core with nothing but one hour a day for downloads, and a time in the
/// morning of which nothing is near.
async fn outside_of_the_times(cfg: CoreConfig) -> CoreHandle {
    let core = Core::spawn(cfg).await.unwrap();
    schedule(&core, vec![slot(Days::EVERY, "20:00", "21:00", None)]).await;
    core
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_started_by_hand_runs_to_its_end_at_any_time() {
    let dir = temp_dir("start-now");
    let server = serve(ServerConfig::new(900 * KIB)).await;
    let other = server.add_file("/other.bin", 900 * KIB, "\"o\"");
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let mut cfg = by(&clock, &dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.max_active = Some(1);
    let core = outside_of_the_times(cfg.clone()).await;
    let gate = server.hold(server.url().path(), 300 * KIB as u64);
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    let link = server.url_for("/other.bin");
    let waiting = core.add(AddRequest::new(link)).await.unwrap();
    let evening = Some(MONDAY + 20 * HOUR);
    assert!(waits_until(&job(&core, id).await, evening));

    core.start_now(id).await.unwrap();
    let begun = |j: &JobView| j.state == JobState::Downloading && j.downloaded > 0;
    let started = wait_for(&core, id, "the start", begun).await;
    assert!(!started.details.scheduled);
    // Only that one, and once more is the same.
    core.start_now(id).await.unwrap();
    assert!(waits_until(&job(&core, waiting).await, evening));
    // The evening begins and ends, and it goes on. It has the only slot.
    clock.pass_to(MONDAY + 20 * HOUR + MINUTE).await;
    assert_eq!(job(&core, id).await.state, JobState::Downloading);
    // Its link is looked at, which takes no slot, and then it waits.
    let other_job = wait_for(&core, waiting, "its turn", is(JobState::Queued)).await;
    assert!(!other_job.details.scheduled);
    clock.pass_to(MONDAY + 23 * HOUR).await;
    assert_eq!(job(&core, id).await.state, JobState::Downloading);

    // A restart is no reason to stop it either.
    core.shutdown().await.unwrap();
    let core = Core::spawn(cfg).await.unwrap();
    wait_for(&core, id, "going on", is(JobState::Downloading)).await;
    gate.open();
    finish(&core, id, &server).await;
    let tomorrow = MONDAY + DAY + 20 * HOUR;
    assert!(waits_until(&job(&core, waiting).await, Some(tomorrow)));

    // The schedule is switched off, and what waited starts.
    change(&core, [Change::Scheduled(false)]).await;
    let done = wait_for(&core, waiting, "the end", is(JobState::Completed)).await;
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *other);
    assert!(core.start_now(waiting).await.is_err(), "it is complete");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_user_paused_starts_only_when_the_user_says_so() {
    let dir = temp_dir("start-paused");
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let site = Site::new(|_| unreachable!());
    site.go_silent(true);
    let mut cfg = by(&clock, &dir);
    cfg.extractors = site.registry();
    cfg.max_active = Some(1);
    let core = outside_of_the_times(cfg).await;
    let mut ids = Vec::new();
    for name in ["a", "b"] {
        let link = format!("https://site.example/watch/{name}");
        ids.push(core.add(AddRequest::new(link)).await.unwrap());
    }
    let state = async |id| job(&core, id).await.state;

    // Paused while it waits, and while it runs.
    core.pause(ids[0]).await.unwrap();
    clock.pass_to(MONDAY + 20 * HOUR + 30 * MINUTE).await;
    assert_eq!(state(ids[0]).await, JobState::Paused);
    assert_eq!(state(ids[1]).await, JobState::Probing);
    core.pause(ids[1]).await.unwrap();
    clock.pass(3 * DAY).await;
    for id in &ids {
        assert_eq!(state(*id).await, JobState::Paused);
        assert!(!job(&core, *id).await.details.scheduled);
    }
    change(&core, [Change::Scheduled(false)]).await;
    assert_eq!(state(ids[0]).await, JobState::Paused);
    change(&core, [Change::Scheduled(true)]).await;

    // Resumed after the time, it waits for the next one.
    clock.pass_to(MONDAY + 4 * DAY + 9 * HOUR).await;
    core.resume(ids[0]).await.unwrap();
    let evening = Some(MONDAY + 4 * DAY + 20 * HOUR);
    assert!(waits_until(&job(&core, ids[0]).await, evening));
    // Started by hand it doesn't, and both run, though that is one too many.
    core.start_now(ids[1]).await.unwrap();
    core.start_now(ids[0]).await.unwrap();
    assert_eq!(state(ids[0]).await, JobState::Probing);
    assert_eq!(state(ids[1]).await, JobState::Probing);
    // A pause ends that: when it is resumed it goes by the times.
    core.pause(ids[1]).await.unwrap();
    core.resume(ids[1]).await.unwrap();
    assert!(waits_until(&job(&core, ids[1]).await, evening));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_is_started_by_hand_runs_to_its_end_a_few_at_a_time() {
    const ITEMS: usize = 5;
    const AT_ONCE: usize = 2;
    let running = |jobs: &[JobView]| jobs.iter().filter(|j| j.state.is_active()).count();
    // With and without a choice of its items. The first item is a list too.
    for (name, chooses) in [("start-list", false), ("start-chosen-list", true)] {
        let dir = temp_dir(name);
        let server = serve(ServerConfig::new(300 * KIB)).await;
        let mut gates = Vec::new();
        let mut links = Vec::new();
        for i in 0..ITEMS {
            let path = format!("/{i}.bin");
            server.add_file(&path, 300 * KIB, "\"f\"");
            gates.push(server.hold(&path, 100 * KIB as u64));
            links.push(server.url_for(&path));
        }
        let site = Site::new(move |url| {
            let inner = Url::parse("https://site.example/watch/inner").unwrap();
            let (inside, rest) = links.split_at(2);
            let entries = match url.path().ends_with("inner") {
                true => inside.iter().map(link).collect(),
                false => std::iter::once(&inner).chain(rest).map(link).collect(),
            };
            list(url, Some("All"), entries)
        });
        let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
        let mut cfg = by(&clock, &dir);
        cfg.extractors = site.registry();
        cfg.max_active = Some(AT_ONCE);
        cfg.database = Some(dir.join("amd.sqlite3"));
        let core = outside_of_the_times(cfg.clone()).await;
        let request = AddRequest {
            ask: if chooses { Ask::Always } else { Ask::Never },
            // Until it is started by hand nothing is to happen.
            paused: true,
            ..AddRequest::new("https://site.example/watch/all")
        };
        let id = core.add(request).await.unwrap();
        core.start_now(id).await.unwrap();
        if chooses {
            wait_for(&core, id, "the question", |j| j.details.awaiting_choice).await;
            let choice = Choice::Items {
                items: (0..ITEMS - 1).collect(),
                selector: None,
            };
            core.choose(id, choice).await.unwrap();
        }
        let is_begun = |jobs: &[JobView]| {
            let begun = |j: &&JobView| j.state == JobState::Downloading && j.downloaded > 0;
            jobs.len() == ITEMS && jobs.iter().filter(begun).count() == AT_ONCE
        };
        let jobs = wait_for_list(&core, "the first items", is_begun).await;
        assert_eq!(running(&jobs), AT_ONCE, "{jobs:#?}");
        // The others wait for a slot, and not for the evening.
        assert!(jobs.iter().all(|j| !j.details.scheduled), "{jobs:#?}");

        // The evening begins and ends, and the app is started again.
        clock.pass_to(MONDAY + 23 * HOUR).await;
        assert!(is_begun(&core.list().await.unwrap()));
        core.shutdown().await.unwrap();
        let core = Core::spawn(cfg).await.unwrap();
        wait_for_list(&core, "going on", is_begun).await;

        // One that is paused goes by the times again.
        let last = jobs[ITEMS - 1].id;
        core.pause(last).await.unwrap();
        core.resume(last).await.unwrap();
        let tomorrow = Some(MONDAY + DAY + 20 * HOUR);
        assert!(waits_until(&job(&core, last).await, tomorrow));
        for gate in gates {
            gate.open();
        }
        let is_over = |jobs: &[JobView]| {
            assert!(running(jobs) <= AT_ONCE, "{jobs:#?}");
            let done = jobs.iter().filter(|j| j.state == JobState::Completed);
            done.count() == ITEMS - 1
        };
        let jobs = wait_for_list(&core, "all but that one", is_over).await;
        assert!(waits_until(&jobs[ITEMS - 1], tomorrow));
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_without_a_time_starts_nothing() {
    let dir = temp_dir("times-none");
    let clock = Fed::new(MONDAY, berlin);
    let core = Core::spawn(by(&clock, &dir)).await.unwrap();
    schedule(&core, vec![]).await;
    let link = AddRequest::new("http://127.0.0.1:9/a.bin");
    let id = core.add(link).await.unwrap();
    clock.pass(DAY).await;
    assert!(waits_until(&job(&core, id).await, None));
    // The first time that is set is told without a question for the list.
    let mut events = core.subscribe();
    let slots = vec![slot(Days::EVERY, "20:00", "21:00", None)];
    change(&core, [Change::Times(slots)]).await;
    loop {
        if let CoreEvent::Changed(job) = events.recv().await.unwrap() {
            assert!(waits_until(&job, Some(MONDAY + DAY + 20 * HOUR)));
            break;
        }
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_asked_at_any_time_and_nothing_is_saved_before_its_time() {
    let dir = temp_dir("times-asked");
    let server = serve(ServerConfig::new(100 * KIB)).await;
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let mut cfg = by(&clock, &dir);
    cfg.extractors = site.registry();
    let core = outside_of_the_times(cfg).await;
    let add = |ask, name: &str| AddRequest {
        ask,
        ..AddRequest::new(format!("https://site.example/watch/{name}"))
    };
    let evening = Some(MONDAY + 20 * HOUR);

    let asked = core.add(add(Ask::Always, "a")).await.unwrap();
    wait_for(&core, asked, "the question", |j| j.details.awaiting_choice).await;
    let choice = Choice::Selector("b".into());
    core.choose(asked, choice).await.unwrap();
    assert!(waits_until(&job(&core, asked).await, evening));

    // One that would be asked about if it were a list. It is none, so
    // nothing is left to ask, and it waits with what was found out.
    change(&core, [Change::AskQuality(AskQuality::Playlists)]).await;
    let single = core.add(add(Ask::AsSet, "b")).await.unwrap();
    let read = wait_for(&core, single, "the page to be read", |j| {
        waits_until(j, evening)
    })
    .await;
    assert_eq!(read.details.title.as_deref(), Some("Clip"));
    assert_eq!(read.name, "Clip.mp4");
    assert_eq!(read.details.category.as_deref(), Some("Video"));
    // Nobody is asked about this one, so its page is left for later.
    let plain = core.add(add(Ask::Never, "c")).await.unwrap();
    assert!(waits_until(&job(&core, plain).await, evening));
    clock.pass(HOUR).await;
    assert_eq!(site.extractions(), 2);
    // The server was asked how long the file is, which takes a byte of it.
    assert_eq!(server.state.bytes_served_on(server.url().path()), 1);
    assert!(!dir.join("downloads").exists());

    clock.pass_to(MONDAY + 20 * HOUR).await;
    for id in [asked, single, plain] {
        wait_for(&core, id, "the end", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

// Two looks at pages can hold a thread each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_is_to_be_asked_about_more_is_asked_before_the_time_too() {
    let dir = temp_dir("times-asked-more");
    let server = serve(ServerConfig::new(100 * KIB)).await;
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let file = server.url();
    // One page takes until the test lets go of this.
    let (held, holds) = std::sync::mpsc::channel::<()>();
    let holds = Mutex::new(holds);
    let site = Site::new(move |url| {
        if url.path().ends_with("/slow") {
            let _ = holds.lock().unwrap().recv();
        }
        page(url, "Clip", vec![mp4("720", 720, file.clone())])
    });
    let mut cfg = by(&clock, &dir);
    cfg.extractors = site.registry();
    let core = outside_of_the_times(cfg).await;
    change(&core, [Change::AskQuality(AskQuality::Playlists)]).await;
    let add = async |name: &str| {
        let request = AddRequest {
            ask: Ask::AsSet,
            ..AddRequest::new(format!("https://site.example/watch/{name}"))
        };
        core.add(request).await.unwrap()
    };
    let evening = Some(MONDAY + 20 * HOUR);
    let looked_at = add("a").await;
    let is_back = |j: &JobView| waits_until(j, evening);
    wait_for(&core, looked_at, "the page to be read", is_back).await;
    // Less to ask is no reason to look again.
    for less in [AskQuality::Never, AskQuality::Playlists] {
        change(&core, [Change::AskQuality(less)]).await;
        assert!(waits_until(&job(&core, looked_at).await, evening));
    }
    assert_eq!(site.extractions(), 1);

    // The page of this one is being read when the user wants to be asked.
    let looking = add("slow").await;
    wait_until("the look at it", || site.extractions() == 2).await;
    change(&core, [Change::AskQuality(AskQuality::Always)]).await;
    drop(held);
    for id in [looked_at, looking] {
        let asks = |j: &JobView| j.details.awaiting_choice;
        wait_for(&core, id, "the question", asks).await;
        let choice = Choice::Selector("b".into());
        core.choose(id, choice).await.unwrap();
        assert!(waits_until(&job(&core, id).await, evening));
    }
    clock.pass_to(MONDAY + 20 * HOUR).await;
    for id in [looked_at, looking] {
        wait_for(&core, id, "the end", is(JobState::Completed)).await;
    }
    core.shutdown().await.unwrap();
}

// ---- categories ---------------------------------------------------------------

fn category(name: &str, types: &str, sites: &str, folder: Option<PathBuf>) -> Category {
    Category {
        name: name.into(),
        types: read_types(types).unwrap(),
        sites: read_sites(sites).unwrap(),
        folder,
        ..Category::default()
    }
}

/// The core with a clock that nobody looks at.
fn at_any_time(dir: &TestDir) -> CoreConfig {
    by(&Fed::new(MONDAY, berlin), dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_goes_to_the_folder_of_its_category() {
    let dir = temp_dir("categories");
    let server = serve(ServerConfig {
        content_disposition: Some("attachment; filename=\"song.mp3\"".into()),
        ..ServerConfig::new(20 * KIB)
    })
    .await;
    for path in ["/clip.mp4", "/thing.xyz", "/bücher/list.pdf", "/v"] {
        server.add_file(path, 20 * KIB, "\"f\"");
    }
    // A page at any host, whose file is on the server.
    let file = server.url_for("/v");
    let site = Site::new(move |url| {
        let ext = if url.path().ends_with("sound") {
            "m4a"
        } else {
            "mp4"
        };
        let format = Format {
            ext: ext.into(),
            ..mp4("a", 720, file.clone())
        };
        page(url, "Clip 1.5", vec![format])
    });
    let mut cfg = at_any_time(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let apart = dir.join("apart").join("books");
    let mut categories = vec![category("Books", "", "bücher.example", Some(apart.clone()))];
    categories.extend(standard());
    change(&core, [Change::Categories(categories)]).await;

    let downloads = dir.join("downloads");
    let own = dir.join("chosen");
    let page = |rest: &str| format!("https://{rest}");
    let at = |path: &str| server.url_for(path).to_string();
    for (what, link, folder, expected, category, name) in [
        (
            "by name",
            at("/clip.mp4"),
            None,
            downloads.join("Video"),
            Some("Video"),
            "clip.mp4",
        ),
        (
            "by none",
            at("/thing.xyz"),
            None,
            downloads.clone(),
            None,
            "thing.xyz",
        ),
        (
            // Only the server says that it is a song.
            "by the name after the probe",
            server.url().to_string(),
            None,
            downloads.join("Audio"),
            Some("Audio"),
            "song.mp3",
        ),
        (
            "by the media's format",
            page("site.example/watch/clip"),
            None,
            downloads.join("Video"),
            Some("Video"),
            "Clip 1.5.mp4",
        ),
        (
            "by another format",
            page("site.example/watch/sound"),
            None,
            downloads.join("Audio"),
            Some("Audio"),
            "Clip 1.5.m4a",
        ),
        (
            "by its site as it is typed",
            page("www.Bücher.example/watch/a"),
            None,
            apart.clone(),
            Some("Books"),
            "Clip 1.5.mp4",
        ),
        (
            "by its site as it is asked for",
            page("xn--bcher-kva.example/watch/b"),
            None,
            apart.clone(),
            Some("Books"),
            "Clip 1.5 (1).mp4",
        ),
        (
            "with a folder",
            at("/clip.mp4"),
            Some(own.clone()),
            own.clone(),
            Some("Video"),
            "clip.mp4",
        ),
        (
            "with a folder, by its site",
            page("bücher.example/watch/c"),
            Some(own.clone()),
            own.clone(),
            Some("Books"),
            "Clip 1.5.mp4",
        ),
        (
            // Chosen is chosen, also when it is the one for all.
            "with the download folder",
            at("/clip.mp4"),
            Some(downloads.clone()),
            downloads.clone(),
            Some("Video"),
            "clip.mp4",
        ),
    ] {
        let request = AddRequest {
            dir: folder,
            ..AddRequest::new(link)
        };
        let id = core.add(request).await.unwrap();
        let done = wait_for(&core, id, what, is(JobState::Completed)).await;
        assert_eq!(done.dest, Some(expected.join(name)), "{what}");
        assert!(done.dest.unwrap().is_file(), "{what}");
        assert_eq!(done.details.folder, Some(expected), "{what}");
        assert_eq!(done.details.category.as_deref(), category, "{what}");
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_for_the_run_counts_for_the_categories_too() {
    let dir = temp_dir("categories-given");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let names = [
        "list.pdf",
        "clip.mp4",
        "thing.xyz",
        "later.pdf",
        "later.mp4",
    ];
    for name in names {
        server.add_file(&format!("/{name}"), 20 * KIB, "\"f\"");
    }
    let mut cfg = at_any_time(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let apart = dir.join("apart").join("books");
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut categories = vec![category("My/books", "pdf", "", Some(apart.clone()))];
    categories.extend(standard());
    change(&core, [Change::Categories(categories.clone())]).await;
    // These are there from before, and have not begun.
    let add = async |core: &CoreHandle, name: &str, folder: Option<PathBuf>| {
        let request = AddRequest {
            paused: true,
            dir: folder,
            ..AddRequest::new(server.url_for(&format!("/{name}")))
        };
        core.add(request).await.unwrap()
    };
    let is_to_go = async |core: &CoreHandle, id| job(core, id).await.details.folder.unwrap();
    let [downloads, chosen, given] = ["downloads", "chosen", "given"].map(|name| dir.join(name));
    let mut old = Vec::new();
    for (name, folder, own, of_run) in [
        ("list.pdf", None, apart.clone(), given.join("My_books")),
        (
            "clip.mp4",
            None,
            downloads.join("Video"),
            given.join("Video"),
        ),
        ("thing.xyz", None, downloads.clone(), given.clone()),
        ("later.pdf", None, apart.clone(), given.join("My_books")),
        (
            "later.mp4",
            None,
            downloads.join("Video"),
            given.join("Video"),
        ),
        // The user has said where this one goes.
        ("clip.mp4", Some(chosen.clone()), chosen.clone(), chosen),
    ] {
        let id = add(&core, name, folder).await;
        assert_eq!(is_to_go(&core, id).await, own, "{name}");
        old.push((id, name, own, of_run));
    }
    core.shutdown().await.unwrap();

    // For one run there is another folder.
    let of_run = CoreConfig {
        save_to: Some(given.clone()),
        ..cfg.clone()
    };
    let core = Core::spawn(of_run).await.unwrap();
    for (id, name, _, of_run) in &old {
        assert_eq!(is_to_go(&core, *id).await, *of_run, "{name}");
    }
    let begins = |name: &str| !name.starts_with("later");
    for (id, name, _, of_run) in old.iter().filter(|(_, name, ..)| begins(name)) {
        core.resume(*id).await.unwrap();
        let done = wait_for(&core, *id, name, is(JobState::Completed)).await;
        assert_eq!(done.dest, Some(of_run.join(name)));
    }
    let new = add(&core, "clip.mp4", None).await;
    core.resume(new).await.unwrap();
    let done = wait_for(&core, new, "a new one", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(given.join("Video").join("clip (1).mp4")));
    // Also after a change of the rules, and with nothing changed in them.
    categories[0].name = "Papers".into();
    change(&core, [Change::Categories(categories.clone())]).await;
    let (later, later_video) = (old[3].0, old[4].0);
    assert_eq!(is_to_go(&core, later).await, given.join("Papers"));
    assert_eq!(is_to_go(&core, later_video).await, given.join("Video"));
    let saved = core.settings().await.unwrap();
    assert_eq!(saved.categories[0].folder, Some(apart.clone()));
    core.shutdown().await.unwrap();
    assert!(!dir.join("apart").exists() && !downloads.exists());

    // Without it the user's own folders count again.
    let core = Core::spawn(cfg).await.unwrap();
    for (id, name, own, _) in old.iter().filter(|(_, name, ..)| !begins(name)) {
        assert_eq!(is_to_go(&core, *id).await, *own, "{name}");
        core.resume(*id).await.unwrap();
        let done = wait_for(&core, *id, name, is(JobState::Completed)).await;
        assert_eq!(done.dest, Some(own.join(name)));
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_for_the_run_is_for_what_was_stopped_before_its_first_byte() {
    let dir = temp_dir("categories-given-stopped");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    server.add_file("/clip.mp4", 20 * KIB, "\"f\"");
    let gate = server.hold("/clip.mp4", 0);
    let mut cfg = at_any_time(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let own = dir.join("downloads").join("Video");
    // The name that both want is taken there.
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("clip.mp4"), "mine").unwrap();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut ids = Vec::new();
    for name in ["clip (1).mp4", "clip (2).mp4"] {
        let id = core.add(AddRequest::new(server.url_for("/clip.mp4")));
        let id = id.await.unwrap();
        wait_for(&core, id, "the start", is(JobState::Downloading)).await;
        core.pause(id).await.unwrap();
        let stopped = wait_for(&core, id, "the pause", is(JobState::Paused)).await;
        assert_eq!((stopped.downloaded, &*stopped.name), (0, name));
        ids.push(id);
    }
    core.shutdown().await.unwrap();

    let given = dir.join("given").join("Video");
    let of_run = CoreConfig {
        save_to: Some(dir.join("given")),
        ..cfg.clone()
    };
    let core = Core::spawn(of_run).await.unwrap();
    gate.open();
    for id in &ids {
        let shown = job(&core, *id).await;
        assert_eq!(shown.details.folder.as_ref(), Some(&given));
        assert!(!shown.details.keeps_folder);
    }
    core.resume(ids[0]).await.unwrap();
    let done = wait_for(&core, ids[0], "the end", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(given.join("clip.mp4")));
    core.shutdown().await.unwrap();
    assert_eq!(files_in(&own), ["clip.mp4"]);

    // The other one has its own place again.
    let core = Core::spawn(cfg).await.unwrap();
    core.resume(ids[1]).await.unwrap();
    let done = wait_for(&core, ids[1], "the end", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(own.join("clip (2).mp4")));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_name_found_before_its_time_says_where_a_job_belongs() {
    let dir = temp_dir("categories-early");
    let server = serve(ServerConfig {
        content_disposition: Some("attachment; filename=\"song.mp3\"".into()),
        ..ServerConfig::new(20 * KIB)
    })
    .await;
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let core = outside_of_the_times(by(&clock, &dir)).await;
    change(&core, [Change::AskQuality(AskQuality::Playlists)]).await;
    let add = async |name: Option<&str>| {
        let request = AddRequest {
            ask: Ask::AsSet,
            filename: name.map(str::to_owned),
            ..AddRequest::new(server.url())
        };
        core.add(request).await.unwrap()
    };
    let audio = dir.join("downloads").join("Audio");
    let evening = Some(MONDAY + 20 * HOUR);
    // The link says nothing, and only the server that it is a song.
    let song = add(None).await;
    let found = wait_for(&core, song, "the look at the link", |j| {
        waits_until(j, evening) && j.name == "song.mp3"
    })
    .await;
    assert_eq!(found.details.category.as_deref(), Some("Audio"));
    assert_eq!(found.details.folder.as_ref(), Some(&audio));
    assert_eq!(found.dest, None);
    assert!(!dir.join("downloads").exists());
    // New rules go by that name too.
    let rules = |name: &str| [Change::Categories(vec![category(name, "mp3", "", None)])];
    change(&core, rules("Music")).await;
    let sorted = job(&core, song).await.details;
    assert_eq!(sorted.category.as_deref(), Some("Music"));
    change(&core, [Change::Categories(standard())]).await;

    // The user's own name counts for more.
    let own = add(Some("mine.zip")).await;
    let own_job = wait_for(&core, own, "the other look", |j| waits_until(j, evening)).await;
    assert_eq!(own_job.name, "mine.zip");
    assert_ne!(own_job.details.category.as_deref(), Some("Audio"));

    clock.pass_to(MONDAY + 20 * HOUR).await;
    let done = wait_for(&core, song, "the end", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(audio.join("song.mp3")));
    wait_for(&core, own, "the other end", is(JobState::Completed)).await;
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn new_rules_are_for_downloads_without_a_file() {
    let dir = temp_dir("categories-changed");
    let server = serve(ServerConfig::new(900 * KIB)).await;
    for path in [
        "/done.mp4",
        "/begun.mp4",
        "/next.mp4",
        "/chosen.mp4",
        "/moved.mp4",
    ] {
        server.add_file(path, 900 * KIB, "\"f\"");
    }
    let mut cfg = at_any_time(&dir);
    cfg.max_active = Some(1);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let downloads = dir.join("downloads");
    let video = downloads.join("Video");
    let add = async |name: &str, folder: Option<&PathBuf>| {
        let request = AddRequest {
            dir: folder.cloned(),
            ..AddRequest::new(server.url_for(name))
        };
        core.add(request).await.unwrap()
    };
    let done = add("/done.mp4", None).await;
    wait_for(&core, done, "the end", is(JobState::Completed)).await;
    let gate = server.hold("/begun.mp4", 300 * KIB as u64);
    let begun = add("/begun.mp4", None).await;
    wait_for(&core, begun, "bytes", |j| j.downloaded > 0).await;
    let next = add("/next.mp4", None).await;
    let chosen = add("/chosen.mp4", Some(&video)).await;
    // Before it begins, the user can put one where it is or somewhere else.
    let moved = add("/moved.mp4", None).await;
    core.set_folder(moved, video.clone()).await.unwrap();
    let folder = async |id| job(&core, id).await.details.folder.unwrap();
    assert_eq!(folder(next).await, video);

    let films = dir.join("Films");
    let rules = vec![category("Films", "mp4", "", Some(films.clone()))];
    let mut events = core.subscribe();
    change(&core, [Change::Categories(rules)]).await;
    for (id, expected) in [
        (done, &video),
        (begun, &video),
        (next, &films),
        (chosen, &video),
        (moved, &video),
    ] {
        assert_eq!(folder(id).await, *expected);
        // Each is shown in its new category all the same, and that is told.
        loop {
            if let CoreEvent::Changed(job) = events.recv().await.unwrap()
                && job.id == id
                && job.details.category.as_deref() == Some("Films")
            {
                assert_eq!(job.details.folder.as_ref(), Some(expected));
                break;
            }
        }
    }

    // That survives a restart, with rules that have changed since they were
    // added.
    core.shutdown().await.unwrap();
    let core = Core::spawn(cfg).await.unwrap();
    gate.open();
    for (id, place) in [
        (done, video.join("done.mp4")),
        (begun, video.join("begun.mp4")),
        (next, films.join("next.mp4")),
        (chosen, video.join("chosen.mp4")),
        (moved, video.join("moved.mp4")),
    ] {
        let end = wait_for(&core, id, "the end", is(JobState::Completed)).await;
        assert_eq!(end.dest.as_ref(), Some(&place));
        assert!(place.is_file());
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_items_of_a_list_go_to_the_folders_of_their_categories() {
    let dir = temp_dir("categories-list");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let [clip, song] = ["/clip.mp4", "/song.mp3"].map(|path| {
        server.add_file(path, 20 * KIB, "\"f\"");
        server.url_for(path)
    });
    let site = Site::new(move |url| list(url, Some("All"), vec![link(&clip), link(&song)]));
    let mut cfg = at_any_time(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let request = AddRequest::new("https://site.example/watch/all");
    core.add(request).await.unwrap();
    let done = wait_for_list(&core, "both items", |jobs| {
        jobs.len() == 2 && jobs.iter().all(|j| j.state == JobState::Completed)
    })
    .await;
    let downloads = dir.join("downloads");
    for (job, place) in done.iter().zip(["Video/clip.mp4", "Audio/song.mp3"]) {
        assert_eq!(job.dest, Some(downloads.join(place)));
    }
    core.shutdown().await.unwrap();
}

/// Adds a link of the site for a choice, and waits until that is due.
async fn to_choose(core: &CoreHandle, link: impl Into<String>, dir: Option<PathBuf>) -> JobId {
    let request = AddRequest {
        ask: Ask::Always,
        dir,
        ..AddRequest::new(link)
    };
    let id = core.add(request).await.unwrap();
    let asks = |job: &JobView| job.details.awaiting_choice;
    wait_for(core, id, "the question", asks).await;
    id
}

fn selected(text: &str) -> Choice {
    Choice::Selector(text.into())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_a_choice_is_known_before_it_is_made() {
    let dir = temp_dir("goes-to");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    for path in ["/v.mp4", "/a.m4a"] {
        server.add_file(path, 20 * KIB, "\"f\"");
    }
    let [video, sound] = ["/v.mp4", "/a.m4a"].map(|path| server.url_for(path));
    let site = Site::new(move |url| {
        let formats = vec![
            mp4("video", 720, video.clone()),
            aac("sound", sound.clone()),
        ];
        page(url, "Clip", formats)
    });
    let mut cfg = at_any_time(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let [downloads, own] = ["downloads", "chosen"].map(|name| dir.join(name));
    let of = |folder: PathBuf| GoesTo::Folder(folder);
    let page = "https://site.example/watch/clip.html";
    let mut answers = Vec::new();
    for (choice, folder) in [
        (selected("b"), "Video"),
        (selected("ba"), "Audio"),
        (Choice::Formats(vec!["sound".into()]), "Audio"),
        (Choice::Formats(vec!["video".into()]), "Video"),
    ] {
        let id = to_choose(&core, page, None).await;
        let folder = downloads.join(folder);
        let goes_to = core.goes_to(vec![(id, choice.clone())]).await.unwrap();
        assert_eq!(goes_to, of(folder.clone()), "{choice:?}");
        answers.push((id, choice, folder));
    }
    let [(one, video, _), (other, sound, _), ..] = &answers[..] else {
        panic!();
    };
    let (one, other) = (*one, *other);

    // Several in one answer.
    let both = vec![(one, video.clone()), (other, video.clone())];
    let goes_to = core.goes_to(both).await.unwrap();
    assert_eq!(goes_to, of(downloads.join("Video")));
    let each = vec![(one, video.clone()), (other, sound.clone())];
    let goes_to = core.goes_to(each).await.unwrap();
    assert_eq!(goes_to, GoesTo::Sorted(downloads.clone()));

    // One that the user has given a folder keeps it, and goes with others
    // only if theirs is the same.
    let chosen = to_choose(&core, page, Some(own.clone())).await;
    let alone = core.goes_to(vec![(chosen, sound.clone())]).await.unwrap();
    assert_eq!(alone, of(own));
    let mixed = vec![(one, video.clone()), (chosen, video.clone())];
    assert_eq!(core.goes_to(mixed.clone()).await.unwrap(), GoesTo::Several);
    core.set_folder(chosen, downloads.join("Video"))
        .await
        .unwrap();
    let goes_to = core.goes_to(mixed).await.unwrap();
    assert_eq!(goes_to, of(downloads.join("Video")));

    // What can't be had says nothing about the file.
    let gone = Choice::Formats(vec!["gone".into()]);
    let goes_to = core.goes_to(vec![(one, gone)]).await.unwrap();
    assert_eq!(goes_to, GoesTo::Sorted(downloads.clone()));
    let nonsense = core.goes_to(vec![(one, selected("[["))]).await;
    assert!(matches!(nonsense, Err(CoreError::InvalidFormat(_))));
    let nobody = core.goes_to(vec![(JobId::new(), video.clone())]).await;
    assert!(matches!(nobody, Err(CoreError::NoSuchJob(_))));

    // It is where the file is then.
    for (id, choice, folder) in answers {
        core.choose(id, choice.clone()).await.unwrap();
        // The job says so from the choice on, before its page is read again.
        let jobs = core.list().await.unwrap();
        let job = jobs.iter().find(|job| job.id == id).unwrap();
        assert_eq!(job.details.folder.as_ref(), Some(&folder), "{choice:?}");
        let done = wait_for(&core, id, "the file", is(JobState::Completed)).await;
        assert_eq!(done.dest.unwrap().parent(), Some(&*folder), "{choice:?}");
        // And that of a file that is there stays the answer.
        let goes_to = core.goes_to(vec![(id, selected("ba"))]).await.unwrap();
        assert_eq!(goes_to, of(folder));
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_a_choice_goes_by_the_rules_as_they_are() {
    let dir = temp_dir("goes-to-rules");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let file = server.url_for("/v.mp4");
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("a", 720, file.clone())]));
    let mut cfg = at_any_time(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let id = to_choose(&core, "https://site.example/watch/clip", None).await;
    let downloads = dir.join("downloads");
    let ask = async |core: &CoreHandle| {
        let answer = core.goes_to(vec![(id, selected("b"))]).await;
        answer.unwrap()
    };
    let of = |folder: PathBuf| GoesTo::Folder(folder);
    assert_eq!(ask(&core).await, of(downloads.join("Video")));

    let apart = dir.join("apart");
    let mut rules = vec![category("Site", "", "site.example", Some(apart.clone()))];
    change(&core, [Change::Categories(rules.clone())]).await;
    assert_eq!(ask(&core).await, of(apart.clone()));
    change(&core, [Change::Categories(vec![])]).await;
    assert_eq!(ask(&core).await, of(downloads.clone()));

    // After a restart nobody knows what the page offers, until it is read
    // again. Then only what holds for any file is said.
    let restart = async |core: CoreHandle, cfg: &CoreConfig| {
        core.shutdown().await.unwrap();
        Core::spawn(cfg.clone()).await.unwrap()
    };
    let core = restart(core, &cfg).await;
    assert_eq!(ask(&core).await, of(downloads.clone()));
    rules.insert(0, category("Films", "mp4", "", Some("Films".into())));
    change(&core, [Change::Categories(rules)]).await;
    assert_eq!(ask(&core).await, GoesTo::Sorted(downloads.clone()));
    core.choices(id).await.unwrap();
    assert_eq!(ask(&core).await, of(downloads.join("Films")));

    // With a folder for the run, neither the download folder of before nor
    // the whole path counts for anything.
    let given = dir.join("given");
    cfg.save_to = Some(given.clone());
    let core = restart(core, &cfg).await;
    assert_eq!(ask(&core).await, GoesTo::Sorted(given.clone()));
    let site_only = category("Site", "", "site.example", Some(apart));
    change(&core, [Change::Categories(vec![site_only])]).await;
    assert_eq!(ask(&core).await, of(given.join("Site")));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_a_choice_from_a_list_is_that_of_its_items() {
    let dir = temp_dir("goes-to-list");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let [clip, song, page, video, sound] =
        ["/clip.mp4", "/song.mp3", "/watch/c", "/v.mp4", "/a.m4a"].map(|path| server.url_for(path));
    let site = Site::new(move |url| {
        let formats = vec![
            mp4("video", 720, video.clone()),
            aac("sound", sound.clone()),
        ];
        let whole = whole(media(url, "Clip", formats));
        list(
            url,
            Some("All"),
            vec![link(&clip), link(&song), link(&page), whole],
        )
    });
    let mut cfg = at_any_time(&dir);
    cfg.extractors = site.registry();
    let core = Core::spawn(cfg).await.unwrap();
    let id = to_choose(&core, "https://site.example/watch/all", None).await;
    let downloads = dir.join("downloads");
    let [videos, sounds] = ["Video", "Audio"].map(|name| GoesTo::Folder(downloads.join(name)));
    let sorted = GoesTo::Sorted(downloads.clone());
    for (items, selector, expected) in [
        (vec![0], None, &videos),
        (vec![1], None, &sounds),
        (vec![0, 1], None, &sorted),
        // What an entry leads to is not known before it is read, but one that
        // is whole has its formats here.
        (vec![2], None, &sorted),
        (vec![3, 0, 0], None, &videos),
        (vec![3, 1], Some("ba"), &sounds),
        (vec![3], Some("ba"), &sounds),
        // Nothing that can be chosen.
        (vec![], None, &sorted),
        (vec![7], None, &sorted),
    ] {
        let selector = selector.map(str::to_owned);
        let choice = Choice::Items { items, selector };
        let goes_to = core.goes_to(vec![(id, choice.clone())]).await.unwrap();
        assert_eq!(goes_to, *expected, "{choice:?}");
    }
    // Until it is said which items, it can be any of them.
    let goes_to = core.goes_to(vec![(id, selected("b"))]).await.unwrap();
    assert_eq!(goes_to, sorted);
    // Where no category has a folder of its own, all of it is certain.
    change(&core, [Change::Categories(vec![])]).await;
    let all = Choice::Items {
        items: vec![0, 1, 2, 3],
        selector: None,
    };
    let goes_to = core.goes_to(vec![(id, all)]).await.unwrap();
    assert_eq!(goes_to, GoesTo::Folder(downloads));
    core.shutdown().await.unwrap();
}

// ---- what follows a download ----------------------------------------------------

/// Everything that this listener has been told of ends, up to now.
fn told(events: &mut Receiver<CoreEvent>) -> Vec<CoreEvent> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| {
            matches!(
                event,
                CoreEvent::Finished { .. } | CoreEvent::AllFinished(_) | CoreEvent::MoreToDo
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn that_everything_has_finished_is_said_once_until_there_is_more() {
    let dir = temp_dir("all-finished");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let file = server.url();
    let site = Site::new(move |url| page(url, "Clip", vec![mp4("720", 720, file.clone())]));
    let mut cfg = at_any_time(&dir);
    cfg.extractors = site.registry();
    cfg.max_active = Some(2);
    cfg.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let wishes = [
        Change::WhenDone(WhenDone::Show),
        Change::WhenAllDone(WhenAllDone::Sleep),
    ];
    change(&core, wishes).await;
    let mut events = core.subscribe();

    // Five, of which one asks. One more is paused, which holds nothing up.
    let requests = (0..5).map(|i| AddRequest {
        ask: if i == 1 { Ask::Always } else { Ask::Never },
        ..AddRequest::new(format!("https://site.example/watch/{i}"))
    });
    let added = core.add_many(requests.collect()).await.unwrap();
    let ids: Vec<_> = added.jobs.into_iter().map(Result::unwrap).collect();
    let paused = AddRequest {
        paused: true,
        ..AddRequest::new("https://site.example/watch/paused")
    };
    let paused = core.add(paused).await.unwrap();
    wait_for_list(&core, "all but one", |jobs| {
        let done = jobs.iter().filter(|j| j.state == JobState::Completed);
        done.count() == 4 && jobs[1].details.awaiting_choice
    })
    .await;
    let mut finished = told(&mut events);
    assert_eq!(finished.len(), 4, "{finished:?}");

    let choice = Choice::Selector("b".into());
    core.choose(ids[1], choice).await.unwrap();
    wait_for(&core, ids[1], "the last", is(JobState::Completed)).await;
    // What it says comes after what it did.
    core.list().await.unwrap();
    let last = told(&mut events);
    assert_eq!(last.len(), 2, "{last:?}");
    assert_eq!(last[1], CoreEvent::AllFinished(WhenAllDone::Sleep));
    finished.push(last[0].clone());
    // Each of them once, with its file.
    for id in &ids {
        let done = job(&core, *id).await;
        let event = CoreEvent::Finished {
            id: *id,
            file: done.dest.unwrap(),
            then: WhenDone::Show,
        };
        assert_eq!(finished.iter().filter(|e| **e == event).count(), 1);
    }

    // Links that are none change nothing, and removing doesn't either.
    core.add(AddRequest::new("no link")).await.unwrap_err();
    core.remove(ids[0], true).await.unwrap();
    assert_eq!(told(&mut events), []);
    // A new one takes it back at once, and when it has failed for good it is
    // said again.
    let gone = AddRequest::new("http://127.0.0.1:9/gone.bin");
    let gone = core.add(gone).await.unwrap();
    wait_for_failure(&core, gone).await;
    core.list().await.unwrap();
    let again = [
        CoreEvent::MoreToDo,
        CoreEvent::AllFinished(WhenAllDone::Sleep),
    ];
    assert_eq!(told(&mut events), again);
    // So does one that is resumed. When it is paused nothing has finished.
    site.go_silent(true);
    core.resume(paused).await.unwrap();
    core.pause(paused).await.unwrap();
    core.list().await.unwrap();
    assert_eq!(told(&mut events), [CoreEvent::MoreToDo]);

    // What was complete before the start is no news.
    core.shutdown().await.unwrap();
    let core = Core::spawn(cfg).await.unwrap();
    let mut events = core.subscribe();
    let jobs = core.list().await.unwrap();
    assert_eq!(jobs[0].state, JobState::Completed);
    change(&core, [Change::WhenDone(WhenDone::Nothing)]).await;
    assert_eq!(told(&mut events), []);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_waits_for_its_time_is_not_finished() {
    let dir = temp_dir("not-finished");
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let clock = Fed::new(MONDAY + 9 * HOUR, berlin);
    let core = outside_of_the_times(by(&clock, &dir)).await;
    let mut events = core.subscribe();
    let now = core.add(AddRequest::new(server.url())).await.unwrap();
    let later = core.add(AddRequest::new(server.url())).await.unwrap();
    core.start_now(now).await.unwrap();
    wait_for(&core, now, "the end", is(JobState::Completed)).await;
    core.list().await.unwrap();
    assert!(matches!(told(&mut events)[..], [CoreEvent::Finished { id, .. }] if id == now));
    clock.pass_to(MONDAY + 20 * HOUR).await;
    wait_for(&core, later, "the end", is(JobState::Completed)).await;
    core.list().await.unwrap();
    let told = told(&mut events);
    assert!(matches!(
        told[..],
        [CoreEvent::Finished { id, .. }, CoreEvent::AllFinished(_)] if id == later
    ));
    core.shutdown().await.unwrap();
}

/// A program with a space in its name. It writes down its arguments, one per
/// line, and what it is told by its environment, and is over when the test
/// says so.
#[cfg(unix)]
fn stand_in(dir: &TestDir) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let program = dir.join("my tool");
    let script = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
env > env
for one in "$@"; do printf '%s\n' "$one"; done > writing
mv writing args
tries=0
while [ ! -e go ] && [ $tries -lt 600 ]; do sleep 0.1; tries=$((tries + 1)); done
echo done > over
"#;
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    program
}

/// The text has what a shell would act on. If one ever read it, it would only
/// touch the two files that are named in it, which are in the test's folder.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_command_gets_the_file_as_its_last_argument_and_no_shell_reads_it() {
    let dir = temp_dir("then-run");
    let program = stand_in(&dir);
    let server = serve(ServerConfig::new(20 * KIB)).await;
    let core = Core::spawn(at_any_time(&dir)).await.unwrap();
    let [kept, made] = ["kept", "made"].map(|name| dir.join(name));
    std::fs::write(&kept, "").unwrap();
    let (keep, make) = (kept.display(), made.display());
    let typed = format!(
        r#""{}" --note 'all "done"' "" ; rm "{keep}" ; echo $(touch "{make}") $HOME ~ * && x \"#,
        program.display()
    );
    change(&core, [Change::ThenRun(typed)]).await;

    let folder = dir.join(r#"it's an "odd" one"#);
    let request = AddRequest {
        dir: Some(folder.clone()),
        filename: Some("it's  $(mine); a file.bin".into()),
        headers: vec![("Cookie".into(), "id=sesame".into())],
        ..AddRequest::new(server.url())
    };
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "the end", is(JobState::Completed)).await;
    // The core is done and gone, and the program still runs.
    core.shutdown().await.unwrap();
    wait_until("the arguments", || dir.join("args").exists()).await;
    assert!(!dir.join("over").exists());

    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    let args: Vec<_> = args.lines().collect();
    let file = folder.join("it's  $(mine); a file.bin");
    assert_eq!(done.dest.as_deref(), Some(&*file));
    let (keep, make) = (keep.to_string(), format!("{make})"));
    #[rustfmt::skip]
    let expected = [
        "--note", r#"all "done""#, "", ";", "rm", &keep, ";", "echo", "$(touch", &make, "$HOME",
        "~", "*", "&&", "x", r"\", file.to_str().unwrap(),
    ];
    assert_eq!(args, expected);
    assert!(file.is_file() && kept.exists() && !made.exists());
    // Neither what was sent to the server nor the link.
    let env = std::fs::read_to_string(dir.join("env")).unwrap();
    assert!(!env.contains("sesame") && !env.contains(server.url().as_str()));

    std::fs::write(dir.join("go"), "").unwrap();
    wait_until("the end of the program", || dir.join("over").exists()).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_core_without_a_timetable_does_nothing_by_itself() {
    let dir = temp_dir("no-timetable");
    let program = stand_in(&dir);
    let server = serve(ServerConfig::new(20 * KIB)).await;
    server.add_file("/clip.mp4", 20 * KIB, "\"f\"");
    let mut cfg = at_any_time(&dir);
    cfg.timetable = false;
    let core = outside_of_the_times(cfg).await;
    let typed = format!("\"{}\"", program.display());
    change(&core, [Change::ThenRun(typed)]).await;
    let mut events = core.subscribe();
    let request = AddRequest::new(server.url_for("/clip.mp4"));
    let id = core.add(request).await.unwrap();
    let done = wait_for(&core, id, "the end", is(JobState::Completed)).await;
    assert_eq!(done.dest, Some(dir.join("downloads").join("clip.mp4")));
    assert_eq!(done.details.category, None);
    core.shutdown().await.unwrap();
    assert_eq!(told(&mut events), []);
    assert!(!dir.join("env").exists());
}
