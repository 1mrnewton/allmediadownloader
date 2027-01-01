//! Torrents as downloads, from the link to the end of the sending. Every
//! core here listens on 127.0.0.1 and has the DHT off: see `config`.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    io::Write,
    net::SocketAddr,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Choice, Core, CoreError, CoreEvent, CoreHandle, FilePriority,
    Inspection, JobId, JobState, SeedLimit, SeedingEnd, TorrentCondition, TorrentFile, TorrentInfo,
    TorrentProblem, TorrentStage, TorrentTrouble,
    settings::{Limit, RatioLimit, TimeLimit},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Page, ServerConfig, serve, serve_pages};
use allmedia_torrent::{
    session::{Session, SessionConfig, Taken, Throttle, TorrentRequest},
    storage::{MemoryStorage, Selection},
};
use support::{torrents::*, *};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::{broadcast::error::TryRecvError, watch},
};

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

/// As the command line has it, which ends with the download.
#[tokio::test(flavor = "multi_thread")]
async fn a_core_that_seeds_nothing_is_done_with_the_last_piece() {
    let dir = temp_dir("torrent-no-seeding");
    let torrent = three("Album");
    let seeder = Seeder::new(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let own = dir.join("own");
    config.torrents.seeds = false;
    config.torrents.folder = Some(own.clone());
    let core = Core::spawn(config.clone()).await.unwrap();
    let magnet = torrent.magnet(seeder.address);
    let id = core.add(AddRequest::new(magnet)).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&downloads), [0, 1, 2]);
    let has_ended = |j: &allmedia_core::JobView| {
        assert!(!facts(j).is_seeding(), "{j:?}");
        facts(j).stage == TorrentStage::Idle && facts(j).peers == 0
    };
    let done = wait_for(&core, id, "its end", has_ended).await;
    assert_eq!(facts(&done).seeding_end, Some(SeedingEnd::Stopped));
    assert_eq!(facts(&done).uploaded, 0);

    // What is kept of it is where it was told to be.
    let kept = |end: &str| own.join(format!("{id}.{end}")).is_file();
    assert!(kept("torrent") && kept("resume"));
    assert!(!dir.join("other/torrents").exists());

    // Nor does the next start send it.
    core.shutdown().await.unwrap();
    let core = Core::spawn(config).await.unwrap();
    let again = job(&core, id).await;
    assert_eq!(again.state, JobState::Completed);
    assert_eq!(facts(&again).stage, TorrentStage::Idle);
    assert!(matches!(
        core.stop_seeding(id).await,
        Err(CoreError::NotAllowed(_))
    ));
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

fn problem(job: &allmedia_core::JobView) -> TorrentProblem {
    job.details.facts.torrent.unwrap()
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
    assert_eq!(problem(&failed.0), TorrentProblem::AlreadyInList);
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
    assert_eq!(problem(&failed.0), TorrentProblem::Unreadable);
    for bad in [
        TorrentFile::Bytes(b"nonsense".as_slice().into()),
        TorrentFile::Path(dir.join("nowhere.torrent")),
    ] {
        match core.add(AddRequest::torrent(bad)).await {
            Err(CoreError::Failed(why)) => {
                assert_eq!(why.facts.torrent, Some(TorrentProblem::Unreadable))
            }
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

    let core = started_again(&config).await;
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
    assert!(facts(&over).ratio() >= Some(1.0));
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
    let id = get(files(&[0, 2])).await;
    assert_eq!(
        files_in(&downloads).len(),
        3,
        "and the bytes of a neighbour"
    );
    std::fs::write(downloads.join("Gone/more/mine.txt"), "mine").unwrap();
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&downloads), ["Gone/more/mine.txt"]);

    // The folder is somebody else's now, so the torrent has one of its own.
    let id = get(files(&[0, 1, 2])).await;
    let dest = job(&core, id).await.dest.unwrap();
    assert_eq!(dest, downloads.join("Gone (1)/Gone"));
    assert_eq!(torrent.found_in(&downloads.join("Gone (1)")), [0, 1, 2]);
    removed(&core, &dir, id, true).await;
    assert!(!downloads.join("Gone (1)").exists());

    // Without its files, what is complete stays.
    std::fs::remove_dir_all(downloads.join("Gone")).unwrap();
    let id = get(files(&[1])).await;
    removed(&core, &dir, id, false).await;
    assert_eq!(files_in(&downloads), ["Gone/two.bin"]);
    core.shutdown().await.unwrap();

    // The seeder had its files before it had the torrent.
    seeder.core.remove(seeder.id, true).await.unwrap();
    seeder.core.shutdown().await.unwrap();
    assert_eq!(torrent.found_in(&dir.join("seeder/downloads")), [0, 1, 2]);
}

