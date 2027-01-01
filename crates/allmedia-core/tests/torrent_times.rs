//! Torrents and the user's times: outside of them nothing is downloaded and
//! nothing is sent. By a clock that the test feeds.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use allmedia_core::{
    AddRequest, Ask, AskQuality, Change, Choice, Core, CoreConfig, CoreError, CoreEvent,
    CoreHandle, JobId, JobState, JobView, TorrentStage,
    settings::{Days, Slot, Time},
};
use support::{clock::Fed, torrents::*, *};
use tokio::sync::broadcast::Receiver;

const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;

/// Midnight of some day. Downloads run from 10:00 to 14:00.
const MIDNIGHT: i64 = 1_799_971_200;
const OPENS: i64 = MIDNIGHT + 10 * HOUR;
const CLOSES: i64 = MIDNIGHT + 14 * HOUR;

fn keeps_to(clock: &Fed, config: &mut CoreConfig) {
    config.timetable = true;
    config.clock = Arc::new(clock.clone());
}

async fn set_times(core: &CoreHandle) {
    let times = Slot {
        days: Days::EVERY,
        start: Time::parse("10:00").unwrap(),
        stop: Time::parse("14:00").unwrap(),
        limit: None,
    };
    for change in [Change::Times(vec![times]), Change::Scheduled(true)] {
        core.change_setting(change).await.unwrap();
    }
}

fn waits(job: &JobView, state: JobState, until: i64) -> bool {
    let details = &job.details;
    let is_idle = facts(job).stage == TorrentStage::Idle && facts(job).peers == 0;
    let is_told = (details.scheduled, details.starts_at) == (true, Some(until * 1000));
    job.state == state && is_idle && is_told
}

/// All that this listener has been told of ends.
fn ends(events: &mut Receiver<CoreEvent>) -> Vec<CoreEvent> {
    let all = std::iter::from_fn(|| events.try_recv().ok());
    let is_end = |event: &CoreEvent| {
        matches!(
            event,
            CoreEvent::Finished { .. } | CoreEvent::AllFinished(_) | CoreEvent::MoreToDo
        )
    };
    all.filter(is_end).collect()
}

