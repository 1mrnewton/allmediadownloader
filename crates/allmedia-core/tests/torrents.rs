//! Torrents as downloads, from the link to the end of the sending. Every
//! core here listens on 127.0.0.1 and has the DHT off: see `torrent_config`.

#![allow(clippy::unwrap_used)]

mod support;

use std::{path::Path, sync::atomic::Ordering, time::Duration};

use allmedia_core::{
    AddRequest, Ask, Change, Choice, Core, CoreError, CoreEvent, CoreHandle, FailureKind,
    FilePriority, Inspection, JobId, JobState, SeedLimit, SeedingEnd, TorrentCondition,
    TorrentFile, TorrentInfo, TorrentStage, TorrentTrouble,
    settings::{Limit, RatioLimit, TimeLimit},
};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use support::{torrents::*, *};
use tokio::sync::broadcast::error::TryRecvError;

async fn offered(core: &CoreHandle, id: JobId) -> TorrentInfo {
    wait_for(core, id, "the question", |j| j.details.awaiting_choice).await;
    match core.choices(id).await.unwrap() {
        Inspection::Torrent(info) => *info,
        other => panic!("{other:?}"),
    }
}

fn files(files: &[usize]) -> Choice {
    Choice::Torrent {
        files: files.to_vec(),
        folder: None,
        sequential: false,
        seed_limit: None,
    }
}

