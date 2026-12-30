//! The settings: kept, told, and what they change at once.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::PathBuf, time::Duration};

use allmedia_core::{
    AddRequest, AskQuality, Change, Core, CoreConfig, CoreError, CoreEvent, CoreHandle, JobState,
    Limit, Quality, Settings,
    settings::{
        Density, OnClose, RatioLimit, Slot, ThemeChoice, Time, TimeLimit, WhenAllDone, WhenDone,
    },
};
use allmedia_store::Store;
use allmedia_testkit::{ServerConfig, serve};
use support::*;
use tokio::sync::broadcast::Receiver;

fn with_database(dir: &TestDir) -> CoreConfig {
    let mut cfg = config(dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg
}

/// The settings that this listener is told next.
async fn told(events: &mut Receiver<CoreEvent>) -> Settings {
    loop {
        if let CoreEvent::Settings(now) = events.recv().await.unwrap() {
            return Settings::clone(&now);
        }
    }
}

/// Whether this listener has been told of all changes.
fn has_heard_all(events: &mut Receiver<CoreEvent>) -> bool {
    std::iter::from_fn(|| events.try_recv().ok())
        .all(|event| !matches!(event, CoreEvent::Settings(_)))
}

/// Every setting with another value than its default.
fn all_changes(dir: &TestDir) -> Vec<Change> {
    let time = |text| Time::parse(text).unwrap();
    vec![
        Change::Theme(ThemeChoice::Dark),
        Change::Density(Density::Compact),
        Change::ReduceMotion(true),
        Change::OnClose(OnClose::Quit),
        Change::Notify(false),
        Change::WatchClipboard(true),
        Change::SaveTo(Some(dir.join("mine"))),
        Change::DownloadsAtOnce(7),
        Change::Connections(17),
        Change::WhenDone(WhenDone::Show),
        Change::WhenAllDone(WhenAllDone::Sleep),
        Change::ThenRun("say done".into()),
        Change::LimitDownload(Limit { on: true, kbs: 900 }),
        Change::LimitUpload(Limit { on: true, kbs: 20 }),
        Change::AskQuality(AskQuality::Playlists),
        Change::DefaultQuality(Quality::UpTo(720)),
        Change::Subtitles(Some("en".into())),
        Change::Ffmpeg(Some(dir.join("ffmpeg"))),
        Change::Scheduled(true),
        Change::Times(vec![Slot {
            days: allmedia_core::settings::Days::WEEKDAYS,
            start: time("22:00"),
            stop: time("07:00"),
            limit: None,
        }]),
        Change::Categories(Vec::new()),
        Change::TorrentPort(Some(51_413)),
        Change::SeedRatio(RatioLimit {
            on: true,
            tenths: 25,
        }),
        Change::SeedTime(TimeLimit {
            on: true,
            minutes: 30,
        }),
        Change::UploadSlots(9),
        Change::FindPeers(false),
        Change::CheckUpdates(false),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn every_setting_is_there_after_a_restart() {
    let dir = temp_dir("settings-kept");
    let cfg = with_database(&dir);
    let changes = all_changes(&dir);
    let mut expected = Settings::default();
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut events = core.subscribe();
    for change in changes {
        core.change_setting(change.clone()).await.unwrap();
        let before = expected.clone();
        expected.apply(change).unwrap();
        assert_ne!(expected, before, "it was no change");
        assert_eq!(told(&mut events).await, expected);
        assert_eq!(*core.settings().await.unwrap(), expected);
    }
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(*core.settings().await.unwrap(), expected);
    // The same again is no news.
    let mut events = core.subscribe();
    core.change_setting(Change::Connections(17)).await.unwrap();
    assert!(has_heard_all(&mut events));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_of_the_version_before_are_taken_over() {
    let dir = temp_dir("settings-old");
    let cfg = with_database(&dir);
    // As it wrote them: 500 KB per second, and five at once.
    let store = Store::open(cfg.database.as_deref().unwrap()).unwrap();
    store.set_setting("speed_limit", "512000").await.unwrap();
    store.set_setting("max_active", "5").await.unwrap();
    store.close().await;

    let limit = Limit { on: true, kbs: 500 };
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let settings = core.settings().await.unwrap();
    assert_eq!(
        (settings.limit_download, settings.downloads_at_once),
        (limit, 5)
    );
    core.set_speed_limit(0).await.unwrap();
    core.shutdown().await.unwrap();

    // They were moved: what is changed now does not come back.
    let core = Core::spawn(cfg).await.unwrap();
    let settings = core.settings().await.unwrap();
    assert_eq!(settings.limit_download, Limit { on: false, ..limit });
    assert_eq!(settings.downloads_at_once, 5);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_who_change_different_settings_at_once_both_win() {
    const EACH: u32 = 20;
    let dir = temp_dir("settings-two");
    let cfg = with_database(&dir);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let mut listeners = [core.subscribe(), core.subscribe(), core.subscribe()];
    let change = |core: CoreHandle, of: fn(u32) -> Change| async move {
        for n in 1..=EACH {
            core.change_setting(of(n)).await.unwrap();
        }
    };
    let connections = |n| Change::Connections(n + 10);
    let limit = |kbs| Change::LimitDownload(Limit { on: true, kbs });
    tokio::join!(
        tokio::spawn(change(core.clone(), connections)),
        tokio::spawn(change(core.clone(), limit)),
    )
    .0
    .unwrap();

    let last = core.settings().await.unwrap();
    assert_eq!(
        (last.connections, last.limit_download.kbs),
        (EACH + 10, EACH)
    );
    let mut heard = Vec::new();
    for listener in &mut listeners {
        let mut all = Vec::new();
        for _ in 0..2 * EACH {
            all.push(told(listener).await);
        }
        assert!(has_heard_all(listener), "every change is told once");
        heard.push(all);
    }
    assert_eq!(heard[0].last(), Some(&*last));
    assert!(heard.iter().all(|all| *all == heard[0]));
    // One setting changes each time.
    heard[0].dedup();
    assert_eq!(heard[0].len(), 2 * EACH as usize);
    core.shutdown().await.unwrap();
    let core = Core::spawn(cfg).await.unwrap();
    assert_eq!(core.settings().await.unwrap(), last);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_cannot_be_is_refused_and_not_told() {
    let dir = temp_dir("settings-refused");
    let core = Core::spawn(config(&dir)).await.unwrap();
    let mut events = core.subscribe();
    let before = core.settings().await.unwrap();
    for (change, is_expected) in [
        (
            Change::Connections(0),
            (|e| matches!(e, CoreError::InvalidSetting(_))) as fn(&CoreError) -> bool,
        ),
        (Change::SaveTo(Some("downloads".into())), |e| {
            matches!(e, CoreError::InvalidSetting(_))
        }),
        (
            Change::DefaultQuality(Quality::Selector("b[height<=".into())),
            |e| matches!(e, CoreError::InvalidFormat(_)),
        ),
    ] {
        let refused = core.change_setting(change).await.unwrap_err();
        assert!(is_expected(&refused), "{refused:?}");
    }
    assert_eq!(core.settings().await.unwrap(), before);
    assert!(has_heard_all(&mut events));
    // What an app says in bytes, or without a look at the limits, fits.
    core.set_speed_limit(1).await.unwrap();
    core.set_max_active(1000).await.unwrap();
    let now = core.settings().await.unwrap();
    assert_eq!((now.limit_download.kbs, now.downloads_at_once), (1, 10));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn more_at_once_starts_the_next_at_once() {
    let server = serve(ServerConfig::new(2048 * KIB)).await;
    hold_back(&server);
    let dir = temp_dir("settings-at-once");
    let core = Core::spawn(config(&dir)).await.unwrap();
    core.set_max_active(1).await.unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(core.add(AddRequest::new(server.url())).await.unwrap());
    }
    wait_for(&core, ids[0], "the start", is(JobState::Downloading)).await;
    assert_eq!(job(&core, ids[1]).await.state, JobState::Queued);
    core.change_setting(Change::DownloadsAtOnce(2))
        .await
        .unwrap();
    assert_ne!(job(&core, ids[1]).await.state, JobState::Queued);
    assert_eq!(job(&core, ids[2]).await.state, JobState::Queued);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_and_the_connections_are_for_new_downloads() {
    let server = serve(ServerConfig::new(100 * KIB)).await;
    let dir = temp_dir("settings-folder");
    let mut cfg = with_database(&dir);
    cfg.connections = None;
    let core = Core::spawn(cfg.clone()).await.unwrap();
    let paused = AddRequest {
        paused: true,
        ..AddRequest::new(server.url())
    };
    let old = core.add(paused.clone()).await.unwrap();
    let mine = dir.join("mine");
    for change in [Change::SaveTo(Some(mine.clone())), Change::Connections(3)] {
        core.change_setting(change).await.unwrap();
    }
    let new = core.add(paused.clone()).await.unwrap();
    let there = |folder: PathBuf| Some(folder.join("file.bin"));
    for (id, dest) in [(old, there(dir.join("downloads"))), (new, there(mine))] {
        core.resume(id).await.unwrap();
        let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
        assert_eq!(done.dest, dest);
    }
    core.shutdown().await.unwrap();
    let store = Store::open(cfg.database.as_deref().unwrap()).unwrap();
    for (id, connections) in [(old, 8), (new, 3)] {
        let saved = store.get_job(id).await.unwrap().unwrap();
        assert_eq!(saved.connections, connections);
    }
    store.close().await;

    // The folder that is given for a run goes before the one of the settings.
    cfg.save_to = Some(dir.join("given"));
    let core = Core::spawn(cfg).await.unwrap();
    let id = core.add(AddRequest::new(server.url())).await.unwrap();
    let done = wait_for(&core, id, "completion", is(JobState::Completed)).await;
    assert_eq!(done.dest, there(dir.join("given")));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_gets_as_many_connections_as_can_be_set() {
    // The least that is worth so many.
    let server = serve(ServerConfig::new(32 * 1024 * KIB)).await;
    let dir = temp_dir("settings-connections");
    let mut cfg = with_database(&dir);
    cfg.connections = None;
    // Those that are held are not given up and made again: that would count
    // them twice.
    cfg.net.read_timeout = Duration::from_secs(3600);
    let core = Core::spawn(cfg.clone()).await.unwrap();
    core.change_setting(Change::Connections(32)).await.unwrap();
    core.shutdown().await.unwrap();

    let core = Core::spawn(cfg).await.unwrap();
    let gate = server.hold("/file.bin", 0);
    core.add(AddRequest::new(server.url())).await.unwrap();
    wait_until("all of them", || gate.held() >= 32).await;
    gate.open();
    core.shutdown().await.unwrap();
}
