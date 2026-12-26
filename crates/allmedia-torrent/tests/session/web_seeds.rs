//! Web seeds that do as they should.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use allmedia_torrent::picker::Priority;
use allmedia_torrent::session::{
    PeerSource, Session, SessionConfig, Taken, Throttle, TorrentHandle, TorrentRequest,
    TorrentState, WebSeedInfo, WebSeedState,
};
use allmedia_torrent::storage::{DiskStorage, Selection};
use tokio::sync::watch;
use tokio::time::{Instant, sleep};

use crate::storage_support::{Folder, Torrent};
use crate::support::{
    KIB, LIMIT, address, assert_no_tasks, assert_same, config, downloaded, metainfo_with, seed,
    stop, until,
};
use crate::web_server::{Does, WebServer};

/// A config that lets torrents use servers on this machine.
pub(crate) fn web_config() -> SessionConfig {
    let mut config = config();
    config.web_seeds.as_mut().unwrap().allow_local = true;
    config
}

/// The torrent with these web seeds, for this folder.
pub(crate) fn web_request(torrent: &Torrent, folder: &Folder, links: &[String]) -> TorrentRequest {
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    TorrentRequest::new(metainfo_with(torrent, &[], links), storage)
}

/// Waits until web seed `at` looks like this.
pub(crate) async fn until_web(
    handle: &TorrentHandle,
    at: usize,
    what: &str,
    is_so: impl Fn(&WebSeedInfo) -> bool,
) -> WebSeedInfo {
    let end = Instant::now() + LIMIT;
    loop {
        let info = handle.web_seeds().await.unwrap().swap_remove(at);
        if is_so(&info) {
            return info;
        }
        assert!(Instant::now() < end, "never {what}: {info:#?}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Lets a new session load the torrent from the server alone.
async fn load(torrent: &Torrent, server: &WebServer, path: &str, files: Vec<Priority>) -> Folder {
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let mut request = web_request(torrent, &folder, &[server.link(path)]);
    request.files = files;
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    let stats = handle.stats();
    assert_eq!((stats.peers, stats.wasted), (0, 0));
    let bytes: usize = server.ranges().iter().map(|(_, range)| range.len()).sum();
    let web = handle.web_seeds().await.unwrap().remove(0);
    assert_eq!(web.downloaded, bytes as u64);
    assert_eq!(web.state, WebSeedState::Waiting);
    timeout_stop(session).await;
    folder
}

/// Stops a session beside a server that goes on.
async fn timeout_stop(session: Session) {
    tokio::time::timeout(LIMIT, session.stop()).await.unwrap();
    assert_no_tasks(1).await;
}

#[tokio::test]
async fn one_file_comes_from_a_web_seed_alone() {
    let torrent = Torrent::single("some file.bin", 32 * KIB, 3_000 * KIB + 77);
    let server = WebServer::good(&torrent).await;
    let folder = load(&torrent, &server, "/", vec![]).await;
    assert_same(&torrent, &folder);
    // One request brings many pieces, and no byte came twice.
    let ranges = server.ranges();
    assert!(ranges.len() <= 5, "{ranges:?}");
    let mut end = 0;
    for (path, range) in ranges {
        assert_eq!((path.as_str(), range.start), ("/some file.bin", end));
        end = range.end;
    }
    assert_eq!(end, torrent.data.len());
}

#[tokio::test]
async fn several_files_come_from_where_their_names_say() {
    let torrent = Torrent::new(
        "50% & more?",
        32 * KIB,
        &[
            ("ä ö/#1+1=2;[x].txt", 70 * KIB + 1),
            ("ä ö/empty", 0),
            ("x.pad", 26 * KIB - 1),
            ("文/a b/%41", 5),
            ("last", 100 * KIB),
        ],
    );
    let server = WebServer::good(&torrent).await;
    // Without a slash at the end this is a folder all the same.
    let folder = load(&torrent, &server, "", vec![]).await;
    assert_same(&torrent, &folder);
    let ranges = server.ranges();
    let paths: Vec<&str> = ranges.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/50% & more?/last",
            "/50% & more?/ä ö/#1+1=2;[x].txt",
            "/50% & more?/文/a b/%41",
        ]
    );
}

#[tokio::test]
async fn nothing_is_asked_for_of_files_that_are_not_wanted() {
    let files = [
        ("a", 96 * KIB),
        ("b", 64 * KIB + 9),
        ("b.pad", 32 * KIB - 9),
        ("c", 40 * KIB),
    ];
    let torrent = Torrent::new("t", 32 * KIB, &files);
    let server = WebServer::good(&torrent).await;
    let mut wanted = vec![Priority::Skip; 4];
    wanted[1] = Priority::Normal;
    let folder = load(&torrent, &server, "/", wanted).await;
    assert_eq!(server.ranges(), [("/t/b".to_owned(), 0..64 * KIB + 9)]);
    let found = folder.everything().remove("root/t/b").flatten();
    assert!(found.as_ref() == Some(&torrent.files[1]));
}

#[tokio::test]
async fn a_piece_that_two_files_share_costs_the_bytes_it_needs_of_the_other() {
    let files = [("a", 40 * KIB), ("b", 24 * KIB + 100), ("c", 90 * KIB)];
    let torrent = Torrent::new("t", 32 * KIB, &files);
    let server = WebServer::good(&torrent).await;
    let wanted = vec![Priority::Skip, Priority::Normal, Priority::Skip];
    load(&torrent, &server, "/", wanted).await;
    // Pieces 1 and 2, of which each has something else as well.
    assert_eq!(
        server.ranges(),
        [
            ("/t/a".to_owned(), 32 * KIB..40 * KIB),
            ("/t/b".to_owned(), 0..24 * KIB + 100),
            ("/t/c".to_owned(), 0..32 * KIB - 100),
        ]
    );
}

#[tokio::test]
async fn a_file_that_is_no_longer_wanted_is_not_asked_for_next() {
    let files = [("a", 64 * KIB), ("b", 64 * KIB), ("c", 64 * KIB)];
    let torrent = Torrent::new("t", 32 * KIB, &files);
    let (gate, opened) = watch::channel(false);
    let server = WebServer::of(&torrent, move |_, _| Does::Wait(opened.clone())).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let mut request = web_request(&torrent, &folder, &[server.link("/")]);
    request.sequential = true;
    let handle = session.add(request).unwrap();
    // All three are one run, of which the first file is under way.
    until_web(&handle, 0, "loading", |web| {
        web.state == WebSeedState::Loading
    })
    .await;
    let some = vec![Priority::Normal, Priority::Skip, Priority::Normal];
    handle.set_files(some).await.unwrap();
    gate.send_replace(true);
    downloaded(&handle).await;
    let ranges = server.ranges();
    assert_eq!(ranges.first().unwrap().0, "/t/a");
    assert!(ranges.iter().all(|(path, _)| path != "/t/b"), "{ranges:?}");
    server.stop();
    stop([session]).await;
}

#[tokio::test]
async fn peers_and_a_web_seed_share_the_work() {
    let torrent = Torrent::single("t", 64 * KIB, 4096 * KIB);
    let (gate, opened) = watch::channel(false);
    let server = WebServer::of(&torrent, move |_, _| Does::Wait(opened.clone())).await;
    let (seeder, seeding, _seeds) = seed(&torrent, |_| {}).await;

    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let request = web_request(&torrent, &folder, &[server.link("/t")]);
    let handle = session.add(request).unwrap();
    until_web(&handle, 0, "loading", |web| {
        web.state == WebSeedState::Loading
    })
    .await;
    handle
        .add_peers(PeerSource::Caller, [address(&seeder)])
        .await
        .unwrap();
    // The web seed holds back what it was asked for first. All else comes
    // from the peer meanwhile, and it is not asked for the rest.
    let run = server.ranges().remove(0).1.len() as u64;
    let all = torrent.data.len() as u64;
    until(&handle, "waiting for the web seed", |stats| {
        stats.bytes_have == all - run
    })
    .await;
    let from_peer = seeding.stats().uploaded;
    assert_eq!(from_peer, all - run);
    gate.send_replace(true);
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    let web = handle.web_seeds().await.unwrap().remove(0);
    assert_eq!((web.downloaded, server.asks().len()), (run, 1));
    let stats = handle.stats();
    assert_eq!((stats.downloaded, stats.wasted), (all, 0));
    server.stop();
    stop([session, seeder]).await;
}

#[tokio::test]
async fn a_web_seed_loads_beside_peers_that_give_little() {
    let torrent = Torrent::single("t", 64 * KIB, 2048 * KIB);
    let server = WebServer::good(&torrent).await;
    // It gives nothing at all, but is there.
    let (seeder, _, _seeds) = seed(&torrent, |request| request.upload_slots = 0).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let mut request = web_request(&torrent, &folder, &[server.link("/t")]);
    request.peers = vec![address(&seeder)];
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    server.stop();
    stop([session, seeder]).await;
}

#[tokio::test]
async fn no_more_than_four_web_seeds_are_asked_at_a_time() {
    let torrent = Torrent::single("t", 16 * KIB, 640 * KIB);
    let (gate, opened) = watch::channel(false);
    let server = WebServer::of(&torrent, move |_, _| Does::Wait(opened.clone())).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let links: Vec<String> = (0..7).map(|at| server.link(&format!("/t?{at}"))).collect();
    let handle = session.add(web_request(&torrent, &folder, &links)).unwrap();
    let end = Instant::now() + LIMIT;
    while server.asks().len() < 4 {
        assert!(Instant::now() < end, "{:?}", server.asks());
        sleep(Duration::from_millis(5)).await;
    }
    // A fifth one would be asked within a second.
    sleep(Duration::from_secs(1)).await;
    assert_eq!(server.asks().len(), 4);
    let is_loading = |web: &WebSeedInfo| web.state == WebSeedState::Loading;
    let all = handle.web_seeds().await.unwrap();
    assert_eq!(all.iter().filter(|web| is_loading(web)).count(), 4);
    gate.send_replace(true);
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    assert!(server.most_open() <= 4);
    server.stop();
    stop([session]).await;
}

/// A limit on a clock that the test turns.
#[derive(Debug, Default)]
struct FedLimit {
    /// Bytes that have been asked for, and that fit until now.
    state: Mutex<(u64, u64)>,
    changed: tokio::sync::Notify,
}

impl FedLimit {
    /// Time passes in which so many bytes fit.
    fn feed(&self, bytes: u64) {
        self.state.lock().unwrap().1 += bytes;
        self.changed.notify_waiters();
    }

    /// How many bytes have been let through.
    fn passed(&self) -> u64 {
        let (asked, fits) = *self.state.lock().unwrap();
        asked.min(fits)
    }
}

impl Throttle for FedLimit {
    fn take(&self, bytes: u64) -> Taken<'_> {
        let end = {
            let mut state = self.state.lock().unwrap();
            state.0 += bytes;
            state.0
        };
        Box::pin(async move {
            loop {
                let changed = self.changed.notified();
                if self.state.lock().unwrap().1 >= end {
                    return;
                }
                changed.await;
            }
        })
    }
}