/// Removes a torrent of the core in `other` below `dir`, and waits for its
/// files to be dealt with.
async fn removed(core: &CoreHandle, dir: &Path, id: JobId, delete_files: bool) {
    core.remove(id, delete_files).await.unwrap();
    // Told as gone at once; the files follow when they are closed.
    let kept = dir.join(format!("other/torrents/{id}.torrent"));
    wait_until("the removal", || !kept.exists()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removal_leaves_every_file_that_was_complete_once() {
    let dir = temp_dir("torrent-kept");
    // Each shares a piece with the next.
    let names = [("a", 100_000), ("b", 100_000), ("c", 100_000), ("d", 9)];
    let torrent = Torrent::new("Kept", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let all = ["Kept/a", "Kept/b", "Kept/c", "Kept/d"];
    let second = downloads.join("Kept/b");
    let touched = || {
        let file = std::fs::File::options().write(true).open(&second).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(9);
        file.set_modified(later).unwrap();
    };
    let longer = || {
        let mut bytes = std::fs::read(&second).unwrap();
        bytes.extend(b"TAG");
        std::fs::write(&second, bytes).unwrap();
    };
    for (change, is_restarted) in [
        (&touched as &dyn Fn(), false),
        (&longer, false),
        (&touched, true),
        (&longer, true),
    ] {
        let mut core = Core::spawn(config.clone()).await.unwrap();
        let magnet = torrent.magnet(seeder.address);
        let id = core.add(AddRequest::new(magnet)).await.unwrap();
        completed(&core, id).await;
        if is_restarted {
            core.shutdown().await.unwrap();
            change();
            let before = std::fs::read(&second).unwrap();
            core = Core::spawn(config.clone()).await.unwrap();
            if before.len() > 100_000 {
                let (failed, _) = wait_for_failure(&core, id).await;
                assert_eq!(problem(&failed), TorrentProblem::DataDamaged);
            }
            removed(&core, &dir, id, false).await;
            assert_eq!(std::fs::read(&second).unwrap(), before);
        } else {
            change();
            removed(&core, &dir, id, false).await;
        }
        assert_eq!(files_in(&downloads), all);
        core.shutdown().await.unwrap();
        std::fs::remove_dir_all(downloads.join("Kept")).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_is_removed_and_added_again_has_its_files() {
    let dir = temp_dir("torrent-again");
    let torrent = three("Again");
    let config = torrent_config(&dir);
    torrent.save(&config.download_dir);
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let mut id = None;
    // It sends when it is removed, so the session has to say goodbye. Nobody
    // else has the torrent: what is not found would never come.
    for _ in 0..3 {
        if let Some(id) = id {
            core.remove(id, false).await.unwrap();
        }
        let added = core.add(AddRequest::torrent(torrent.bytes())).await;
        let done = completed(&core, *id.insert(added.unwrap())).await;
        assert_eq!(done.name, "Again");
    }
    assert_eq!(files_in(&downloads).len(), torrent.files.len());
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removal_takes_what_was_never_finished() {
    let dir = temp_dir("torrent-unfinished");
    let names = [("a", 90_000), ("b", 900_000), ("c", 1_100_000)];
    let torrent = Torrent::new("Part", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    for change in [false, true] {
        let mut config = torrent_config(&dir.join("other"));
        config.speed_limit = Some(400 * 1024);
        let downloads = config.download_dir.clone();
        let core = Core::spawn(config).await.unwrap();
        let magnet = torrent.magnet(seeder.address);
        let id = core.add(asking(magnet)).await.unwrap();
        offered(&core, id).await;
        let choice = Choice::Torrent {
            files: vec![0, 1, 2],
            folder: None,
            sequential: true,
            seed_limit: None,
        };
        core.choose(id, choice).await.unwrap();
        let some = 90_000 + 4 * PIECE as u64;
        wait_for(&core, id, "some of it", |j| j.downloaded >= some).await;
        core.pause(id).await.unwrap();
        wait_for(&core, id, "the pause", is(JobState::Paused)).await;
        let second = downloads.join("Part/b");
        assert!(second.exists() && !torrent.found_in_part(&downloads).contains(&1));
        if change {
            // Whatever that is, it is not what the torrent has left.
            std::fs::write(&second, "mine").unwrap();
        }
        removed(&core, &dir, id, false).await;
        let left: &[&str] = if change {
            &["Part/a", "Part/b"]
        } else {
            &["Part/a"]
        };
        assert_eq!(files_in(&downloads), left);
        core.shutdown().await.unwrap();
        std::fs::remove_dir_all(downloads.join("Part")).unwrap();
    }
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_the_user_is_not_written_over_nor_deleted() {
    let dir = temp_dir("torrent-mine");
    let torrent = three("Mine");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let place = downloads.join(&torrent.files[1].0);
    let right = &torrent.files[1].1;
    let mut wrong = right.clone();
    wrong[70_000] ^= 1;
    let want = |file| vec![(file, FilePriority::Normal)];
    let is_in_the_way = |refused: Result<(), CoreError>| match refused {
        Err(CoreError::Failed(why)) => why.to_string().contains("two.bin"),
        other => panic!("{other:?}"),
    };
    let start = async |chosen: &[usize]| {
        let core = Core::spawn(config.clone()).await.unwrap();
        let magnet = torrent.magnet(seeder.address);
        let id = core.add(asking(magnet)).await.unwrap();
        offered(&core, id).await;
        core.choose(id, files(chosen)).await.unwrap();
        completed(&core, id).await;
        (core, id)
    };

    // While it sends, and while it does not. Of the same length, or shorter.
    let (core, id) = start(&[0]).await;
    for (content, is_paused) in [(&wrong[..], false), (b"mine", true)] {
        if is_paused {
            core.pause(id).await.unwrap();
        }
        std::fs::write(&place, content).unwrap();
        assert!(is_in_the_way(core.set_files(id, want(1)).await));
        let done = job(&core, id).await;
        assert_eq!(done.state, JobState::Completed, "nothing has changed");
        assert_eq!(done.total, Some(torrent.files[0].1.len() as u64));
        assert_eq!(std::fs::read(&place).unwrap(), content);
    }
    // Another file is no matter.
    core.set_files(id, want(2)).await.unwrap();
    completed(&core, id).await;
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&downloads), ["Mine/two.bin"]);
    assert_eq!(std::fs::read(&place).unwrap(), b"mine");
    core.shutdown().await.unwrap();
    std::fs::remove_dir_all(downloads.join("Mine")).unwrap();

    // The very file: it is taken as it is, and stays the user's. The pieces
    // it shares with the others are there, or nobody could tell.
    let (core, id) = start(&[0, 2]).await;
    std::fs::write(&place, right).unwrap();
    let sent = seeder.uploaded().await;
    core.set_files(id, want(1)).await.unwrap();
    let done = completed(&core, id).await;
    let size = torrent.length();
    assert_eq!((done.total, done.downloaded), (Some(size), size));
    let sent = seeder.uploaded().await - sent;
    assert_eq!(sent, 0, "all of it was there");
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&downloads), ["Mine/two.bin"]);
    assert_eq!(std::fs::read(&place).unwrap(), *right);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_came_while_the_torrent_was_paused_stays() {
    let dir = temp_dir("torrent-late");
    let names = [("a", 400_000), ("b", 900_000), ("c", 300_000)];
    let torrent = Torrent::new("Late", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(400 * 1024);
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let magnet = torrent.magnet(seeder.address);
    let id = core.add(asking(magnet)).await.unwrap();
    offered(&core, id).await;
    core.choose(id, files(&[1])).await.unwrap();
    wait_for(&core, id, "some of it", |j| j.downloaded > 0).await;
    // One is chosen while it runs, and another while it does not.
    let mine = downloads.join("Late/c");
    std::fs::write(&mine, "mine").unwrap();
    let normal = FilePriority::Normal;
    assert!(core.set_files(id, vec![(2, normal)]).await.is_err());
    assert_eq!(job(&core, id).await.state, JobState::Downloading);
    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    std::fs::remove_file(&mine).unwrap();
    let before = job(&core, id).await;
    assert_eq!(before.total, Some(900_000));
    core.set_files(id, vec![(2, normal)]).await.unwrap();
    let more = job(&core, id).await;
    // The pieces at its ends are partly another's, so it is no exact sum.
    let missing = |j: &allmedia_core::JobView| j.total.unwrap() - j.downloaded;
    assert_eq!(more.total, Some(1_200_000));
    let anew = missing(&more) - missing(&before);
    assert!(anew.abs_diff(300_000) <= 2 * PIECE as u64, "{anew}");
    std::fs::write(&mine, "mine").unwrap();
    core.resume(id).await.unwrap();
    let (failed, words) = wait_for_failure(&core, id).await;
    assert!(failed.downloaded > 0 && words.contains("Late"), "{words}");
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&downloads), ["Late/c"]);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// Puts a file there as a download from elsewhere does: it is another file,
/// and not other bytes in the one that was there.
fn put(dir: &Path, path: &Path, content: &[u8]) {
    let new = dir.join("new");
    std::fs::write(&new, content).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::rename(new, path).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_before_the_torrent_has_made_its_own_is_not_deleted() {
    let dir = temp_dir("torrent-first");
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let film = Torrent::single("Film.mkv", 200_000);
    let folder = three("Season");
    for torrent in [&film, &folder] {
        let (path, right) = &torrent.files[0];
        let place = downloads.join(path);
        for (content, is_paused, delete_files) in [
            (&right[..], false, false),
            (b"mine", false, false),
            (right, true, false),
            (b"mine", true, false),
            (right, false, true),
            (b"mine", true, true),
        ] {
            // Nobody has it, so it stands there without a byte.
            let request = AddRequest::torrent(torrent.bytes());
            let id = core.add(request).await.unwrap();
            wait_for(&core, id, "it to run", is(JobState::Downloading)).await;
            put(&dir, &place, content);
            if is_paused {
                core.pause(id).await.unwrap();
                wait_for(&core, id, "the pause", is(JobState::Paused)).await;
            }
            removed(&core, &dir, id, delete_files).await;
            assert_eq!(files_in(&downloads).len(), 1);
            assert_eq!(std::fs::read(&place).unwrap(), content);
            std::fs::remove_file(&place).unwrap();
            let _ = std::fs::remove_dir(downloads.join("Season"));
        }
    }

    // The right one is what the torrent has looked for, and still the user's.
    let place = downloads.join("Film.mkv");
    let request = AddRequest::torrent(film.bytes());
    let id = core.add(request).await.unwrap();
    wait_for(&core, id, "it to run", is(JobState::Downloading)).await;
    put(&dir, &place, &film.files[0].1);
    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    core.resume(id).await.unwrap();
    completed(&core, id).await;
    removed(&core, &dir, id, true).await;
    assert_eq!(film.found_in(&downloads), [0]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_before_the_torrent_has_made_its_own_is_not_written_over() {
    let dir = temp_dir("torrent-second");
    let tracker = Tracker::new().await;
    // The last begins where a piece does, and is to come last.
    let names = [("a", 100_000), ("b", 30 * PIECE - 100_000), ("c", 300_000)];
    let torrent = Torrent::new("Second", &names, &[&tracker.link]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(400 * 1024);
    let mine = config.download_dir.join("Second/c");
    let mut core = Core::spawn(config.clone()).await.unwrap();
    let request = AddRequest::torrent(torrent.bytes());
    let id = core.add(request).await.unwrap();
    wait_for(&core, id, "it to run", is(JobState::Downloading)).await;
    let refused = async |core: &CoreHandle| {
        let (failed, words) = wait_for_failure(core, id).await;
        assert!(words.contains("there is a file"), "{words}");
        assert!(words.contains("Second"), "{words}");
        assert_eq!(std::fs::read(&mine).unwrap(), b"thirteen byte");
        failed
    };

    // Between two runs of one core, and of two.
    put(&dir, &mine, b"thirteen byte");
    core.pause(id).await.unwrap();
    wait_for(&core, id, "the pause", is(JobState::Paused)).await;
    tracker.names(seeder.address);
    for is_restarted in [false, true] {
        if is_restarted {
            core.shutdown().await.unwrap();
            core = Core::spawn(config.clone()).await.unwrap();
        }
        core.resume(id).await.unwrap();
        assert_eq!(refused(&core).await.downloaded, 0);
    }

    // While it runs, and has others to write first.
    std::fs::remove_file(&mine).unwrap();
    let low = vec![(2, FilePriority::Low)];
    core.set_files(id, low).await.unwrap();
    core.resume(id).await.unwrap();
    let some = 3 * PIECE as u64;
    wait_for(&core, id, "some of it", |j| j.downloaded >= some).await;
    put(&dir, &mine, b"thirteen byte");
    assert!(refused(&core).await.downloaded > 0);

    // Without that file it goes on, and removal takes only its own.
    let skip = vec![(2, FilePriority::Skip)];
    core.set_files(id, skip).await.unwrap();
    core.resume(id).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in_part(&config.download_dir), [0, 1]);
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&config.download_dir), ["Second/c"]);
    assert_eq!(std::fs::read(&mine).unwrap(), b"thirteen byte");
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_takes_the_place_of_an_unfinished_one_stays() {
    let dir = temp_dir("torrent-swapped");
    let torrent = Torrent::single("Film.mkv", 2_000_000);
    let seeder = Seeder::new(&dir, &torrent).await;
    let right = &torrent.files[0].1;
    for (kind, is_paused, delete_files) in [
        (Kind::Right, false, false),
        (Kind::Edited, false, false),
        (Kind::Mine, false, false),
        (Kind::Right, true, false),
        (Kind::Edited, true, true),
        (Kind::Mine, true, true),
        (Kind::Mine, false, true),
    ] {
        let (config, core, id) = begun(&dir, &torrent, &seeder).await;
        let place = config.download_dir.join("Film.mkv");
        assert!(place.exists());
        if is_paused {
            core.pause(id).await.unwrap();
            wait_for(&core, id, "the pause", is(JobState::Paused)).await;
        }
        let content = &kind.content(&core, id, right).await;
        put(&dir, &place, content);
        if is_paused && kind != Kind::Right {
            core.resume(id).await.unwrap();
            let (_, words) = wait_for_failure(&core, id).await;
            assert!(words.contains("there is a file"), "{words}");
        }
        removed(&core, &dir, id, delete_files).await;
        assert_eq!(std::fs::read(&place).unwrap(), *content);
        core.shutdown().await.unwrap();
        std::fs::remove_file(&place).unwrap();
    }
    seeder.core.shutdown().await.unwrap();
}

/// What the user puts at the place of a file.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Right,
    /// The right one, but for a byte that the torrent does not have yet.
    Edited,
    Mine,
    /// Longer than the right one, and nothing of that.
    Longer,
}

impl Kind {
    async fn content(self, core: &CoreHandle, id: JobId, right: &[u8]) -> Vec<u8> {
        let mut content = right.to_vec();
        match self {
            Self::Right => {}
            Self::Edited => {
                let there = core.torrent(id).await.unwrap().ranges;
                let is_there = |at: &usize| {
                    let at = *at as u64;
                    there
                        .iter()
                        .any(|range| range.start <= at && at < range.end)
                };
                let pieces = (0..right.len()).step_by(PIECE);
                let missing = pieces.rev().find(|at| !is_there(at)).unwrap();
                content[missing] ^= 1;
            }
            Self::Mine => content = b"mine".repeat(right.len() / 5),
            Self::Longer => content = b"mine".repeat(right.len() / 3),
        }
        content
    }
}

/// Another core with the data of one that was cut off.
async fn started_again(config: &allmedia_core::CoreConfig) -> CoreHandle {
    loop {
        // The one before may take a moment to let go of the database.
        match Core::spawn(config.clone()).await {
            Err(e) if e.is_in_use() => tokio::time::sleep(Duration::from_millis(20)).await,
            started => return started.unwrap(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_takes_the_place_of_an_unfinished_one_after_a_crash_stays() {
    let dir = temp_dir("torrent-crashed");
    let torrent = Torrent::single("Film.mkv", 2_000_000);
    let seeder = Seeder::new(&dir, &torrent).await;
    let right = &torrent.files[0].1;
    for (kind, goes_on) in [
        (Kind::Mine, true),
        (Kind::Edited, true),
        (Kind::Right, true),
        (Kind::Mine, false),
        (Kind::Edited, false),
    ] {
        let (mut config, core, id) = begun(&dir, &torrent, &seeder).await;
        let place = config.download_dir.join("Film.mkv");
        let content = kind.content(&core, id, right).await;
        drop(core);
        put(&dir, &place, &content);
        config.resume_on_start = goes_on;
        let core = started_again(&config).await;
        if goes_on && kind == Kind::Right {
            completed(&core, id).await;
        } else if goes_on {
            let (_, words) = wait_for_failure(&core, id).await;
            assert!(words.contains("there is a file"), "{words}");
        }
        removed(&core, &dir, id, true).await;
        assert_eq!(std::fs::read(&place).unwrap(), content);
        core.shutdown().await.unwrap();
        std::fs::remove_file(&place).unwrap();
    }

    // Without that it is the torrent's own, and goes with it.
    let (mut config, core, id) = begun(&dir, &torrent, &seeder).await;
    drop(core);
    config.resume_on_start = false;
    let core = started_again(&config).await;
    removed(&core, &dir, id, true).await;
    assert_eq!(files_in(&config.download_dir), [""; 0]);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// One that is cut off in the middle: in its first seconds, or after a state
/// was saved and more has come.
async fn cut_off(
    dir: &Path,
    torrent: &Torrent,
    seeder: &Seeder,
    has_state: bool,
) -> (allmedia_core::CoreConfig, CoreHandle, JobId) {
    let (config, core, id) = begun(dir, torrent, seeder).await;
    if has_state {
        core.pause(id).await.unwrap();
        let paused = wait_for(&core, id, "the pause", is(JobState::Paused)).await;
        core.resume(id).await.unwrap();
        let more = paused.downloaded + 2 * PIECE as u64;
        wait_for(&core, id, "more of it", |j| j.downloaded >= more).await;
    }
    let state = dir.join(format!("other/torrents/{id}.resume"));
    assert_eq!(state.exists(), has_state);
    (config, core, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_into_an_unfinished_file_after_a_crash_stays() {
    let dir = temp_dir("torrent-written-over");
    let torrent = Torrent::single("Film.mkv", 2_000_000);
    let seeder = Seeder::new(&dir, &torrent).await;
    let right = &torrent.files[0].1;
    for has_state in [false, true] {
        for kind in [Kind::Edited, Kind::Mine, Kind::Longer] {
            for goes_on in [true, false] {
                let (mut config, core, id) = cut_off(&dir, &torrent, &seeder, has_state).await;
                let place = config.download_dir.join("Film.mkv");
                let content = kind.content(&core, id, right).await;
                drop(core);
                // Once that one has let go of its files.
                config.resume_on_start = false;
                let core = started_again(&config).await;
                core.shutdown().await.unwrap();
                // Into the file that is there, as `cp` does.
                std::fs::write(&place, &content).unwrap();
                let core = started_again(&config).await;
                if goes_on {
                    core.resume(id).await.unwrap();
                    let (_, words) = wait_for_failure(&core, id).await;
                    assert!(words.contains("there is a file"), "{words}");
                    assert!(std::fs::read(&place).unwrap() == content);
                }
                removed(&core, &dir, id, true).await;
                assert!(std::fs::read(&place).unwrap() == content, "{kind:?}");
                core.shutdown().await.unwrap();
                std::fs::remove_file(&place).unwrap();
            }
        }
    }
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_was_cut_off_and_left_alone_goes_on_or_goes() {
    let dir = temp_dir("torrent-left-alone");
    let torrent = Torrent::single("Film.mkv", 2_000_000);
    let seeder = Seeder::new(&dir, &torrent).await;
    for has_state in [false, true] {
        let (config, core, id) = cut_off(&dir, &torrent, &seeder, has_state).await;
        let had = job(&core, id).await.downloaded;
        drop(core);
        let sent = seeder.uploaded().await;
        let core = started_again(&config).await;
        completed(&core, id).await;
        assert_eq!(torrent.found_in(&config.download_dir), [0]);
        let sent = seeder.uploaded().await - sent;
        assert!(sent <= torrent.length() - had, "{sent} with {had} there");
        removed(&core, &dir, id, true).await;
        assert_eq!(files_in(&config.download_dir), [""; 0]);
        core.shutdown().await.unwrap();

        // It has not run since. What there is of it is of use to nobody.
        for delete_files in [false, true] {
            let (mut config, core, id) = cut_off(&dir, &torrent, &seeder, has_state).await;
            assert!(config.download_dir.join("Film.mkv").exists());
            drop(core);
            config.resume_on_start = false;
            let core = started_again(&config).await;
            removed(&core, &dir, id, delete_files).await;
            assert_eq!(files_in(&config.download_dir), [""; 0], "{has_state}");
            core.shutdown().await.unwrap();
        }
    }
    seeder.core.shutdown().await.unwrap();
}

/// The way to a seeder on which no more than so many bytes come back to those
/// who are connected before it is opened: their download can't end, however slow
/// the test is.
struct HeldBack {
    address: SocketAddr,
    is_open: watch::Sender<bool>,
}

impl HeldBack {
    async fn after(bytes: usize, seeder: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (is_open, opens) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((peer, _)) = listener.accept().await {
                let is_held = !*opens.borrow();
                tokio::spawn(async move {
                    let seeder = TcpStream::connect(seeder).await?;
                    let (mut from_peer, mut to_peer) = peer.into_split();
                    let (from_seeder, mut to_seeder) = seeder.into_split();
                    let asked = tokio::io::copy(&mut from_peer, &mut to_seeder);
                    let given = async {
                        let mut first = from_seeder.take(bytes as u64);
                        tokio::io::copy(&mut first, &mut to_peer).await?;
                        if is_held {
                            return std::future::pending().await;
                        }
                        tokio::io::copy(&mut first.into_inner(), &mut to_peer).await
                    };
                    // Whoever goes first ends it for the other one.
                    tokio::select! {
                        ended = asked => ended,
                        ended = given => ended,
                    }
                });
            }
        });
        Self { address, is_open }
    }
}

/// How often a piece is read for them is counted where that is done.
#[tokio::test(flavor = "multi_thread")]
async fn many_small_files_in_one_piece_that_were_cut_off_go_on_or_go() {
    const FILES: usize = 256;
    const BLOCKS: usize = 24;
    let dir = temp_dir("torrent-many-cut-off");
    let names: Vec<String> = (0..FILES).map(|at| format!("{at}")).collect();
    let files: Vec<_> = names.iter().map(|name| (&**name, 4096)).collect();
    let torrent = Torrent::in_pieces(FILES * 4096, "Many", &files, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    for goes_on in [true, false] {
        // With what else is said the last block does not get through.
        let way = HeldBack::after(BLOCKS * 16 * 1024, seeder.address).await;
        let first = config.clone();
        let core = tokio::task::spawn_blocking(move || Core::start(first));
        let core = core.await.unwrap().unwrap();
        let magnet = torrent.magnet(way.address);
        let id = core.add(AddRequest::new(magnet)).await.unwrap();
        let there = || files_in(&downloads).len();
        // All that got through, four files for each block: the threads that
        // write would go on after the core is gone, which they do not when a
        // program is killed.
        let complete = || torrent.found_in_part(&downloads).len();
        wait_until("some of the files", || complete() == (BLOCKS - 1) * 4).await;
        drop(core);
        way.is_open.send_replace(true);
        config.resume_on_start = false;
        let core = started_again(&config).await;
        assert_eq!(there(), (BLOCKS - 1) * 4);
        // And at the worst moment: a file was just made, and there was no time
        // to note more than that it would be.
        if !downloads.join("Many/200").exists() {
            std::fs::write(downloads.join("Many/200"), b"").unwrap();
            let made = dir.join(format!("other/torrents/{id}.made"));
            let mut made = std::fs::File::options().append(true).open(made).unwrap();
            made.write_all(b"\n[200,\"making\"]\n").unwrap();
        }
        // Beside them, and at the place of one that is still to come or was
        // begun.
        let mine = [downloads.join("Many/mine"), downloads.join("Many/255")];
        std::fs::write(&mine[0], b"mine").unwrap();
        if goes_on {
            core.resume(id).await.unwrap();
            completed(&core, id).await;
            assert_eq!(torrent.found_in(&downloads).len(), FILES);
            removed(&core, &dir, id, true).await;
            assert_eq!(files_in(&downloads), ["Many/mine"]);
        } else {
            put(&dir, &mine[1], b"mine as well");
            removed(&core, &dir, id, true).await;
            assert_eq!(files_in(&downloads), ["Many/255", "Many/mine"]);
            assert_eq!(std::fs::read(&mine[1]).unwrap(), b"mine as well");
        }
        assert_eq!(std::fs::read(&mine[0]).unwrap(), b"mine");
        core.shutdown().await.unwrap();
        // With something in it the next one would get another folder.
        std::fs::remove_dir_all(downloads.join("Many")).unwrap();
    }
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn removal_leaves_what_the_user_has_done_to_a_finished_torrent() {
    let dir = temp_dir("torrent-finished");
    let torrent = three("Done");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let second = downloads.join("Done/two.bin");
    let right = &torrent.files[1].1;
    let replace = || put(&dir, &second, right);
    let edit = || drop(edited(&second));
    for (change, is_restarted, sends) in [
        // The same bytes, in a file of the user's own.
        (&replace as &dyn Fn(), true, true),
        (&replace, true, false),
        (&replace, false, true),
        (&edit, true, false),
        (&edit, false, true),
    ] {
        let mut config = config.clone();
        let mut core = Core::spawn(config.clone()).await.unwrap();
        let magnet = torrent.magnet(seeder.address);
        let id = core.add(AddRequest::new(magnet)).await.unwrap();
        completed(&core, id).await;
        if is_restarted {
            core.shutdown().await.unwrap();
        }
        change();
        let content = std::fs::read(&second).unwrap();
        if is_restarted {
            config.resume_on_start = sends;
            core = Core::spawn(config).await.unwrap();
        }
        if sends {
            wait_for(&core, id, "it to send", |j| facts(j).is_seeding()).await;
        }
        let removed = core.remove(id, true).await.unwrap();
        assert_eq!(removed.left, Some(second.clone()));
        assert_eq!(files_in(&downloads), ["Done/two.bin"]);
        assert!(std::fs::read(&second).unwrap() == content);
        core.shutdown().await.unwrap();
        std::fs::remove_dir_all(downloads.join("Done")).unwrap();
    }

    // As it was, all of it goes.
    let core = Core::spawn(config).await.unwrap();
    let magnet = torrent.magnet(seeder.address);
    let id = core.add(AddRequest::new(magnet)).await.unwrap();
    completed(&core, id).await;
    wait_for(&core, id, "it to send", |j| facts(j).is_seeding()).await;
    assert_eq!(core.remove(id, true).await.unwrap().left, None);
    assert_eq!(files_in(&downloads), [""; 0]);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_user_does_to_a_complete_file_before_a_crash_is_not_undone() {
    let dir = temp_dir("torrent-crashed-edited");
    let names = [("a", 100_000), ("b", 1_900_000)];
    let torrent = Torrent::new("Al", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let (config, core, id) = begun(&dir, &torrent, &seeder).await;
    let first = config.download_dir.join("Al/a");
    let high = vec![(0, FilePriority::High)];
    core.set_files(id, high).await.unwrap();
    let is_there = async || {
        let details = core.torrent(id).await.unwrap();
        details.files[0].has == 100_000
    };
    while !is_there().await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(core);
    let mine = edited(&first);
    let core = started_again(&config).await;
    let (failed, words) = wait_for_failure(&core, id).await;
    assert_eq!(problem(&failed), TorrentProblem::DataDamaged);
    assert!(words.contains("Al/a"), "{words}");
    assert_eq!(std::fs::read(&first).unwrap(), mine);
    // Now they know.
    core.resume(id).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1]);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_file_is_mended_that_the_user_has_not_heard_of() {
    let dir = temp_dir("torrent-unheard");
    // The first ends where a piece does, so it can be the user's own.
    let names = [("a", 4 * PIECE), ("b", 100_000)];
    let torrent = Torrent::new("Al", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let [first, second] = ["Al/a", "Al/b"].map(|name| downloads.join(name));
    for (is_found, is_late) in [(true, false), (true, true), (false, true)] {
        let core = Core::spawn(config.clone()).await.unwrap();
        if is_found {
            put(&dir, &first, &torrent.files[0].1);
        }
        let request = asking(torrent.magnet(seeder.address));
        let id = core.add(request).await.unwrap();
        offered(&core, id).await;
        core.choose(id, files(&[0])).await.unwrap();
        completed(&core, id).await;
        let more = vec![(1, FilePriority::Normal)];
        core.set_files(id, more).await.unwrap();
        let both = |j: &allmedia_core::JobView| {
            j.state == JobState::Completed && facts(j).files == Some((2, 2))
        };
        wait_for(&core, id, "both", both).await;
        core.shutdown().await.unwrap();

        // Both are changed, but nobody says so of the second: the first is in
        // the way before, or the second was changed later.
        let mine = edited(&first);
        let mut other = (!is_late).then(|| edited(&second));
        let core = Core::spawn(config.clone()).await.unwrap();
        let (_, words) = wait_for_failure(&core, id).await;
        assert!(words.contains("Al/a") && !words.contains("Al/b"), "{words}");
        let other = other.take().unwrap_or_else(|| edited(&second));
        let skip = vec![(0, FilePriority::Skip)];
        core.set_files(id, skip).await.unwrap();
        core.resume(id).await.unwrap();
        let (_, words) = wait_for_failure(&core, id).await;
        assert!(words.contains("Al/b") && !words.contains("Al/a"), "{words}");
        assert_eq!(std::fs::read(&first).unwrap(), mine);
        assert_eq!(std::fs::read(&second).unwrap(), other);

        core.resume(id).await.unwrap();
        completed(&core, id).await;
        assert_eq!(std::fs::read(&first).unwrap(), mine);
        assert_eq!(std::fs::read(&second).unwrap(), torrent.files[1].1);
        core.remove(id, false).await.unwrap();
        core.shutdown().await.unwrap();
        std::fs::remove_dir_all(downloads.join("Al")).unwrap();
    }
    seeder.core.shutdown().await.unwrap();
}

/// Changes a byte of a file and adds some, as a program does that writes tags,
/// and gives what is in it now.
fn edited(path: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(path).unwrap();
    bytes[70_000] ^= 1;
    bytes.extend(b"TAG");
    std::fs::write(path, &bytes).unwrap();
    bytes
}

#[tokio::test(flavor = "multi_thread")]
async fn one_more_file_does_not_undo_what_the_user_has_changed() {
    let dir = temp_dir("torrent-edited");
    // Each shares a piece with the next.
    let names = [("a", 100_000), ("b", 100_000), ("c", 100_000)];
    let torrent = Torrent::new("Al", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let (first, third) = (downloads.join("Al/a"), downloads.join("Al/c"));
    // The files are the user's own, or the torrent has made them.
    for (is_found, is_restarted) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut core = Core::spawn(config.clone()).await.unwrap();
        if is_found {
            torrent.save(&downloads);
            // The last byte of the first is in a piece with the second.
            std::fs::remove_file(&third).unwrap();
        }
        let request = asking(torrent.magnet(seeder.address));
        let id = core.add(request).await.unwrap();
        offered(&core, id).await;
        core.choose(id, files(&[0])).await.unwrap();
        completed(&core, id).await;
        assert!(first.exists(), "in no other folder");

        let mine = edited(&first);
        let more = vec![(2, FilePriority::Normal)];
        let refused = core.set_files(id, more.clone()).await;
        let Err(CoreError::Failed(failure)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(failure.facts.torrent, Some(TorrentProblem::DataDamaged));
        assert!(failure.to_string().contains("Al/a"), "{failure}");
        let after = job(&core, id).await;
        assert_eq!(after.state, JobState::Completed);
        assert_eq!(facts(&after).files, Some((1, 3)), "nothing has changed");

        if is_restarted {
            // It would be sent, and is not what the others want.
            core.shutdown().await.unwrap();
            core = Core::spawn(config.clone()).await.unwrap();
            let (failed, words) = wait_for_failure(&core, id).await;
            assert_eq!(problem(&failed), TorrentProblem::DataDamaged);
            assert!(words.contains("Al/a"), "{words}");
            assert_eq!(std::fs::read(&first).unwrap(), mine);
            core.resume(id).await.unwrap();
            if is_found {
                // Trying again is no leave to write to a file of the user's.
                let (_, words) = wait_for_failure(&core, id).await;
                assert!(words.contains("Al/a"), "{words}");
                assert_eq!(std::fs::read(&first).unwrap(), mine);
            } else {
                completed(&core, id).await;
                assert_eq!(std::fs::read(&first).unwrap(), torrent.files[0].1);
            }
        }
        if !is_restarted || is_found {
            // Without that file there is nothing against it.
            assert_eq!(std::fs::read(&first).unwrap(), mine);
            let without = vec![(0, FilePriority::Skip), (2, FilePriority::Normal)];
            core.set_files(id, without).await.unwrap();
            if is_restarted {
                core.resume(id).await.unwrap();
            }
            completed(&core, id).await;
            assert_eq!(std::fs::read(&third).unwrap(), torrent.files[2].1);
            assert_eq!(std::fs::read(&first).unwrap(), mine);
        }
        core.remove(id, false).await.unwrap();
        core.shutdown().await.unwrap();
        std::fs::remove_dir_all(downloads.join("Al")).unwrap();
    }
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_with_another_time_is_still_the_same() {
    let dir = temp_dir("torrent-touched");
    let torrent = three("Touched");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let core = Core::spawn(config.clone()).await.unwrap();
    let request = asking(torrent.magnet(seeder.address));
    let id = core.add(request).await.unwrap();
    offered(&core, id).await;
    core.choose(id, files(&[0, 1])).await.unwrap();
    completed(&core, id).await;
    let first = config.download_dir.join(&torrent.files[0].0);
    let later = std::time::SystemTime::now() + Duration::from_secs(9);
    let file = std::fs::File::options().write(true).open(first).unwrap();
    file.set_modified(later).unwrap();
    let more = vec![(2, FilePriority::Normal)];
    core.set_files(id, more).await.unwrap();
    let all = |j: &allmedia_core::JobView| {
        j.state == JobState::Completed && facts(j).files == Some((3, 3))
    };
    wait_for(&core, id, "all of it", all).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1, 2]);
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// So slow that whoever has it wants more for longer than the test takes.
#[derive(Debug)]
struct Crawl;

impl Throttle for Crawl {
    fn take(&self, _: u64) -> Taken<'_> {
        Box::pin(tokio::time::sleep(Duration::from_millis(250)))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_magnet_link_that_waited_for_the_choice_has_the_upload_slots() {
    let dir = temp_dir("torrent-slots");
    let torrent = Torrent::new("Slots", &[("a", 8 << 20)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let core = Core::spawn(torrent_config(&dir.join("other")))
        .await
        .unwrap();
    core.change_setting(Change::UploadSlots(6)).await.unwrap();
    let id = core
        .add(asking(torrent.magnet(seeder.address)))
        .await
        .unwrap();
    offered(&core, id).await;
    core.choose(id, files(&[0])).await.unwrap();
    completed(&core, id).await;
    seeder.core.shutdown().await.unwrap();

    // One more than would have a turn at once if nobody had said anything.
    let address = core.torrent(id).await.unwrap().listens_at.unwrap();
    let mut takers = Vec::new();
    for _ in 0..6 {
        let mut config = SessionConfig::new(Net::new(&NetConfig::default()).unwrap());
        config.listen = "127.0.0.1:0".parse().unwrap();
        config.dht = None;
        let session = Session::start(config).await.unwrap();
        let storage = MemoryStorage::new(torrent.info(), Selection::all()).unwrap();
        let mut request = TorrentRequest::new(torrent.metainfo.clone(), Arc::new(storage));
        request.peers.push(address);
        request.down = Some(Arc::new(Crawl));
        session.add(request).unwrap();
        takers.push(session);
    }
    let all_at_once = async {
        loop {
            let peers = core.torrent(id).await.unwrap().peers;
            if peers.iter().filter(|peer| peer.is_served).count() == takers.len() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), all_at_once)
        .await
        .unwrap();
    for session in takers {
        session.stop().await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_waits_for_its_answer_over_a_restart() {
    let dir = temp_dir("torrent-question");
    let tracker = Tracker::new().await;
    let names = [("a", 100_000), ("b", 100_000)];
    let torrent = Torrent::new("Asked", &names, &[&tracker.link]);
    let seeder = Seeder::new(&dir, &torrent).await;
    tracker.names(seeder.address);
    let config = torrent_config(&dir.join("other"));
    let core = Core::spawn(config.clone()).await.unwrap();
    let id = core
        .add(asking(torrent.metainfo.magnet().to_string()))
        .await
        .unwrap();
    let info = offered(&core, id).await;
    // Without the part that may say who somebody is.
    let site = tracker.link.strip_suffix("/announce").unwrap();
    assert_eq!(info.trackers, [site]);
    let refused = core.resume(id).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));
    let refused = core.set_files(id, vec![(0, FilePriority::Skip)]).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));
    core.shutdown().await.unwrap();
    drop(core);

    let core = Core::spawn(config.clone()).await.unwrap();
    assert_eq!(offered(&core, id).await, info);
    // A folder of its own choice, and whatever is best, as one that knows
    // nothing of torrents answers.
    let elsewhere = dir.join("elsewhere");
    core.set_folder(id, elsewhere.clone()).await.unwrap();
    let best = Choice::Selector("b".into());
    core.choose(id, best).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&elsewhere), [0, 1]);
    assert_eq!(files_in(&config.download_dir), [""; 0]);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn files_can_be_chosen_again_while_it_runs_and_after() {
    let dir = temp_dir("torrent-files");
    let names = [("a", 400_000), ("b", 900_000), ("c", 300_000)];
    let torrent = Torrent::new("Again", &names, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("other"));
    config.speed_limit = Some(400 * 1024);
    let downloads = config.download_dir.clone();
    let core = Core::spawn(config).await.unwrap();
    let id = core
        .add(asking(torrent.magnet(seeder.address)))
        .await
        .unwrap();
    offered(&core, id).await;
    core.choose(id, files(&[0, 1])).await.unwrap();
    wait_for(&core, id, "some of it", |j| j.downloaded > 0).await;

    let changes = vec![(1, FilePriority::Skip), (0, FilePriority::High)];
    core.set_files(id, changes).await.unwrap();
    let details = core.torrent(id).await.unwrap();
    assert_eq!(details.info.name, "Again");
    assert_eq!(details.length, torrent.length());
    let priorities: Vec<_> = details.files.iter().map(|f| f.priority).collect();
    use FilePriority::{High, Skip};
    assert_eq!(priorities, [High, Skip, Skip]);
    let peers: Vec<_> = details
        .peers
        .iter()
        .map(|p| (p.address, p.percent))
        .collect();
    assert_eq!(peers, [(seeder.address, 100)]);
    for wrong in [vec![(0, Skip)], vec![(3, High)]] {
        let refused = core.set_files(id, wrong).await;
        assert!(matches!(refused, Err(CoreError::InvalidItems(_))));
    }
    core.set_sequential(id, true).await.unwrap();
    core.change_setting(Change::LimitDownload(Limit {
        on: false,
        kbs: 400,
    }))
    .await
    .unwrap();
    let done = completed(&core, id).await;
    assert_eq!((done.total, done.downloaded), (Some(400_000), 400_000));
    assert_eq!(facts(&done).files, Some((1, 3)));
    assert!(torrent.found_in_part(&downloads).contains(&0));

    // One more, after it was complete.
    let normal = FilePriority::Normal;
    core.set_files(id, vec![(2, normal)]).await.unwrap();
    assert_ne!(job(&core, id).await.state, JobState::Completed);
    let done = completed(&core, id).await;
    assert_eq!((done.total, done.downloaded), (Some(700_000), 700_000));
    assert_eq!(torrent.found_in_part(&downloads), [0, 2]);
    let details = core.torrent(id).await.unwrap();
    let has: Vec<u64> = details.files.iter().map(|f| f.has).collect();
    assert_eq!((has[0], has[2]), (400_000, 300_000));

    // One less: that is all of it as well.
    core.set_files(id, vec![(2, Skip)]).await.unwrap();
    let done = job(&core, id).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!((done.total, done.downloaded), (Some(400_000), 400_000));
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_can_be_paused() {
    let dir = temp_dir("torrent-seeding");
    let torrent = three("Sent");
    let mut seeder = Seeder::new(&dir, &torrent).await;
    let (core, id) = (seeder.core.clone(), seeder.id);
    let idle = |j: &allmedia_core::JobView| facts(j).stage == TorrentStage::Idle;
    let sends = |j: &allmedia_core::JobView| facts(j).is_seeding();

    core.pause(id).await.unwrap();
    let paused = wait_for(&core, id, "the pause", idle).await;
    assert_eq!(paused.state, JobState::Completed);
    assert!(facts(&paused).is_seeding_paused);
    assert!(matches!(
        core.pause(id).await,
        Err(CoreError::NotAllowed(_))
    ));
    core.resume(id).await.unwrap();
    let again = wait_for(&core, id, "it to go on", sends).await;
    assert!(!facts(&again).is_seeding_paused);
    let refused = core.resume(id).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));
    core.pause_all().await.unwrap();
    wait_for(&core, id, "the pause of all", idle).await;
    core.shutdown().await.unwrap();
    drop(core);

    // It is still paused after a restart, and sends when all go on.
    let mut config = torrent_config(&dir.join("seeder"));
    config.torrents.port = Some(seeder.address.port());
    let core = Core::spawn(config.clone()).await.unwrap();
    assert!(facts(&job(&core, id).await).is_seeding_paused);
    core.resume_all().await.unwrap();
    wait_for(&core, id, "it to go on", sends).await;
    seeder.core = core.clone();
    let other = Core::spawn(torrent_config(&dir.join("other")))
        .await
        .unwrap();
    let got = AddRequest::new(torrent.magnet(seeder.address));
    let got = other.add(got).await.unwrap();
    completed(&other, got).await;
    other.shutdown().await.unwrap();
    let sent = seeder.uploaded().await;
    assert_eq!(sent, torrent.length());

    // The limits in the settings count at once, and what was sent before a
    // restart counts too.
    core.shutdown().await.unwrap();
    drop((core, seeder));
    let core = Core::spawn(config.clone()).await.unwrap();
    wait_for(&core, id, "it to send by itself", sends).await;
    assert_eq!(facts(&job(&core, id).await).uploaded, sent);
    let half = RatioLimit {
        on: true,
        tenths: 5,
    };
    core.change_setting(Change::SeedRatio(half)).await.unwrap();
    let over = wait_for(&core, id, "enough", |j| facts(j).seeding_end.is_some()).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    core.resume(id).await.unwrap();
    wait_for(&core, id, "it to go on", sends).await;
    core.shutdown().await.unwrap();
    drop(core);

    // Files that have changed meanwhile are not sent.
    let file = config.download_dir.join(&torrent.files[0].0);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[0] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    let core = Core::spawn(config.clone()).await.unwrap();
    let (failed, _) = wait_for_failure(&core, id).await;
    assert_eq!(problem(&failed), TorrentProblem::DataDamaged);
    core.shutdown().await.unwrap();
    drop(core);

    // Trying again looks at them again. And files that are gone are no failure
    // of the download.
    torrent.save(&config.download_dir);
    let core = Core::spawn(config.clone()).await.unwrap();
    core.resume(id).await.unwrap();
    completed(&core, id).await;
    wait_for(&core, id, "it to send", sends).await;
    core.shutdown().await.unwrap();
    drop(core);
    std::fs::remove_dir_all(config.download_dir.join("Sent")).unwrap();
    let core = Core::spawn(config).await.unwrap();
    let over = wait_for(&core, id, "the end", |j| facts(j).seeding_end.is_some()).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::FilesGone));
    assert_eq!(over.state, JobState::Completed);
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_there_is_no_failure() {
    let dir = temp_dir("torrent-nobody");
    let (silent, refusing) = (Tracker::new().await, Tracker::new().await);
    refusing.refuses();
    let alone = Torrent::new("Alone", &[("a", 70_000)], &[&silent.link]);
    let refused = Torrent::new("Refused", &[("b", 70_000)], &[&refusing.link]);
    let mut config = torrent_config(&dir);
    config.torrents.no_peers_after = Duration::from_millis(100);
    config.torrents.details_patience = Duration::from_millis(300);
    let core = Core::spawn(config).await.unwrap();
    let add = async |torrent: &Torrent| {
        let request = AddRequest::torrent(torrent.bytes());
        core.add(request).await.unwrap()
    };
    let (alone, refused) = (add(&alone).await, add(&refused).await);
    for (id, trouble) in [
        (alone, TorrentTrouble::NoPeers),
        (refused, TorrentTrouble::TrackersRefused),
    ] {
        let says = |j: &allmedia_core::JobView| facts(j).trouble == Some(trouble);
        let job = wait_for(&core, id, "the trouble", says).await;
        assert_eq!(job.state, JobState::Downloading);
    }
    let details = core.torrent(refused).await.unwrap();
    let TorrentCondition::Refused(why) = &details.trackers[0].condition else {
        panic!("{:?}", details.trackers)
    };
    assert!(why.contains("not yours"), "{why}");

    // Only a link that nobody can explain comes to an end.
    let unknown = Torrent::new("Unknown", &[("c", 70_000)], &[]);
    let link = unknown.metainfo.magnet().to_string();
    let id = core.add(AddRequest::new(link)).await.unwrap();
    let (failed, _) = wait_for_failure(&core, id).await;
    assert_eq!(problem(&failed), TorrentProblem::NoDetails);
    assert_eq!(failed.name, "Unknown");
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_port_is_chosen_once() {
    let dir = temp_dir("torrent-port");
    let torrent = three("Port");
    let mut config = torrent_config(&dir);
    config.torrents.port = None;
    let core = Core::spawn(config.clone()).await.unwrap();
    assert_eq!(core.settings().await.unwrap().torrent_port, None);
    let id = core
        .add(AddRequest::torrent(torrent.bytes()))
        .await
        .unwrap();
    let runs = |j: &allmedia_core::JobView| j.state == JobState::Downloading;
    wait_for(&core, id, "it to run", runs).await;
    let port = core.settings().await.unwrap().torrent_port.unwrap();
    let address = core.torrent(id).await.unwrap().listens_at.unwrap();
    assert_eq!((address.port(), address.ip().is_loopback()), (port, true));
    assert_eq!(core.conditions().await.unwrap().taken_port, None);
    core.shutdown().await.unwrap();
    drop(core);

    // Somebody else has it now: any other does for this run.
    let taken = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    let core = Core::spawn(config).await.unwrap();
    wait_for(&core, id, "it to run", runs).await;
    assert_eq!(core.settings().await.unwrap().torrent_port, Some(port));
    let address = core.torrent(id).await.unwrap().listens_at.unwrap();
    assert_ne!(address.port(), port);
    // Whoever shows the settings is told of both.
    let told = core.conditions().await.unwrap().taken_port.unwrap();
    assert_eq!((told.wanted, told.used), (port, address.port()));
    assert!(told.is_in_use);
    core.shutdown().await.unwrap();
    drop(taken);
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_are_there_are_not_written_over() {
    let dir = temp_dir("torrent-there");
    let torrent = three("There");
    let seeder = Seeder::new(&dir, &torrent).await;
    let config = torrent_config(&dir.join("other"));
    let downloads = config.download_dir.clone();
    let mine = downloads.join("There/one.bin");
    std::fs::create_dir_all(downloads.join("There")).unwrap();
    std::fs::write(&mine, "mine").unwrap();
    let core = Core::spawn(config).await.unwrap();
    let id = core
        .add(AddRequest::new(torrent.magnet(seeder.address)))
        .await
        .unwrap();
    completed(&core, id).await;
    assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
    assert_eq!(torrent.found_in(&downloads.join("There (1)")), [0, 1, 2]);
    core.remove(id, true).await.unwrap();
    let gone = || !downloads.join("There (1)").exists();
    wait_until("the removal", gone).await;
    assert_eq!(files_in(&downloads), ["There/one.bin"]);
    core.shutdown().await.unwrap();
}

/// Something that never ends when it is read, and not even opens.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_pipe_is_no_torrent_file_and_holds_up_nobody() {
    let dir = temp_dir("torrent-pipe");
    let pipe = dir.join("a.torrent");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let core = Core::spawn(torrent_config(&dir)).await.unwrap();
    let from = |path: &Path| AddRequest::torrent(TorrentFile::Path(path.to_owned()));
    let good = three("Good");
    let file = dir.join("good.torrent");
    std::fs::write(&file, good.metainfo.to_bytes()).unwrap();
    let paused = |path| AddRequest {
        paused: true,
        ..from(path)
    };

    let (refused, jobs, batch) = tokio::join!(
        core.add(from(&pipe)),
        core.list(),
        core.add_many(vec![from(&pipe), from(&dir), paused(&file)]),
    );
    assert!(jobs.unwrap().len() <= 1);
    let batch = batch.unwrap().jobs;
    assert!(batch[2].is_ok());
    for refused in [&refused, &batch[0], &batch[1]] {
        let Err(CoreError::Failed(why)) = refused else {
            panic!("{refused:?}")
        };
        assert_eq!(why.facts.torrent, Some(TorrentProblem::Unreadable));
        assert!(why.to_string().contains("not a file"), "{why}");
    }
    core.shutdown().await.unwrap();
}
