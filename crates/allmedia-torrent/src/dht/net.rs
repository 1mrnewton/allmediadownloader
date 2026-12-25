//! A node on a UDP socket.

use std::collections::BTreeMap;
use std::fmt;
use std::future::pending;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::NonZeroU16;
use std::time::Duration;

use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tracing::debug;

use super::{
    AddressRules, Event, LookupId, MAX_PEERS, Node, NodeOptions, Report, Saved, Stats, SystemBytes,
};
use crate::InfoHash;

/// Requests to the task that wait to be taken up.
const COMMANDS: usize = 64;

/// No UDP packet has more bytes than its length field can say.
const LARGEST_DATAGRAM: usize = u16::MAX as usize;

/// How long the system may take to find the address of one bootstrap node.
const RESOLVE_LIMIT: Duration = Duration::from_secs(10);

/// The first pause before the names are looked up again when no address was
/// found. It doubles each time.
const FIRST_RESOLVE_PAUSE: Duration = Duration::from_secs(15);

/// The longest such pause.
const LAST_RESOLVE_PAUSE: Duration = Duration::from_secs(15 * 60);

/// How a [`Dht`] is set up.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DhtConfig {
    /// The local address and UDP port. The default is every address and any
    /// free port. A fixed port is better: others find the node again after a
    /// restart, and a router can be told to let it through.
    pub bind: SocketAddrV4,
    /// Nodes to join the network by, as `host:port`, used while too few
    /// others are known. The default is none, and then only
    /// [`saved`](Self::saved) and [`Dht::add_node`] lead anywhere.
    /// [`WELL_KNOWN_BOOTSTRAP`](super::WELL_KNOWN_BOOTSTRAP) has some.
    pub bootstrap: Vec<String>,
    /// What [`Dht::state`] or [`Dht::stop`] gave in an earlier run. If it is
    /// damaged the node starts afresh.
    pub saved: Option<Vec<u8>>,
    /// Which addresses the node deals with. The default is
    /// [`AddressRules::Strict`], for the internet. Nodes that all run on one
    /// machine need [`AddressRules::Local`].
    pub rules: AddressRules,
}

impl Default for DhtConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
            bootstrap: Vec::new(),
            saved: None,
            rules: AddressRules::default(),
        }
    }
}

/// A node of the DHT that runs in a task of its own, on one UDP socket.
///
/// This is a handle: clones of it stand for the same node. It ends with
/// [`stop`](Self::stop), or when the last handle is gone.
///
/// ```no_run
/// use allmedia_torrent::InfoHash;
/// use allmedia_torrent::dht::{Dht, DhtConfig, WELL_KNOWN_BOOTSTRAP};
///
/// # async fn run(info_hash: InfoHash) -> Result<(), Box<dyn std::error::Error>> {
/// let mut config = DhtConfig::default();
/// config.bootstrap = WELL_KNOWN_BOOTSTRAP.map(String::from).to_vec();
/// config.saved = std::fs::read("dht.state").ok();
/// let dht = Dht::start(config).await?;
///
/// let mut search = dht.peers(info_hash).await?;
/// while let Some(peer) = search.next().await {
///     println!("{peer}");
/// }
///
/// std::fs::write("dht.state", dht.stop().await?)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Dht {
    commands: mpsc::Sender<Command>,
    address: SocketAddr,
}

/// The node has been stopped, by this handle or by another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the DHT has been stopped")
    }
}

impl std::error::Error for Stopped {}

#[derive(Debug)]
struct Wanted {
    info_hash: InfoHash,
    /// The port to announce, if any.
    port: Option<NonZeroU16>,
    found: mpsc::Sender<Found>,
}

#[derive(Debug)]
enum Command {
    Search(Wanted),
    AddNode(SocketAddrV4),
    State(oneshot::Sender<Vec<u8>>),
    Stats(oneshot::Sender<Stats>),
    Stop(oneshot::Sender<Vec<u8>>),
}

#[derive(Debug)]
enum Found {
    Peer(SocketAddrV4),
    End(Report),
}

