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
