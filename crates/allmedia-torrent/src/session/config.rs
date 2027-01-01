//! What a session and a torrent are started with.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use allmedia_net::Net;

use super::{Throttle, TorrentStorage};
use crate::dht::AddressRules;
use crate::picker::{Choker, Priority};
use crate::{Magnet, Metainfo, PeerId};

/// How a [`Session`](super::Session) is set up.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionConfig {
    /// The local address and TCP port on which peers can connect. The
    /// default is every IPv4 address and any free port. A fixed port is
    /// better: a router can be told to let it through.
    pub listen: SocketAddr,
    /// The name this client goes by. The default, `None`, makes a random
    /// one.
    pub peer_id: Option<PeerId>,
    /// The client for HTTP trackers, with its proxy and its limits.
    pub net: Net,
    /// Connections of all torrents together. The default is 200.
    pub max_connections: usize,
    /// Connections of one torrent. The default is 50.
    pub max_peers: usize,
    /// Connections one IP address may open to a torrent, and also how many a
    /// torrent opens to one IP address, with the attempts that are under
    /// way. Each of the two has its own count. Several people can share an
    /// address, but nobody needs many. The default is 8.
    ///
    /// There can be twice as many that others have opened, if those beyond
    /// the limit took the place of one that the torrent had opened to the
    /// same peer at the same moment.
    pub max_peers_per_ip: usize,
    /// How many threads may read, write and check pieces at the same time,
    /// for all torrents together. The default is 8.
    ///
    /// Beside them, half as many may look through all files of a torrent,
    /// as each does at its start. Further torrents wait for their turn in
    /// [`Checking`](super::TorrentState::Checking); those that are past it
    /// are not held up.
    pub disk_jobs: usize,
    /// How many bytes of one torrent may wait to be written before peers are
    /// asked for no more. If they send what they were asked for before and
    /// twice as much waits, nothing is read from them either. The default is
    /// 16 MiB.
    pub disk_queue: usize,
    /// The node of the distributed hash table (DHT), by which torrents find
    /// peers without a tracker. `None` switches it off. It uses UDP on the
    /// port of [`listen`](Self::listen), and IPv4 only.
    pub dht: Option<DhtSettings>,
    /// Web servers that a torrent names as having its files. `None` switches
    /// them off.
    #[cfg(feature = "webseed")]
    pub web_seeds: Option<WebSeedSettings>,
    /// How long things may take.
    pub timing: Timing,
}

impl SessionConfig {
    /// The defaults, with this client for HTTP trackers.
    pub fn new(net: Net) -> Self {
        Self {
            listen: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            peer_id: None,
            net,
            max_connections: 200,
            max_peers: 50,
            max_peers_per_ip: 8,
            disk_jobs: 8,
            disk_queue: 16 * 1024 * 1024,
            dht: Some(DhtSettings::default()),
            #[cfg(feature = "webseed")]
            web_seeds: Some(WebSeedSettings::default()),
            timing: Timing::default(),
        }
    }
}

/// How the node of the DHT joins the network.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct DhtSettings {
    /// Nodes to join by, as `host:port`. They are asked only while too few
    /// others are known. The default is none: then the node waits for what
    /// [`saved`](Self::saved) and the peers of torrents tell it.
    /// [`WELL_KNOWN_BOOTSTRAP`](crate::dht::WELL_KNOWN_BOOTSTRAP) has some.
    pub bootstrap: Vec<String>,
    /// What [`Session::dht_state`](super::Session::dht_state) or
    /// [`Session::stop`](super::Session::stop) gave in an earlier run. With
    /// it the network is joined again without the nodes above. If it is
    /// damaged the node starts afresh.
    pub saved: Option<Vec<u8>>,
    /// Which addresses it deals with. Only tests on one machine want another
    /// than the default.
    pub rules: AddressRules,
}

/// Which web seeds are used.
#[cfg(feature = "webseed")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebSeedSettings {
    /// Also those on this machine and in private networks, whoever made the
    /// torrent. Only tests on one machine want that. Without it one is used
    /// only at the host of a local tracker of the torrent: the links of both
    /// name the same private address, or the same local name. A tracker whose
    /// ordinary name leads to a private address does not count.
    pub allow_local: bool,
}

