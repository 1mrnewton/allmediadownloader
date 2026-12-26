//! What happens by itself: downloads at set times, folders by category, and
//! what follows a finished download. All by a clock that the test feeds.

#![allow(clippy::unwrap_used)]

mod support;

use std::{ops::Range, sync::Arc};

use allmedia_core::{
    AddRequest, Ask, AskQuality, Change, Choice, Core, CoreConfig, CoreEvent, CoreHandle, JobId,
    JobState, JobView,
    settings::{Days, Slot, Time},
};
use allmedia_testkit::{Server, ServerConfig, serve};
use support::{clock::Fed, *};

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
/// or for `after` them. `unsure` is when it can be told a later time than it
/// is. Next to it is a job that the user has paused, which never runs.
async fn follow(
    name: &str,
    slots: Vec<Slot>,
    over: Range<i64>,
    open: &[Range<i64>],
    after: i64,
    unsure: Range<i64>,
) {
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
            false if unsure.contains(&now) => jobs[1].details.scheduled,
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
    follow("times-week", slots, week, &open, next, 0..0).await;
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
    follow(
        "times-spring",
        around_the_change(),
        over,
        &open,
        after,
        0..0,
    )
    .await;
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
    // By the clock on the wall the next time is at 03:10. That it is 02:00
    // again before that shows when it comes.
    let unsure = day + 40 * MINUTE..BACK;
    follow(
        "times-autumn",
        around_the_change(),
        over,
        &open,
        after,
        unsure,
    )
    .await;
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
    let other_job = job(&core, waiting).await;
    assert_eq!(other_job.state, JobState::Queued);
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
