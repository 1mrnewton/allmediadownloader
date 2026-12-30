//! Speed, and when it is enough.

use std::time::Duration;

use allmedia_torrent::session::{Enough, SeedLimit, TorrentState};
use tokio::time::{Instant, sleep, timeout};

use crate::storage_support::{Folder, Torrent};
use crate::support::*;
use crate::swarm::album;

/// Downloads with a limit of 200 KiB/s on one of the two sides, and measures
/// ten seconds at a time until one stretch keeps to it within a fifth.
///
/// No stretch may be faster. One that is slower can be the fault of a busy
/// machine, so there are several.
async fn keeps_to_its_limit(is_down: bool) {
    let limit = 200.0 * 1024.0;
    let torrent = Torrent::single("film.mkv", 64 * KIB, 20 * 1024 * KIB);
    let (giver, _, _folder) = seed(&torrent, |request| {
        if !is_down {
            request.up = rate(200 * KIB);
        }
    })
    .await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    if is_down {
        request.down = rate(200 * KIB);
    }
    let taken = taker.add(request).unwrap();
    until(&taken, "started", |stats| stats.downloaded > 0).await;
    for stretch in 1.. {
        let (start, before) = (Instant::now(), taken.stats().downloaded);
        sleep(Duration::from_secs(10)).await;
        let stats = taken.stats();
        let speed = (stats.downloaded - before) as f64 / start.elapsed().as_secs_f64();
        let shown = stats.down_speed as f64;
        println!(
            "{:.1} KiB/s, shown as {:.1}",
            speed / 1024.0,
            shown / 1024.0
        );
        assert!(speed < 1.2 * limit, "{speed}");
        if speed > 0.8 * limit && (0.7..1.3).contains(&(shown / limit)) {
            break;
        }
        assert!(stretch < 5, "{stats:?}");
    }
    stop([giver, taker]).await;
}

#[tokio::test]
async fn a_download_keeps_to_its_limit() {
    keeps_to_its_limit(true).await;
}

#[tokio::test]
async fn an_upload_keeps_to_its_limit() {
    keeps_to_its_limit(false).await;
}

#[tokio::test]
async fn a_seed_that_has_given_enough_stops() {
    let torrent = album();
    let (giver, given, _folder) = seed(&torrent, |request| {
        request.seeding.ratio = Some(1.0);
    })
    .await;
    let folder = Folder::new();
    let taker = session().await;
    let mut request = request(&torrent, &folder);
    request.peers.push(address(&giver));
    request.seeding.time = Some(Duration::from_millis(600));
    let taken = taker.add(request).unwrap();
    downloaded(&taken).await;
    timeout(LIMIT, given.wait()).await.unwrap().unwrap();
    timeout(LIMIT, taken.wait()).await.unwrap().unwrap();
    for handle in [&given, &taken] {
        let stats = handle.stats();
        assert!(matches!(stats.state, TorrentState::Stopped));
        assert!(stats.is_complete);
        // The state is there although nobody has asked for the end.
        assert!(!handle.resume_state().await.unwrap().is_empty());
    }
    assert_eq!(given.stats().enough, Some(Enough::Ratio));
    assert_eq!(taken.stats().enough, Some(Enough::Time));
    assert_eq!(given.stats().uploaded, torrent.data.len() as u64);
    assert!(taken.stats().seeding >= Duration::from_millis(600));
    stop([giver, taker]).await;
    assert_same(&torrent, &folder);
}

#[tokio::test]
async fn the_limit_can_come_later() {
    let torrent = album();
    let (giver, given, _folder) = seed(&torrent, |_| {}).await;
    sleep(Duration::from_millis(300)).await;
    assert!(matches!(given.stats().state, TorrentState::Seeding));
    assert_eq!(given.stats().enough, None);
    let mut limit = SeedLimit::NONE;
    limit.ratio = Some(0.0);
    given.set_seed_limit(limit).await.unwrap();
    until(&given, "enough", |stats| stats.enough.is_some()).await;
    // Too late, whether it still hears this or not.
    let _ = given.set_seed_limit(SeedLimit::NONE).await;
    timeout(LIMIT, given.wait()).await.unwrap().unwrap();
    assert_eq!(given.stats().enough, Some(Enough::Ratio));
    stop([giver]).await;
}
