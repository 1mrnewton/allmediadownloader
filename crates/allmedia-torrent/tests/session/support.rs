//! Sessions on 127.0.0.1 and what they need.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use allmedia_net::{Net, NetConfig};
use allmedia_torrent::Metainfo;
use allmedia_torrent::bencode::Item;
use allmedia_torrent::session::{
    Session, SessionConfig, Taken, Throttle, TorrentHandle, TorrentRequest, TorrentStats,
};
use allmedia_torrent::storage::{DiskStorage, Selection};
use tokio::runtime::Handle;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::storage_support::{Folder, Torrent};

pub(crate) const KIB: usize = 1024;

/// More than any test needs on a busy machine.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);

/// A config for one machine, with little patience.
pub(crate) fn config() -> SessionConfig {
    let mut config = SessionConfig::new(Net::new(&NetConfig::default()).unwrap());
    config.listen = "127.0.0.1:0".parse().unwrap();
    config.dht = None;
    config.timing.connect = Duration::from_secs(5);
    config.timing.redial = Duration::from_millis(200);
    config
}

pub(crate) async fn session() -> Session {
    Session::start(config()).await.unwrap()
}

/// The torrent as a file would have it, with these trackers.
pub(crate) fn metainfo(torrent: &Torrent, trackers: &[String]) -> Metainfo {
    metainfo_with(torrent, trackers, &[])
}

/// The same with these web seeds.
pub(crate) fn metainfo_with(
    torrent: &Torrent,
    trackers: &[String],
    web_seeds: &[String],
) -> Metainfo {
    // The info dictionary has to stay as it is, byte for byte.
    let mut bytes = b"d".to_vec();
    if !trackers.is_empty() {
        let tier = |link: &String| Item::list([Item::from(link.as_str())]);
        bytes.extend(b"13:announce-list");
        bytes.extend(Item::list(trackers.iter().map(tier)).encode());
    }
    bytes.extend(b"4:info");
    bytes.extend(torrent.info.as_bytes());
    if !web_seeds.is_empty() {
        let links = web_seeds.iter().map(|link| Item::from(link.as_str()));
        bytes.extend(b"8:url-list");
        bytes.extend(Item::list(links).encode());
    }
    bytes.push(b'e');
    Metainfo::from_bytes(&bytes).unwrap()
}

/// All files of the torrent, below the download folder of `folder`.
pub(crate) fn request(torrent: &Torrent, folder: &Folder) -> TorrentRequest {
    request_with(torrent, folder, &[])
}

pub(crate) fn request_with(
    torrent: &Torrent,
    folder: &Folder,
    trackers: &[String],
) -> TorrentRequest {
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    TorrentRequest::new(metainfo(torrent, trackers), storage)
}

/// A session that has the whole torrent, and its folder.
pub(crate) async fn seed(
    torrent: &Torrent,
    change: impl FnOnce(&mut TorrentRequest),
) -> (Session, TorrentHandle, Folder) {
    let folder = Folder::new();
    torrent.save(&folder.root());
    let session = session().await;
    let mut request = request(torrent, &folder);
    change(&mut request);
    let handle = session.add(request).unwrap();
    until(&handle, "seeding", |stats| stats.is_complete).await;
    (session, handle, folder)
}

pub(crate) async fn downloaded(handle: &TorrentHandle) {
    let result = timeout(LIMIT, handle.downloaded()).await;
    result
        .unwrap_or_else(|_| panic!("too slow: {:#?}", handle.stats()))
        .unwrap();
}

/// Waits until the torrent looks like this.
pub(crate) async fn until(
    handle: &TorrentHandle,
    what: &str,
    is_so: impl Fn(&TorrentStats) -> bool,
) -> TorrentStats {
    let end = Instant::now() + LIMIT;
    loop {
        let stats = handle.stats();
        if is_so(&stats) {
            return stats;
        }
        assert!(Instant::now() < end, "never {what}: {stats:#?}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Every file is there as it should be, and nothing else.
pub(crate) fn assert_same(torrent: &Torrent, folder: &Folder) {
    let mut found = folder.everything();
    found.retain(|_, content| content.is_some());
    for (file, data) in torrent.files.iter().enumerate() {
        if let Some(path) = torrent.info.safe_path(file) {
            let path = format!("root/{}", path.to_str().unwrap().replace('\\', "/"));
            let content = found.remove(&path).flatten();
            assert!(content.as_ref() == Some(data), "{path} is not the same");
        }
    }
    assert!(found.is_empty(), "too much: {:?}", found.keys());
}

/// Nothing runs any more but what the test itself has started.
pub(crate) async fn assert_no_tasks(own: usize) {
    let alive = || Handle::current().metrics().num_alive_tasks();
    // Those that were told to end need a moment; the client for HTTP
    // trackers keeps nothing either.
    for _ in 0..200 {
        if alive() <= own {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("{} tasks are left", alive() - own);
}

/// Stops them all. No task is left, and with them all sockets are gone.
pub(crate) async fn stop(sessions: impl IntoIterator<Item = Session>) {
    for session in sessions {
        timeout(LIMIT, session.stop()).await.unwrap();
        assert!(session.torrents().is_empty());
    }
    assert_no_tasks(0).await;
}

pub(crate) fn address(session: &Session) -> SocketAddr {
    session.local_addr()
}

/// So many bytes per second, evenly.
#[derive(Debug)]
pub(crate) struct Rate {
    per_second: f64,
    free: Mutex<Instant>,
}

pub(crate) fn rate(bytes_per_second: usize) -> Option<Arc<dyn Throttle>> {
    Some(Arc::new(Rate {
        per_second: bytes_per_second as f64,
        free: Mutex::new(Instant::now()),
    }))
}

impl Throttle for Rate {
    fn take(&self, bytes: u64) -> Taken<'_> {
        let cost = Duration::from_secs_f64(bytes as f64 / self.per_second);
        let end = {
            let mut free = self.free.lock().unwrap();
            *free = (*free).max(Instant::now()) + cost;
            *free
        };
        Box::pin(sleep_until(end))
    }
}