#[tokio::test]
async fn the_limit_holds_for_a_web_seed_alone() {
    /// What fits into a second.
    const SECOND: u64 = 100 * KIB as u64;
    let torrent = Torrent::single("t", 32 * KIB, 640 * KIB);
    let server = WebServer::good(&torrent).await;
    let folder = Folder::new();
    let limit = Arc::new(FedLimit::default());
    let session = Session::start(web_config()).await.unwrap();
    let mut request = web_request(&torrent, &folder, &[server.link("/t")]);
    request.down = Some(limit.clone());
    let handle = session.add(request).unwrap();
    for second in 1..=6 {
        limit.feed(SECOND);
        // It takes what it may, but for a rest smaller than a step.
        let end = Instant::now() + LIMIT;
        while limit.state.lock().unwrap().0 <= second * SECOND {
            assert!(Instant::now() < end, "stuck in second {second}");
            sleep(Duration::from_millis(1)).await;
        }
        // Time for more, if it would come.
        sleep(Duration::from_millis(50)).await;
        assert!(limit.passed() <= second * SECOND);
        let web = handle.web_seeds().await.unwrap().remove(0);
        assert!(web.downloaded <= second * SECOND, "{web:?}");
        assert!(
            web.downloaded + 32 * KIB as u64 > second * SECOND,
            "{web:?}"
        );
        assert_eq!(web.state, WebSeedState::Loading);
    }
    limit.feed(SECOND);
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    server.stop();
    stop([session]).await;
}