/// How long a session waits for others. The defaults suit the internet;
/// tests want less.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Timing {
    /// For a connection to come about, and then again for the handshake. 10
    /// seconds.
    pub connect: Duration,
    /// For a block that was asked for, counted anew whenever the peer sends
    /// one. After that it is asked for elsewhere. 60 seconds.
    ///
    /// A web seed that says nothing for so long is given up for a while, or
    /// already after the
    /// [`read_timeout`](allmedia_net::NetConfig::read_timeout) of the
    /// client. That is shorter by default, 30 seconds. One that sends less
    /// than 64 KiB in this time makes room if another web seed or a peer has
    /// nothing to do.
    pub request: Duration,
    /// A connection on which nothing arrives for so long is closed. Peers
    /// that have nothing to say send a keep-alive every two minutes. 3
    /// minutes.
    pub idle: Duration,
    /// How long we say nothing before we send a keep-alive. 100 seconds.
    pub keep_alive: Duration,
    /// The pause before an address is dialled again, or a web seed asked. It
    /// doubles with every further failure, up to an hour. 15 seconds.
    pub redial: Duration,
    /// A connection that has been of no use for so long makes room for a
    /// new one, if there is none left. 20 seconds.
    pub useless: Duration,
    /// The time between two searches for peers in the DHT. Nodes forget a
    /// peer after half an hour. 15 minutes.
    pub dht_search: Duration,
    /// The pause before it is searched again for a torrent that has nobody
    /// to talk to. It doubles each time, up to
    /// [`dht_search`](Self::dht_search). 10 seconds.
    pub dht_retry: Duration,
    /// The pause before the trackers of another tier are asked as well, if
    /// those that were asked named fewer peers than are needed. In it the
    /// peers that were named can be dialled. A private torrent uses one
    /// tracker at a time, and waits. 10 seconds.
    pub next_tier: Duration,
    /// How long trackers get, when a torrent stops, to hear of it. 3
    /// seconds.
    pub goodbye: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            request: Duration::from_secs(60),
            idle: Duration::from_secs(180),
            keep_alive: Duration::from_secs(100),
            redial: Duration::from_secs(15),
            useless: Duration::from_secs(20),
            dht_search: Duration::from_secs(15 * 60),
            dht_retry: Duration::from_secs(10),
            next_tier: Duration::from_secs(10),
            goodbye: Duration::from_secs(3),
        }
    }
}

/// A torrent for a [`Session`](super::Session) to download and to give to
/// others.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TorrentRequest {
    /// What it is.
    pub source: TorrentSource,
    /// How much each file is wanted, in the order of
    /// [`Info::files`](crate::Info::files). Empty, the default, means that
    /// all of them are. What the storage was opened with is replaced by
    /// this.
    ///
    /// For a magnet link this counts only if it starts at once. If the
    /// torrent turns out to have another number of files, it waits for the
    /// choice after all.
    pub files: Vec<Priority>,
    /// What [`resume_state`](super::TorrentHandle::resume_state) or
    /// [`stop`](super::TorrentHandle::stop) gave the last time. Without it,
    /// or if it is damaged, all that is on the disk is checked. What
    /// [`DiskStorage::save_state`](crate::storage::DiskStorage::save_state)
    /// gave will do too, for files that the caller has checked.
    pub resume: Vec<u8>,
    /// Pieces in the order of the files, for a preview.
    pub sequential: bool,
    /// Add it without starting it.
    pub paused: bool,
    /// Peers that are known already.
    pub peers: Vec<SocketAddr>,
    /// A limit for what comes from peers and web seeds together.
    pub down: Option<Arc<dyn Throttle>>,
    /// A limit for what goes to peers.
    pub up: Option<Arc<dyn Throttle>>,
    /// When to stop giving to others.
    pub seeding: SeedLimit,
    /// How many peers are served at a time, beside one on trial. The default
    /// is [`Choker::DEFAULT_SLOTS`]; with 0 nobody gets anything.
    pub upload_slots: usize,
}

/// What a [`TorrentRequest`] knows of its torrent.
#[derive(Debug, Clone)]
pub enum TorrentSource {
    /// Everything, from a `.torrent` file.
    Known {
        /// The torrent, with its trackers.
        metainfo: Metainfo,
        /// Where its pieces are kept. Nobody else may write there meanwhile.
        storage: TorrentStorage,
    },
    /// A magnet link. The details come from peers. The link's trackers and
    /// the peers in it are used.
    Magnet {
        /// The link.
        link: Magnet,
        /// Where the files go, if the download starts without another
        /// question as soon as the details are here.
        folder: Option<PathBuf>,
    },
}