impl Dht {
    /// Opens the socket and starts the node. It begins to join the network
    /// at once; there is no need to wait for that before asking for peers.
    ///
    /// Has to be called within a tokio runtime. An error means that the
    /// address cannot be used, or that the system has no random bytes.
    pub async fn start(config: DhtConfig) -> io::Result<Self> {
        let saved = config.saved.and_then(|bytes| {
            let saved = Saved::from_bytes(&bytes);
            if saved.is_none() {
                debug!("the saved DHT state is damaged; starting afresh");
            }
            saved
        });
        let options = NodeOptions {
            rules: config.rules,
            bootstrap: Vec::new(),
            saved,
        };
        let mut node = Node::new(options, SystemBytes, Duration::ZERO).map_err(io::Error::other)?;
        let names = Names::new(config.bootstrap);
        // Before any request: a search must not end before there is somebody
        // to ask.
        node.expect_bootstrap(names.is_busy(), Duration::ZERO);
        let socket = UdpSocket::bind(config.bind).await?;
        let address = socket.local_addr()?;
        let (commands, requests) = mpsc::channel(COMMANDS);
        let task = Task {
            socket,
            node,
            names,
            started: Instant::now(),
            searches: BTreeMap::new(),
        };
        tokio::spawn(task.run(requests));
        Ok(Self { commands, address })
    }

    /// The local address of the socket. Its port is the one to name in the
    /// `port` message to other peers.
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Looks for the peers of a torrent, once. They come as they are found.
    pub async fn peers(&self, info_hash: InfoHash) -> Result<Search, Stopped> {
        self.search(info_hash, None).await
    }

    /// Looks for the peers of a torrent and lets others know that there is a
    /// new one, which accepts connections on `port` at the address this
    /// machine is seen at.
    ///
    /// The announcement comes at the end of the search, so let it run to its
    /// end: [`Search::finish`] says how many nodes took it. They forget it
    /// after half an hour; announce again every quarter of an hour or so.
    pub async fn announce(&self, info_hash: InfoHash, port: NonZeroU16) -> Result<Search, Stopped> {
        self.search(info_hash, Some(port)).await
    }

    async fn search(
        &self,
        info_hash: InfoHash,
        port: Option<NonZeroU16>,
    ) -> Result<Search, Stopped> {
        // There is room for all a lookup can give, so the task never waits
        // for whoever reads it.
        let (found, results) = mpsc::channel(MAX_PEERS + 1);
        let wanted = Wanted {
            info_hash,
            port,
            found,
        };
        self.send(Command::Search(wanted)).await?;
        Ok(Search {
            results,
            report: None,
        })
    }

    /// Asks a node somebody named whether it is there: a peer with its
    /// `port` message, or a torrent file with its `nodes`. If it is, it can
    /// get into the routing table.
    pub async fn add_node(&self, address: SocketAddrV4) -> Result<(), Stopped> {
        self.send(Command::AddNode(address)).await
    }

    /// The id of the node and the nodes it knows, to be given to the next
    /// run as [`DhtConfig::saved`].
    pub async fn state(&self) -> Result<Vec<u8>, Stopped> {
        self.request(Command::State).await
    }

    /// Counts and sizes.
    pub async fn stats(&self) -> Result<Stats, Stopped> {
        self.request(Command::Stats).await
    }

    /// Ends the node and all its searches, and gives its last
    /// [`state`](Self::state). When this returns the port is free again.
    pub async fn stop(&self) -> Result<Vec<u8>, Stopped> {
        self.request(Command::Stop).await
    }

    async fn send(&self, command: Command) -> Result<(), Stopped> {
        self.commands.send(command).await.map_err(|_| Stopped)
    }

    async fn request<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, Stopped> {
        let (sender, answer) = oneshot::channel();
        self.send(command(sender)).await?;
        answer.await.map_err(|_| Stopped)
    }
}

/// A search for the peers of a torrent. Dropping it ends the search.
#[derive(Debug)]
#[must_use = "dropping a search ends it"]
pub struct Search {
    results: mpsc::Receiver<Found>,
    report: Option<Report>,
}