fn is_the_end_of(id: JobId, ends: &[CoreEvent]) -> bool {
    matches!(ends, [CoreEvent::Finished { id: one, .. }, CoreEvent::AllFinished(_)] if *one == id)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_sends_only_within_the_times() {
    let dir = temp_dir("times-seed");
    let torrent = Torrent::new("Sent", &[("a", 900_001), ("b", 1_100_000)], &[]);
    let clock = Fed::new(MIDNIGHT + 12 * HOUR, |_| 0);
    let mut config = torrent_config(&dir.join("seeder"));
    keeps_to(&clock, &mut config);
    torrent.save(&config.download_dir);
    let core = Core::spawn(config).await.unwrap();
    // From before there is anything to hear: what is told late is no news
    // that comes twice.
    let mut events = core.subscribe();
    let seeder = Seeder::on(core, &torrent).await;
    let told = ends(&mut events);
    assert!(is_the_end_of(seeder.id, &told), "{told:?}");
    set_times(&seeder.core).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(300 * 1024);
    let taker = Core::spawn(config).await.unwrap();
    let magnet = torrent.magnet(seeder.address);
    let taken = taker.add(AddRequest::new(magnet)).await.unwrap();
    wait_for(&taker, taken, "some of it", |j| j.downloaded > 0).await;

    clock.pass_to(CLOSES).await;
    let is_held = |j: &JobView| waits(j, JobState::Completed, OPENS + DAY);
    let held = wait_for(&seeder.core, seeder.id, "the end of the time", is_held).await;
    let details = seeder.core.torrent(seeder.id).await.unwrap();
    assert!(details.peers.is_empty());
    assert!(facts(&held).seeding_end.is_none() && !facts(&held).is_seeding_paused);
    // It is no use to say that it is to go on.
    let refused = seeder.core.resume(seeder.id).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));
    // The other one asks as often as it is told to, and gets nothing.
    let has = |j: &JobView| facts(j).peers == 0;
    let had = wait_for(&taker, taken, "the goodbye", has).await.downloaded;
    assert!(had < torrent.length());
    taker.pause(taken).await.unwrap();
    wait_for(&taker, taken, "the pause", is(JobState::Paused)).await;
    taker.resume(taken).await.unwrap();
    clock.pass_to(OPENS + DAY - HOUR).await;
    let still = job(&seeder.core, seeder.id).await;
    assert!(is_held(&still));
    assert_eq!(facts(&still).uploaded, facts(&held).uploaded);
    taker.pause(taken).await.unwrap();
    let paused = wait_for(&taker, taken, "the pause", is(JobState::Paused)).await;
    // What was on its way when it closed may have been written since.
    assert!(paused.downloaded < torrent.length());

    clock.pass_to(OPENS + DAY).await;
    let sends = |j: &JobView| facts(j).is_seeding() && !j.details.scheduled;
    wait_for(&seeder.core, seeder.id, "the next time", sends).await;
    taker.resume(taken).await.unwrap();
    completed(&taker, taken).await;
    // It was complete long ago, and that was told once.
    assert_eq!(ends(&mut events), []);
    taker.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_core_that_starts_outside_of_the_times_sends_when_they_begin() {
    let dir = temp_dir("times-start");
    let torrent = three("Later");
    let clock = Fed::new(MIDNIGHT + 12 * HOUR, |_| 0);
    let mut config = torrent_config(&dir);
    keeps_to(&clock, &mut config);
    torrent.save(&config.download_dir);
    let core = Core::spawn(config.clone()).await.unwrap();
    set_times(&core).await;
    let request = AddRequest::torrent(torrent.bytes());
    let id = core.add(request).await.unwrap();
    let sends = |j: &JobView| facts(j).is_seeding() && !j.details.scheduled;
    wait_for(&core, id, "the sending", sends).await;
    core.shutdown().await.unwrap();

    clock.set(CLOSES + HOUR);
    let core = Core::spawn(config).await.unwrap();
    let is_held = |j: &JobView| waits(j, JobState::Completed, OPENS + DAY);
    assert!(is_held(&job(&core, id).await));
    // A pause holds, also when the time comes. What is resumed waits for it.
    core.pause(id).await.unwrap();
    assert!(!job(&core, id).await.details.scheduled);
    core.resume(id).await.unwrap();
    assert!(is_held(&job(&core, id).await));
    // Unless the user wants it now, and until they pause it.
    core.start_now(id).await.unwrap();
    wait_for(&core, id, "the sending", sends).await;
    clock.pass_to(OPENS + DAY).await;
    clock.pass_to(CLOSES + DAY).await;
    assert!(sends(&job(&core, id).await));
    core.pause(id).await.unwrap();
    clock.pass_to(OPENS + 2 * DAY).await;
    assert!(facts(&job(&core, id).await).is_seeding_paused);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_downloads_only_within_the_times() {
    let dir = temp_dir("times-load");
    let torrent = Torrent::new("Loaded", &[("a", 900_001), ("b", 1_100_000)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let clock = Fed::new(MIDNIGHT + 12 * HOUR, |_| 0);
    let mut config = torrent_config(&dir.join("other"));
    keeps_to(&clock, &mut config);
    config.speed_limit = Some(300 * 1024);
    let core = Core::spawn(config.clone()).await.unwrap();
    set_times(&core).await;
    let mut events = core.subscribe();
    let magnet = AddRequest::new(torrent.magnet(seeder.address));
    let id = core.add(magnet).await.unwrap();
    wait_for(&core, id, "some of it", |j| j.downloaded > 0).await;
    clock.pass_to(CLOSES).await;
    let is_held = |j: &JobView| waits(j, JobState::Queued, OPENS + DAY);
    let held = wait_for(&core, id, "the end of the time", is_held).await;
    assert!(held.downloaded > 0 && held.downloaded < torrent.length());
    assert_eq!(ends(&mut events), []);

    // By hand it goes on to its end. Then it is no time to send.
    core.set_speed_limit(0).await.unwrap();
    core.start_now(id).await.unwrap();
    completed(&core, id).await;
    let is_held = |j: &JobView| waits(j, JobState::Completed, OPENS + DAY);
    wait_for(&core, id, "the end of the download", is_held).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1]);
    let told = ends(&mut events);
    assert!(is_the_end_of(id, &told), "{told:?}");
    // It is not finished once more when it stops sending, nor when it can't
    // go on.
    clock.pass_to(OPENS + DAY).await;
    wait_for(&core, id, "the sending", |j| facts(j).is_seeding()).await;
    core.stop_seeding(id).await.unwrap();
    core.pause_all().await.unwrap();
    wait_for(&core, id, "the end", |j| facts(j).peers == 0).await;
    let file = config.download_dir.join("Loaded/a");
    std::fs::write(file, "another").unwrap();
    core.resume(id).await.unwrap();
    wait_for_failure(&core, id).await;
    core.list().await.unwrap();
    assert_eq!(ends(&mut events), []);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_is_asked_about_a_torrent_before_its_time() {
    let dir = temp_dir("times-ask");
    let (several, one) = (three("Several"), Torrent::new("One", &[("a", 90_000)], &[]));
    let seeders = [
        Seeder::new(&dir.join("s"), &several).await,
        Seeder::new(&dir.join("o"), &one).await,
    ];
    let clock = Fed::new(CLOSES, |_| 0);
    let mut config = torrent_config(&dir.join("other"));
    keeps_to(&clock, &mut config);
    let core = Core::spawn(config.clone()).await.unwrap();
    set_times(&core).await;
    let lists = Change::AskQuality(AskQuality::Playlists);
    core.change_setting(lists).await.unwrap();
    let add = async |torrent: &Torrent, seeder: &Seeder, ask| {
        let request = AddRequest {
            ask,
            ..AddRequest::new(torrent.magnet(seeder.address))
        };
        core.add(request).await.unwrap()
    };
    let asked = add(&several, &seeders[0], Ask::AsSet).await;
    let not_asked = add(&one, &seeders[1], Ask::AsSet).await;
    let is_held = |j: &JobView| waits(j, JobState::Queued, OPENS + DAY);

    // One has nothing to choose, which is known now, and so is its size.
    let known = |j: &JobView| is_held(j) && j.total == Some(one.length());
    wait_for(&core, not_asked, "a look", known).await;
    wait_for(&core, asked, "the question", |j| j.details.awaiting_choice).await;
    let choice = Choice::Torrent {
        files: vec![1],
        folder: None,
        sequential: false,
        seed_limit: None,
    };
    core.choose(asked, choice).await.unwrap();
    assert!(is_held(&job(&core, asked).await));
    clock.pass_to(OPENS + DAY - HOUR).await;
    for id in [asked, not_asked] {
        assert!(is_held(&job(&core, id).await));
    }
    assert_eq!(files_in(&config.download_dir), [""; 0]);
    clock.pass_to(OPENS + DAY).await;
    for id in [asked, not_asked] {
        completed(&core, id).await;
    }
    assert_eq!(several.found_in_part(&config.download_dir), [1]);
    assert_eq!(one.found_in(&config.download_dir), [0]);
    core.shutdown().await.unwrap();
    for seeder in seeders {
        seeder.core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_goes_to_the_folder_of_its_category() {
    let dir = temp_dir("times-sort");
    let clock = Fed::new(OPENS, |_| 0);
    let mut config = torrent_config(&dir.join("other"));
    keeps_to(&clock, &mut config);
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let single = |name: &str| Torrent::single(name, 90_000);
    let films = Torrent::new("Films", &[("a.mkv", 90_000), ("b.mkv", 90_000)], &[]);
    let own = dir.join("own");
    let mut seeders = Vec::new();
    // The link of the first says nothing about its name.
    for (at, (torrent, is_named, folder, there)) in [
        (single("Film.mkv"), false, None, "Video/Film.mkv"),
        (single("Song.mp3"), true, None, "Audio/Song.mp3"),
        (films, true, None, "Films/a.mkv"),
        (single("Show.mkv"), true, Some(own.clone()), "Show.mkv"),
    ]
    .into_iter()
    .enumerate()
    {
        let seeder = Seeder::new(&dir.join(at.to_string()), &torrent).await;
        let magnet = match is_named {
            true => torrent.magnet(seeder.address),
            false => format!(
                "magnet:?xt=urn:btih:{}&x.pe={}",
                torrent.info().info_hash(),
                seeder.address
            ),
        };
        let request = AddRequest {
            dir: folder.clone(),
            ..AddRequest::new(magnet)
        };
        let id = core.add(request).await.unwrap();
        let done = completed(&core, id).await;
        let folder = folder.unwrap_or(downloads.clone());
        assert!(folder.join(there).is_file(), "{there}: {done:?}");
        seeders.push(seeder);
    }
    core.shutdown().await.unwrap();
    for seeder in seeders {
        seeder.core.shutdown().await.unwrap();
    }
}
