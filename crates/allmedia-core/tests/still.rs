//! Everything stands still and goes on, as around putting a new version in
//! place: nobody has paused anything.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{AddRequest, Core, CoreError, JobState, JobView};
use allmedia_testkit::{ServerConfig, serve};
use support::{torrents::*, *};

fn runs(job: &JobView) -> bool {
    matches!(job.state, JobState::Probing | JobState::Downloading)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_ran_goes_on_and_what_was_paused_stays() {
    let big = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&big);
    let dir = temp_dir("still");
    let core = Core::spawn(config(&dir)).await.unwrap();
    // Going on with nothing that stands still is no error.
    core.go_on().await.unwrap();
    core.stand_still().await.unwrap();
    core.go_on().await.unwrap();

    let started = core.add(AddRequest::new(big.url())).await.unwrap();
    core.start_now(started).await.unwrap();
    let paused = core.add(AddRequest::new(big.url())).await.unwrap();
    for id in [started, paused] {
        wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    }
    core.pause(paused).await.unwrap();
    wait_for(&core, paused, "the pause", is(JobState::Paused)).await;

    core.stand_still().await.unwrap();
    let stopped = job(&core, started).await;
    assert_eq!(stopped.state, JobState::Queued);
    assert!(stopped.downloaded > 0);
    // Nothing starts, whatever happens meanwhile.
    let later = core.add(AddRequest::new(big.url())).await.unwrap();
    core.start_now(later).await.unwrap();
    core.resume(paused).await.unwrap();
    core.pause(paused).await.unwrap();
    assert!(!core.list().await.unwrap().iter().any(runs));
    // To ask twice is no error.
    core.stand_still().await.unwrap();

    let_through(&big);
    let from = big.state.range_log.lock().unwrap().len();
    core.go_on().await.unwrap();
    for id in [started, later] {
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *big.body);
    }
    // The one that had begun was not started over: one of the two was.
    let ranges = ranges_since(&big, from);
    let anew = ranges.iter().filter(|range| range_start(range) == 0);
    assert!(anew.count() <= 1, "{ranges:?}");
    assert_eq!(job(&core, paused).await.state, JobState::Paused);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_stood_still_when_the_app_ended_goes_on_at_the_next_start() {
    let big = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&big);
    let dir = temp_dir("still-ended");
    let mut config = config(&dir);
    config.database = Some(dir.join("amd.sqlite3"));
    let core = Core::spawn(config.clone()).await.unwrap();
    let id = core.add(AddRequest::new(big.url())).await.unwrap();
    wait_for(&core, id, "progress", |j| j.downloaded > 0).await;
    core.stand_still().await.unwrap();
    let kept = job(&core, id).await.downloaded;
    core.shutdown().await.unwrap();
    assert!(matches!(core.stand_still().await, Err(CoreError::Shutdown)));
    drop(core);

    let_through(&big);
    let from = big.state.range_log.lock().unwrap().len();
    let core = Core::spawn(config).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(done.dest.unwrap()).unwrap(), *big.body);
    let ranges = ranges_since(&big, from);
    let first = ranges.iter().map(|range| range_start(range)).min().unwrap();
    assert!(first > 0 && kept > 0, "{ranges:?}");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_stops_sending_and_sends_again() {
    let dir = temp_dir("still-torrent");
    let torrent = Torrent::new("Sent", &[("a", 900_001), ("b", 1_100_000)], &[]);
    let seeder = Seeder::with(&dir, &torrent, |_| {}).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(300 * 1024);
    let taker = Core::spawn(config).await.unwrap();
    let magnet = torrent.magnet(seeder.address);
    let taken = taker.add(AddRequest::new(magnet)).await.unwrap();
    wait_for(&taker, taken, "some of it", |j| j.downloaded > 0).await;

    for core in [&taker, &seeder.core] {
        core.stand_still().await.unwrap();
    }
    let stopped = job(&taker, taken).await;
    assert_eq!(stopped.state, JobState::Queued);
    let sent = job(&seeder.core, seeder.id).await;
    assert!(!facts(&sent).is_seeding() && !facts(&sent).is_seeding_paused);

    taker.set_speed_limit(0).await.unwrap();
    for core in [&taker, &seeder.core] {
        core.go_on().await.unwrap();
    }
    let sends = |j: &JobView| facts(j).is_seeding();
    wait_for(&seeder.core, seeder.id, "the sending", sends).await;
    completed(&taker, taken).await;
    for core in [&taker, &seeder.core] {
        core.shutdown().await.unwrap();
    }
}