impl Search {
    /// The next peer, each of them once and at most
    /// [`MAX_PEERS`](super::MAX_PEERS) in all. `None` at the end.
    ///
    /// Peers are what strangers say: they may be gone, or never have been
    /// there. The peer this node announced can be among them.
    pub async fn next(&mut self) -> Option<SocketAddr> {
        match self.results.recv().await? {
            Found::Peer(peer) => Some(peer.into()),
            Found::End(report) => {
                self.report = Some(report);
                None
            }
        }
    }

    /// Lets the search run to its end and says how it went. Peers that were
    /// not taken with [`next`](Self::next) are dropped.
    pub async fn finish(mut self) -> Result<Report, Stopped> {
        while self.next().await.is_some() {}
        self.report.ok_or(Stopped)
    }
}

/// What runs until the node is stopped.
struct Task {
    socket: UdpSocket,
    node: Node,
    /// The bootstrap nodes.
    names: Names,
    /// The node counts its time from here.
    started: Instant,
    searches: BTreeMap<LookupId, mpsc::Sender<Found>>,
}

impl Task {
    async fn run(mut self, mut requests: mpsc::Receiver<Command>) {
        // Far more than a node reads, so that no packet is larger. Windows
        // reports one that does not fit as an error, and the pause below is
        // not for errors strangers can bring about.
        let mut buffer = vec![0; LARGEST_DATAGRAM];
        loop {
            self.settle().await;
            let next_tick = self.started + self.node.next_tick();
            tokio::select! {
                request = requests.recv() => match request {
                    Some(Command::Stop(done)) => {
                        let state = self.state();
                        // Whoever stops the node may want its port next.
                        drop(self);
                        let _ = done.send(state);
                        return;
                    }
                    Some(command) => self.command(command),
                    None => return,
                },
                received = self.socket.recv_from(&mut buffer) => match received {
                    Ok((length, SocketAddr::V4(from))) => {
                        let now = self.started.elapsed();
                        self.node.handle(from, &buffer[..length], now);
                    }
                    Ok(_) => {}
                    // On Windows this is how the system says that an earlier
                    // packet reached nobody.
                    Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
                    Err(error) => {
                        debug!(%error, "cannot receive DHT packets");
                        sleep(Duration::from_millis(50)).await;
                    }
                },
                addresses = self.names.next() => {
                    let now = self.started.elapsed();
                    self.node.add_bootstrap(addresses, now);
                    self.node.expect_bootstrap(self.names.is_busy(), now);
                }
                () = sleep_until(next_tick) => {}
            }
        }
    }

    /// Does what follows from what just happened: hands on events and sends
    /// packets.
    async fn settle(&mut self) {
        let now = self.started.elapsed();
        if now >= self.node.next_tick() {
            self.node.tick(now);
        }
        let node = &mut self.node;
        self.searches.retain(|lookup, found| {
            let is_wanted = !found.is_closed();
            if !is_wanted {
                node.cancel(*lookup, now);
            }
            is_wanted
        });
        while let Some(event) = node.poll_event() {
            match event {
                Event::Peers { lookup, peers } => {
                    if let Some(found) = self.searches.get(&lookup) {
                        for peer in peers {
                            let _ = found.try_send(Found::Peer(peer));
                        }
                    }
                }
                Event::Finished { lookup, report } => {
                    if let Some(found) = self.searches.remove(&lookup) {
                        let _ = found.try_send(Found::End(report));
                    }
                }
            }
        }
        while let Some((to, packet)) = node.poll_send() {
            // A packet that is not sent is one that got lost.
            if let Err(error) = self.socket.send_to(&packet, to).await {
                debug!(%to, %error, "cannot send a DHT packet");
            }
        }
    }

    fn command(&mut self, command: Command) {
        let now = self.started.elapsed();
        match command {
            Command::Search(wanted) => {
                let lookup = match wanted.port {
                    Some(port) => self.node.announce(wanted.info_hash, port, now),
                    None => self.node.find_peers(wanted.info_hash, now),
                };
                self.searches.insert(lookup, wanted.found);
            }
            Command::AddNode(address) => self.node.add_node(address, now),
            Command::State(answer) | Command::Stop(answer) => {
                let _ = answer.send(self.state());
            }
            Command::Stats(answer) => {
                let _ = answer.send(self.node.stats(now));
            }
        }
    }