impl TorrentRequest {
    /// The whole torrent, without limits.
    pub fn new(metainfo: Metainfo, storage: impl Into<TorrentStorage>) -> Self {
        Self::of(TorrentSource::Known {
            metainfo,
            storage: storage.into(),
        })
    }

    /// A torrent of which only the link is known. Its details come from
    /// peers. Then it waits for [`choose`](super::TorrentHandle::choose), and
    /// before that nothing is written.
    pub fn magnet(link: Magnet) -> Self {
        Self::of(TorrentSource::Magnet { link, folder: None })
    }

    /// The same, but it starts by itself when the details are here, and its
    /// files go into this folder. It is made if it is not there.
    pub fn magnet_into(link: Magnet, folder: impl Into<PathBuf>) -> Self {
        Self::of(TorrentSource::Magnet {
            link,
            folder: Some(folder.into()),
        })
    }

    fn of(source: TorrentSource) -> Self {
        Self {
            source,
            files: Vec::new(),
            resume: Vec::new(),
            sequential: false,
            paused: false,
            peers: Vec::new(),
            down: None,
            up: None,
            seeding: SeedLimit::NONE,
            upload_slots: Choker::DEFAULT_SLOTS,
        }
    }
}

/// How many times a torrent has given away its files: the bytes it has `sent`
/// for each of `size`, the length of all files that are chosen. Neither what
/// fills its pieces up counts, nor what came along of other files. `None`
/// where nothing is chosen or all of it is empty: such a torrent has nothing
/// to give, and no ratio.
///
/// Everybody who shows a ratio or has a limit for it goes by this one.
pub fn ratio(sent: u64, size: u64) -> Option<f64> {
    (size > 0).then(|| sent as f64 / size as f64)
}

/// When a torrent that is complete has given enough and stops by itself: as
/// soon as one of the two is reached.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SeedLimit {
    /// How many times it has given away the files that are chosen, as
    /// [`ratio`] counts it. Counts what was sent before a restart as well, if
    /// the resume state was handed over. With 0 it stops as soon as it is
    /// complete. One that has no ratio never reaches this.
    pub ratio: Option<f64>,
    /// How long it was seeding, in this run and those before it.
    pub time: Option<Duration>,
}

impl SeedLimit {
    /// It goes on until the caller stops it.
    pub const NONE: Self = Self {
        ratio: None,
        time: None,
    };

    /// Which of the two a torrent has reached that has this [`ratio`] and was
    /// seeding for so long. The ratio, if it is both.
    pub(super) fn reached(&self, ratio: Option<f64>, seeding: Duration) -> Option<Enough> {
        let limits = ratio.zip(self.ratio);
        if limits.is_some_and(|(ratio, limit)| ratio >= limit) {
            return Some(Enough::Ratio);
        }
        let is_time = self.time.is_some_and(|time| seeding >= time);
        is_time.then_some(Enough::Time)
    }
}

/// Which part of its [`SeedLimit`] a torrent has reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enough {
    /// It has sent as much as [`SeedLimit::ratio`] says.
    Ratio,
    /// It was seeding for as long as [`SeedLimit::time`] says.
    Time,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_limit_that_is_reached_counts() {
        let second = Duration::from_secs(1);
        let never = SeedLimit::NONE.reached(Some(f64::MAX), second * 1_000_000);
        assert_eq!(never, None);
        let both = SeedLimit {
            ratio: Some(1.5),
            time: Some(60 * second),
        };
        let sent = |sent| ratio(sent, 100);
        assert_eq!(both.reached(sent(149), 59 * second), None);
        assert_eq!(both.reached(sent(150), second), Some(Enough::Ratio));
        assert_eq!(both.reached(sent(0), 60 * second), Some(Enough::Time));
        assert_eq!(both.reached(sent(150), 60 * second), Some(Enough::Ratio));
        let at_once = SeedLimit {
            ratio: Some(0.0),
            time: None,
        };
        let reached = at_once.reached(sent(0), Duration::ZERO);
        assert_eq!(reached, Some(Enough::Ratio));
        // There is nothing to give.
        for limit in [both, at_once] {
            let reached = limit.reached(ratio(5, 0), second);
            assert_eq!(reached, None);
        }
        // Not a number is never reached, and does no harm.
        let nonsense = SeedLimit {
            ratio: Some(f64::NAN),
            time: None,
        };
        assert_eq!(nonsense.reached(sent(1000), second), None);
    }
}