#[tokio::test]
async fn a_pause_breaks_off_a_request_and_the_end_leaves_none() {
    let torrent = Torrent::single("t", 32 * KIB, 256 * KIB);
    let server = WebServer::of(&torrent, |number, _| match number {
        0 | 1 => Does::Nothing,
        _ => Does::Serve,
    })
    .await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let request = web_request(&torrent, &folder, &[server.link("/t")]);
    let handle = session.add(request.clone()).unwrap();
    let asked = async |many: usize| {
        let end = Instant::now() + LIMIT;
        while server.asks().len() < many {
            assert!(Instant::now() < end, "never asked");
            sleep(Duration::from_millis(5)).await;
        }
    };
    asked(1).await;
    handle.pause().await.unwrap();
    assert!(matches!(handle.stats().state, TorrentState::Paused));
    let web = handle.web_seeds().await.unwrap().remove(0);
    assert_eq!(web.state, WebSeedState::Waiting);
    handle.resume().await.unwrap();
    asked(2).await;
    // The second one is under way when the torrent ends.
    handle.stop().await.unwrap();
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    assert_eq!(server.asks().len(), 3);
    server.stop();
    stop([session]).await;
}

#[tokio::test]
async fn a_magnet_link_names_web_seeds_too() {
    let torrent = Torrent::new("t", 32 * KIB, &[("a b", 90 * KIB), ("c", 300 * KIB)]);
    let server = WebServer::good(&torrent).await;
    // The peer has the details and gives nothing else.
    let (seeder, _, _seeds) = seed(&torrent, |request| request.upload_slots = 0).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let info_hash = torrent.info.info_hash();
    let link = format!(
        "magnet:?xt=urn:btih:{info_hash}&x.pe={}&ws={}",
        address(&seeder),
        server.link("/")
    );
    let request = TorrentRequest::magnet_into(link.parse().unwrap(), folder.root());
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    let web = handle.web_seeds().await.unwrap().remove(0);
    assert_eq!(web.downloaded, torrent.data.len() as u64);
    server.stop();
    stop([session, seeder]).await;
}