/// Everything the events have said until now.
fn heard(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) -> Vec<CoreEvent> {
    let mut all = Vec::new();
    loop {
        match events.try_recv() {
            Ok(event) => all.push(event),
            Err(TryRecvError::Lagged(_)) => panic!("too many events"),
            Err(_) => return all,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_files_of_a_magnet_link() {
    let dir = temp_dir("torrent-magnet");
    let torrent = three("Album");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();

    let magnet = torrent.magnet(seeder.address);
    let id = core.add(asking(magnet.clone())).await.unwrap();
    let info = offered(&core, id).await;
    assert_eq!(info.name, "Album");
    assert_eq!(info.info_hash, torrent.info().info_hash().to_string());
    let named: Vec<_> = info
        .files
        .iter()
        .map(|f| (f.path.join("/"), f.length))
        .collect();
    assert_eq!(
        named,
        [
            ("one.bin".to_owned(), 300 * 1024 + 1),
            ("two.bin".to_owned(), 200 * 1024 + 7),
            ("more/three.bin".to_owned(), 250 * 1024 + 3),
        ]
    );
    assert!(!info.is_private && info.trackers.is_empty());
    let waiting = job(&core, id).await;
    assert_eq!(waiting.name, "Album");
    assert_eq!(waiting.total, Some(torrent.length()));
    assert_eq!(files_in(&downloads), [""; 0], "nothing before the choice");

    // It is there once, and these are no answers.
    let again = core.add(AddRequest::new(magnet)).await;
    assert!(matches!(again, Err(CoreError::SameTorrent(other)) if other == id));
    for wrong in [files(&[]), files(&[0, 3])] {
        let refused = core.choose(id, wrong).await;
        assert!(matches!(refused, Err(CoreError::InvalidItems(_))));
    }
    let refused = core.choose(id, Choice::Formats(vec!["22".into()])).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));

    core.choose(id, files(&[2, 0])).await.unwrap();
    let done = completed(&core, id).await;
    assert_eq!(torrent.found_in(&downloads), [0, 2]);
    assert_eq!(done.dest.as_deref(), Some(&*downloads.join("Album")));
    let size = 550 * 1024 + 4;
    assert_eq!((done.total, done.downloaded), (Some(size), size));
    assert_eq!(facts(&done).files, Some((2, 3)));
    let sends = |j: &allmedia_core::JobView| facts(j).is_seeding();
    wait_for(&core, id, "it to send", sends).await;
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

fn kind_of((job, _): &(allmedia_core::JobView, String)) -> FailureKind {
    job.details.failure.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_file_in_memory_on_disk_and_behind_a_link() {
    let dir = temp_dir("torrent-file");
    let tracker = Tracker::new().await;
    let names = [("one", 90_000), ("two", 70_000), ("three", 50_000)];
    let torrent = Torrent::new("Files", &names, &[&tracker.link]);
    let seeder = Seeder::new(&dir, &torrent).await;
    tracker.names(seeder.address);
    let content = torrent.metainfo.to_bytes();
    let path = dir.join("x.torrent");
    std::fs::write(&path, &content).unwrap();
    let octets = "application/octet-stream";
    let base = serve_pages(vec![
        Page::new("/get.php", "application/x-bittorrent", content.clone()),
        Page::new("/a.torrent", octets, content.clone()),
        Page::new("/bad.torrent", octets, "not a torrent"),
    ])
    .await;
    for (at, request) in [
        AddRequest::torrent(torrent.bytes()),
        AddRequest::torrent(TorrentFile::Path(path)),
        AddRequest::new(format!("{base}/get.php")),
        AddRequest::new(format!("{base}/a.torrent")),
    ]
    .into_iter()
    .enumerate()
    {
        let config = torrent_config(&dir.join(format!("other-{at}")));
        let downloads = config.download_dir.clone();
        let core = Core::spawn(config).await.unwrap();
        let ask = Ask::Always;
        let id = core.add(AddRequest { ask, ..request }).await.unwrap();
        assert_eq!(offered(&core, id).await.files.len(), 3);
        assert_eq!(files_in(&downloads), [""; 0]);
        core.choose(id, files(&[1])).await.unwrap();
        completed(&core, id).await;
        assert_eq!(torrent.found_in(&downloads), [1]);
        core.shutdown().await.unwrap();
    }

    let config = torrent_config(&dir.join("last"));
    let core = Core::spawn(config).await.unwrap();
    let id = core
        .add(AddRequest::torrent(torrent.bytes()))
        .await
        .unwrap();
    // Without a question it is all of it.
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&dir.join("last/downloads")), [0, 1, 2]);

    // The same torrent behind a link.
    let link = format!("{base}/a.torrent");
    let twice = core.add(AddRequest::new(&link)).await.unwrap();
    let failed = wait_for_failure(&core, twice).await;
    assert_eq!(kind_of(&failed), FailureKind::AlreadyInList);
    assert_eq!(failed.0.details.same_as, Some(id));
    // Whoever wants the torrent file gets that.
    let request = AddRequest {
        open_torrent: false,
        ..AddRequest::new(link)
    };
    let file = core.add(request).await.unwrap();
    let file = wait_for(&core, file, "the file", is(JobState::Completed)).await;
    assert_eq!(std::fs::read(file.dest.unwrap()).unwrap(), content);

    let bad = AddRequest::new(format!("{base}/bad.torrent"));
    let bad = core.add(bad).await.unwrap();
    let failed = wait_for_failure(&core, bad).await;
    assert_eq!(kind_of(&failed), FailureKind::TorrentUnreadable);
    for bad in [
        TorrentFile::Bytes(b"nonsense".as_slice().into()),
        TorrentFile::Path(dir.join("nowhere.torrent")),
    ] {
        match core.add(AddRequest::torrent(bad)).await {
            Err(CoreError::Failed(why)) => assert_eq!(why.kind, FailureKind::TorrentUnreadable),
            other => panic!("{other:?}"),
        }
    }
    core.shutdown().await.unwrap();
}

/// How many of its bytes are there, by the pieces that are.
async fn there(core: &CoreHandle, id: JobId) -> u64 {
    let ranges = core.torrent(id).await.unwrap().ranges;
    ranges.iter().map(|range| range.end - range.start).sum()
}

/// A core that is slow enough to be caught in the middle, and a torrent it
/// has begun.
async fn begun(
    dir: &Path,
    torrent: &Torrent,
    seeder: &Seeder,
) -> (allmedia_core::CoreConfig, CoreHandle, JobId) {
    let config = torrent_config(&dir.join("other"));
    let mut slow = config.clone();
    slow.speed_limit = Some(400 * 1024);
    // On a runtime of its own, that can be taken away from it.
    let core = tokio::task::spawn_blocking(move || Core::start(slow));
    let core = core.await.unwrap().unwrap();
    let request = AddRequest::new(torrent.magnet(seeder.address));
    let id = core.add(request).await.unwrap();
    let some = 3 * PIECE as u64;
    wait_for(&core, id, "some of it", |j| j.downloaded >= some).await;
    (config, core, id)
}

/// Whether the events tell that peers were asked what is in a torrent.
fn asked_for_details(events: &[CoreEvent]) -> bool {
    events.iter().any(|event| match event {
        CoreEvent::Added(job) | CoreEvent::Changed(job) => {
            matches!(facts(job).stage, TorrentStage::GettingDetails { .. })
        }
        _ => false,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_and_a_clean_stop_lose_nothing() {
    let dir = temp_dir("torrent-restart");
    let torrent = Torrent::new("Long", &[("a", 900_001), ("b", 1_100_000)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let (config, core, id) = begun(&dir, &torrent, &seeder).await;
    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    assert!(paused.downloaded > 0 && paused.downloaded < torrent.length());
    let had = there(&core, id).await;
    assert_eq!(had, paused.downloaded, "all files are wanted");
    core.shutdown().await.unwrap();
    drop(core);
    let sent = seeder.uploaded().await;

    let core = Core::spawn(config.clone()).await.unwrap();
    let mut events = core.subscribe();
    let before = job(&core, id).await;
    assert_eq!((before.state, before.downloaded), (JobState::Paused, had));
    assert_eq!(there(&core, id).await, had);
    core.resume(id).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1]);
    assert!(!asked_for_details(&heard(&mut events)));
    core.shutdown().await.unwrap();
    let sent = seeder.uploaded().await - sent;
    assert_eq!(sent, torrent.length() - had, "no piece twice");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_core_checks_what_there_is() {
    let dir = temp_dir("torrent-kill");
    let torrent = Torrent::new("Killed", &[("a", 900_001), ("b", 1_100_000)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let (config, core, id) = begun(&dir, &torrent, &seeder).await;
    let had = job(&core, id).await.downloaded;
    // Its runtime goes, and with it all that it was about to do.
    drop(core);
    let sent = seeder.uploaded().await;
    let kept = dir.join("other/torrents");
    assert!(
        !kept.join(format!("{id}.resume")).exists(),
        "it was cut off"
    );
    assert!(kept.join(format!("{id}.torrent")).exists());

    let core = loop {
        // The one before may take a moment to let go of the database.
        match Core::spawn(config.clone()).await {
            Err(e) if e.is_in_use() => tokio::time::sleep(Duration::from_millis(20)).await,
            started => break started.unwrap(),
        }
    };
    let mut events = core.subscribe();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1]);
    assert!(!asked_for_details(&heard(&mut events)));
    core.shutdown().await.unwrap();
    let sent = seeder.uploaded().await - sent;
    assert!(sent <= torrent.length() - had, "{sent} with {had} there");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_has_its_place_in_the_queue_until_it_is_complete() {
    let dir = temp_dir("torrent-queue");
    let torrent = three("Queued");
    let seeder = Seeder::new(&dir, &torrent).await;
    let server = serve(ServerConfig::new(256 * KIB)).await;
    server.state.chunk_delay_ms.store(20, Ordering::SeqCst);
    let mut config = torrent_config(&dir.join("other"));
    config.max_active = Some(2);
    let core = Core::spawn(config).await.unwrap();
    let mut events = core.subscribe();
    let mut requests = vec![AddRequest::new(server.url())];
    requests.push(AddRequest::new(torrent.magnet(seeder.address)));
    requests.extend([AddRequest::new(server.url()), AddRequest::new(server.url())]);
    let batch = core.add_many(requests).await.unwrap();
    let ids: Vec<JobId> = batch.jobs.into_iter().map(Result::unwrap).collect();

    let (mut states, mut both_beside) = (std::collections::HashMap::new(), false);
    while ids
        .iter()
        .any(|id| states.get(id) != Some(&(JobState::Completed, *id == ids[1])))
    {
        let event = tokio::time::timeout(Duration::from_secs(60), events.recv());
        let (CoreEvent::Added(job) | CoreEvent::Changed(job)) = event.await.unwrap().unwrap()
        else {
            continue;
        };
        assert!(!matches!(job.state, JobState::Failed { .. }), "{job:?}");
        let sends = job.details.torrent.as_ref();
        let sends = sends.is_some_and(allmedia_core::TorrentFacts::is_seeding);
        states.insert(job.id, (job.state, sends));
        let active = states.values().filter(|(state, _)| {
            use JobState::{Downloading, Finalizing, Probing};
            matches!(state, Probing | Downloading | Finalizing)
        });
        let active = active.count();
        assert!(active <= 2, "{states:?}");
        both_beside |= active == 2 && states.get(&ids[1]).is_some_and(|(_, sends)| *sends);
    }
    assert!(both_beside, "two downloads beside one that sends");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn one_speed_limit_for_everything() {
    const RATE: u64 = 512 * 1024;
    const FILE: usize = 700 * KIB;
    let dir = temp_dir("torrent-limit");
    let torrent = Torrent::new("Limited", &[("a", FILE)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let server = serve(ServerConfig::new(FILE)).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(RATE);
    let core = Core::spawn(config).await.unwrap();
    let start = std::time::Instant::now();
    let magnet = AddRequest::new(torrent.magnet(seeder.address));
    let batch = core.add_many(vec![magnet, AddRequest::new(server.url())]);
    for id in batch.await.unwrap().jobs {
        completed(&core, id.unwrap()).await;
    }
    // A machine that is busy only takes longer. With a limit for each of them
    // it would be done in half the time. Each may be a burst of a quarter
    // second ahead, and has a block or a read on the way.
    let took = start.elapsed().as_secs_f64();
    let bytes = 2.0 * FILE as f64;
    let ahead = 0.5 * RATE as f64 + 2.0 * 64.0 * 1024.0;
    assert!(bytes <= RATE as f64 * took + ahead, "{bytes} in {took} s");
    core.shutdown().await.unwrap();
}

fn limits(ratio: Option<u32>, minutes: Option<u32>) -> SeedLimit {
    SeedLimit {
        ratio: RatioLimit {
            on: ratio.is_some(),
            tenths: ratio.unwrap_or(10),
        },
        time: TimeLimit {
            on: minutes.is_some(),
            minutes: minutes.unwrap_or(60),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_stops_sending_when_it_has_given_enough() {
    let dir = temp_dir("torrent-enough");
    let torrent = three("Enough");
    let seeder = Seeder::new(&dir, &torrent).await;
    seeder
        .core
        .change_setting(Change::SeedRatio(limits(Some(10), None).ratio))
        .await
        .unwrap();
    let config = torrent_config(&dir.join("other"));
    let core = Core::spawn(config.clone()).await.unwrap();
    let id = core
        .add(asking(torrent.magnet(seeder.address)))
        .await
        .unwrap();
    offered(&core, id).await;
    let choice = |seed_limit| Choice::Torrent {
        files: vec![0, 1, 2],
        folder: None,
        sequential: true,
        seed_limit: Some(seed_limit),
    };
    let refused = core.choose(id, choice(limits(Some(0), None))).await;
    assert!(matches!(refused, Err(CoreError::InvalidSetting(_))));
    core.choose(id, choice(limits(None, Some(1))))
        .await
        .unwrap();
    let done = completed(&core, id).await;
    assert!(facts(&done).is_sequential);

    // It has sent all of it once.
    let over = wait_for(&seeder.core, seeder.id, "enough", |j| {
        facts(j).seeding_end.is_some()
    })
    .await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    assert_eq!(facts(&over).stage, TorrentStage::Idle);
    assert_eq!(over.state, JobState::Completed);
    assert!(facts(&over).ratio() >= 1.0);
    // Again, without this limit.
    seeder.core.resume(seeder.id).await.unwrap();
    let again = |j: &allmedia_core::JobView| facts(j).is_seeding();
    let again = wait_for(&seeder.core, seeder.id, "it to send again", again).await;
    assert_eq!(facts(&again).seeding_end, None);
    seeder.core.stop_seeding(seeder.id).await.unwrap();
    let over = wait_for(&seeder.core, seeder.id, "the end", |j| {
        facts(j).stage == TorrentStage::Idle
    })
    .await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Stopped));
    let refused = seeder.core.stop_seeding(seeder.id).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));

    // A minute is long: it has had that one, says the record.
    core.shutdown().await.unwrap();
    drop(core);
    let database = rusqlite::Connection::open(config.database.as_ref().unwrap()).unwrap();
    let changed = database.execute(
        "UPDATE jobs SET meta = replace(meta, '\"minutes\":1}', '\"minutes\":0}')",
        [],
    );
    assert_eq!(changed.unwrap(), 1);
    drop(database);
    let core = Core::spawn(config).await.unwrap();
    let over = wait_for(&core, id, "enough", |j| facts(j).seeding_end.is_some()).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Time));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removal_takes_what_the_torrent_has_made() {
    let dir = temp_dir("torrent-removal");
    let torrent = three("Gone");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let get = async |choice: Choice| {
        let magnet = torrent.magnet(seeder.address);
        let id = core.add(asking(magnet)).await.unwrap();
        offered(&core, id).await;
        core.choose(id, choice).await.unwrap();
        completed(&core, id).await;
        id
    };
    let is_gone = async |id: JobId| {
        core.remove(id, true).await.unwrap();
        // Told as gone at once; the files follow when they are closed.
        let kept = dir.join(format!("other/torrents/{id}.torrent"));
        wait_until("the removal", || !kept.exists()).await;
    };

    let id = get(files(&[0, 2])).await;
    assert_eq!(
        files_in(&downloads).len(),
        3,
        "and the bytes of a neighbour"
    );
    std::fs::write(downloads.join("Gone/more/mine.txt"), "mine").unwrap();
    is_gone(id).await;
    assert_eq!(files_in(&downloads), ["Gone/more/mine.txt"]);

    // The folder is somebody else's now, so the torrent has one of its own.
    let id = get(files(&[0, 1, 2])).await;
    let dest = job(&core, id).await.dest.unwrap();
    assert_eq!(dest, downloads.join("Gone (1)/Gone"));
    assert_eq!(torrent.found_in(&downloads.join("Gone (1)")), [0, 1, 2]);
    is_gone(id).await;
    assert!(!downloads.join("Gone (1)").exists());

    // Without its files, what is complete stays.
    std::fs::remove_dir_all(downloads.join("Gone")).unwrap();
    let id = get(files(&[1])).await;
    core.remove(id, false).await.unwrap();
    let kept = dir.join(format!("other/torrents/{id}.torrent"));
    wait_until("the removal", || !kept.exists()).await;
    assert_eq!(files_in(&downloads), ["Gone/two.bin"]);
    core.shutdown().await.unwrap();

    // The seeder had its files before it had the torrent.
    seeder.core.remove(seeder.id, true).await.unwrap();
    seeder.core.shutdown().await.unwrap();
    assert_eq!(torrent.found_in(&dir.join("seeder/downloads")), [0, 1, 2]);
}