    fn state(&self) -> Vec<u8> {
        self.node.saved(self.started.elapsed()).to_bytes()
    }
}

/// The names of the bootstrap nodes, on their way to addresses.
struct Names {
    names: Vec<String>,
    /// One for each name, all at the same time.
    lookups: JoinSet<Vec<SocketAddrV4>>,
    /// Some name had an address.
    found: bool,
    /// How long to wait before the next round.
    pause: Duration,
    /// When it begins, if there has to be one.
    next_round: Option<Instant>,
}

impl Names {
    /// Begins to look them up. Has to be called within a tokio runtime.
    fn new(names: Vec<String>) -> Self {
        let mut names = Self {
            names,
            lookups: JoinSet::new(),
            found: false,
            pause: FIRST_RESOLVE_PAUSE,
            next_round: None,
        };
        names.look_up();
        names
    }

    fn look_up(&mut self) {
        for name in &self.names {
            self.lookups.spawn(resolve(name.clone()));
        }
    }

    /// True while names are being looked up. It is false between two rounds.
    fn is_busy(&self) -> bool {
        !self.lookups.is_empty()
    }

    /// The addresses of the next name that is done, so that one whose name
    /// server is silent does not hold up the others. There are none for a
    /// name without an address, and none when a new round begins. It never
    /// ends when there is nothing left to do, and nothing is lost when it is
    /// dropped before it ends.
    async fn next(&mut self) -> Vec<SocketAddrV4> {
        if let Some(result) = self.lookups.join_next().await {
            let addresses = result.unwrap_or_default();
            self.found |= !addresses.is_empty();
            if !self.is_busy() && !self.found {
                // What a machine without a network sees.
                self.next_round = Some(Instant::now() + self.pause);
                self.pause = (self.pause * 2).min(LAST_RESOLVE_PAUSE);
            }
            return addresses;
        }
        match self.next_round {
            Some(at) => sleep_until(at).await,
            None => pending().await,
        }
        self.next_round = None;
        self.look_up();
        Vec::new()
    }
}

/// The IPv4 addresses of a host.
async fn resolve(name: String) -> Vec<SocketAddrV4> {
    let found = match timeout(RESOLVE_LIMIT, lookup_host(&name)).await {
        Ok(Ok(found)) => found,
        Ok(Err(error)) => {
            debug!(name, %error, "no address for a DHT bootstrap node");
            return Vec::new();
        }
        Err(_) => {
            debug!(name, "no address for a DHT bootstrap node in time");
            return Vec::new();
        }
    };
    found
        .filter_map(|address| match address {
            SocketAddr::V4(address) => Some(address),
            SocketAddr::V6(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// More than anything here needs on a busy machine.
    const LIMIT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn a_name_server_that_is_silent_does_not_hold_up_the_others() {
        let mut names = Names::new(vec!["127.0.0.1:6881".to_owned()]);
        names.lookups.spawn(pending());
        let addresses = timeout(LIMIT, names.next()).await.unwrap();
        assert_eq!(addresses, ["127.0.0.1:6881".parse().unwrap()]);
        assert!(names.is_busy());
        assert_eq!(names.next_round, None);
    }

    #[tokio::test]
    async fn names_are_looked_up_again_only_when_none_had_an_address() {
        // No port, so this fails without asking anybody.
        let without = || "127.0.0.1".to_owned();
        let mut names = Names::new(vec![without(), without()]);
        for is_last in [false, true] {
            assert!(names.next().await.is_empty());
            assert_eq!(names.is_busy(), !is_last);
            assert_eq!(names.next_round.is_some(), is_last);
        }
        assert_eq!(names.pause, 2 * FIRST_RESOLVE_PAUSE);
        // The pause is over.
        names.next_round = Some(Instant::now());
        assert!(timeout(LIMIT, names.next()).await.unwrap().is_empty());
        assert!(names.is_busy());

        let mut names = Names::new(vec![without(), "127.0.0.1:1".to_owned()]);
        names.next().await;
        names.next().await;
        assert!(!names.is_busy());
        assert_eq!(names.next_round, None);
        assert!(timeout(LIMIT / 100, names.next()).await.is_err());
    }
}
