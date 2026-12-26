//! Some files of a torrent only.

use allmedia_torrent::picker::Priority;
use allmedia_torrent::session::{Error, TorrentState};

use crate::storage_support::{Folder, Torrent};
use crate::support::*;

const SKIP: Priority = Priority::Skip;
const NORMAL: Priority = Priority::Normal;

/// Four files that share pieces of 32 KiB.
fn four() -> Torrent {
    let files = [
        ("a", 100 * KIB),
        ("b", 150 * KIB),
        ("c", 90 * KIB + 1),
        ("d", 40 * KIB),
    ];
    Torrent::new("four", 32 * KIB, &files)
}

/// The names of the files that are there, without those that hold the
/// neighbours' bytes.
fn names(folder: &Folder) -> Vec<String> {
    let mut names = folder.files();
    names.retain(|name| !name.ends_with(".parts"));
    names
}

#[tokio::test]
async fn only_what_was_chosen() {
    let torrent = four();
    let (giver, given, _folder) = seed(&torrent, |_| {}).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    request.files = vec![SKIP, NORMAL, SKIP, SKIP];
    let taken = taker.add(request).unwrap();
    downloaded(&taken).await;
    let stats = until(&taken, "seeding", |stats| {
        matches!(stats.state, TorrentState::Seeding)
    })
    .await;
    assert_eq!(names(&folder), ["four/b"]);
    // 100 KiB to 250 KiB are the pieces 3 to 7.
    assert_eq!(stats.pieces_have, 5);
    assert_eq!(
        (stats.bytes_have, stats.bytes_wanted),
        (5 * 32 * 1024, 5 * 32 * 1024)
    );
    assert_eq!(stats.downloaded, stats.bytes_wanted);

    // One more: only what is missing comes, and at once.
    taken
        .set_files(vec![SKIP, NORMAL, SKIP, NORMAL])
        .await
        .unwrap();
    assert!(!taken.stats().is_complete);
    downloaded(&taken).await;
    assert_eq!(names(&folder), ["four/b", "four/d"]);
    // And all.
    taken.set_files(vec![NORMAL; 4]).await.unwrap();
    downloaded(&taken).await;
    let total = torrent.data.len() as u64;
    assert_eq!(taken.stats().downloaded, total);
    until(&given, "all sent", |stats| stats.uploaded == total).await;

    let wrong = taken.set_files(vec![NORMAL; 3]).await;
    assert!(matches!(wrong, Err(Error::Picker(_))), "{wrong:?}");
    stop([giver, taker]).await;
    for (file, data) in torrent.files.iter().enumerate() {
        let path = folder.root().join(torrent.info.safe_path(file).unwrap());
        assert!(std::fs::read(path).unwrap() == *data);
    }
}

#[tokio::test]
async fn the_choice_changes_all_the_time() {
    let torrent = Torrent::new(
        "many",
        32 * KIB,
        &[
            ("a", 1500 * KIB),
            ("b", 700 * KIB),
            ("c", 1900 * KIB),
            ("d", 5),
        ],
    );
    let (giver, _, _folder) = seed(&torrent, |request| request.up = rate(4 * 1024 * KIB)).await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    let taken = taker.add(request).unwrap();
    let mut random = crate::common::Random::new(7);
    for _ in 0..60 {
        let priorities = [SKIP, Priority::Low, NORMAL, Priority::High];
        let files = (0..4).map(|_| *random.pick(&priorities)).collect();
        // Not always waiting for the answer.
        let handle = taken.clone();
        let change = tokio::spawn(async move { handle.set_files(files).await });
        if random.one_in(2) {
            change.await.unwrap().unwrap();
        }
        taken.set_sequential(random.one_in(2)).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(random.below(15) as u64)).await;
        assert!(!matches!(taken.stats().state, TorrentState::Failed(_)));
    }
    taken.set_files(vec![NORMAL; 4]).await.unwrap();
    downloaded(&taken).await;
    let stats = taken.stats();
    // What is asked for and then not wanted can come all the same.
    println!("{} of {} bytes wasted", stats.wasted, stats.downloaded);
    stop([giver, taker]).await;
    for (file, data) in torrent.files.iter().enumerate() {
        let path = folder.root().join(torrent.info.safe_path(file).unwrap());
        assert!(std::fs::read(path).unwrap() == *data);
    }
}

#[tokio::test]
async fn it_is_not_done_between_two_choices() {
    let torrent = four();
    let folder = Folder::new();
    let session = session().await;
    let mut request = request(&torrent, &folder);
    request.files = vec![NORMAL, SKIP, SKIP, SKIP];
    // It would end as soon as it is complete.
    request.seeding.ratio = Some(0.0);
    let handle = session.add(request).unwrap();
    until(&handle, "checked", |stats| stats.bytes_wanted > 0).await;
    let watch = tokio::spawn({
        let handle = handle.clone();
        async move { handle.downloaded().await }
    });
    // Nobody is there to download from, so it never is.
    for round in 0..100 {
        let mut files = vec![SKIP; 4];
        files[round % 4] = NORMAL;
        handle.set_files(files).await.unwrap();
        assert!(!handle.stats().is_complete);
    }
    assert!(!watch.is_finished());
    stop([session]).await;
    assert!(matches!(watch.await.unwrap(), Err(Error::Stopped)));
}

#[tokio::test]
async fn nothing_chosen_is_done_at_once() {
    let torrent = four();
    let folder = Folder::new();
    let session = session().await;
    let mut request = request(&torrent, &folder);
    request.files = vec![SKIP; 4];
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_eq!(handle.stats().bytes_wanted, 0);
    stop([session]).await;
    assert!(folder.files().is_empty());
}
