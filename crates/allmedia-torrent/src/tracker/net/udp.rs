//! Talking to a UDP tracker: connection ids, waiting and repeating (BEP 15).

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::net::{UdpSocket, lookup_host};
use tokio::time::{Instant, timeout_at};

use crate::peer_id::random_bytes;
use crate::tracker::Error;
use crate::tracker::reply::Wording;
use crate::tracker::udp::{Family, Request, Response};

/// How long a connection id may be used after it came (BEP 15).
const CONNECTION_LIFE: Duration = Duration::from_secs(60);

/// A request is sent once and then up to this many times more, with the wait
/// doubled each time (BEP 15).
const MAX_REPEATS: u32 = 8;

/// The largest packet UDP can carry.
const MAX_PACKET: usize = 65_535;

/// No wait is longer, so that no sum of times overflows.
const MAX_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// Asks UDP trackers and remembers the connection ids they gave.
#[derive(Debug)]
pub(super) struct Client {
    /// How long the first wait for an answer is.
    base: Duration,
    connections: Mutex<HashMap<SocketAddr, Connection>>,
}

/// A tracker's permission to ask it.
#[derive(Debug, Clone, Copy)]
struct Connection {
    id: u64,
    received: Instant,
    /// The local port the id was given to. A tracker may tie the two, so the
    /// port is taken again when the id is used again. The socket itself is
    /// not kept: with many torrents that would be many open sockets.
    port: u16,
}

impl Connection {
    fn is_fresh(&self) -> bool {
        self.received.elapsed() < CONNECTION_LIFE
    }
}

/// A request that still lacks its connection id and transaction id.
pub(super) type Unsent<'a> = dyn Fn(u64, u32) -> Request + Send + Sync + 'a;

impl Client {
    pub(super) fn new(base: Duration) -> Self {
        Self {
            base,
            connections: Mutex::default(),
        }
    }

    /// Asks the tracker at `host`, with as many tries as BEP 15 allows. That
    /// can take more than two hours, so the caller sets a limit.
    ///
    /// Where the host has addresses of both kinds the IPv4 one is asked, and
    /// the IPv6 one if there is no way to the first. `wording` is for the
    /// reason of a tracker that refuses.
    pub(super) async fn ask(
        &self,
        host: &str,
        port: u16,
        request: &Unsent<'_>,
        wording: &Wording<'_>,
    ) -> Result<Response, Error> {
        let found: Vec<SocketAddr> = lookup_host((host, port)).await?.collect();
        let v4 = found.iter().find(|address| address.is_ipv4());
        let v6 = found.iter().find(|address| address.is_ipv6());
        let mut result = Err(io::Error::new(io::ErrorKind::NotFound, "host not found").into());
        for address in v4.into_iter().chain(v6) {
            result = self.ask_address(*address, request, wording).await;
            if !matches!(result, Err(Error::Io { .. })) {
                break;
            }
        }
        result
    }

    async fn ask_address(
        &self,
        address: SocketAddr,
        request: &Unsent<'_>,
        wording: &Wording<'_>,
    ) -> Result<Response, Error> {
        if let Some(known) = self.take(address)
            // Another program can have the port by now.
            && let Ok(socket) = open(address, known.port).await
        {
            let result = self
                .converse(&socket, address, Some(known), request, wording)
                .await;
            // A tracker that was restarted refuses the ids it gave before.
            if !matches!(result, Err(Error::Failure(_) | Error::Io { .. })) {
                return result;
            }
            self.take(address);
        }
        let socket = open(address, 0).await?;
        self.converse(&socket, address, None, request, wording)
            .await
    }

    /// Connects if there is no connection id, sends the request, and repeats
    /// what is not answered.
    async fn converse(
        &self,
        socket: &UdpSocket,
        address: SocketAddr,
        mut connection: Option<Connection>,
        request: &Unsent<'_>,
        wording: &Wording<'_>,
    ) -> Result<Response, Error> {
        let family = Family::of(&address);
        let mut line = Line {
            socket,
            family,
            wording,
            buffer: vec![0; MAX_PACKET],
        };
        // A repeated request keeps its transaction id, so that an answer to
        // the first of them is still one when it comes late.
        let connect = Request::Connect {
            transaction_id: random_id()?,
        };
        let transaction_id = random_id()?;
        // An id from an earlier exchange may be dead. If it brings no answer
        // it is not tried again.
        let mut proven = connection.is_none();

        for repeat in 0..=MAX_REPEATS {
            let wait = self.base.saturating_mul(1 << repeat).min(MAX_WAIT);
            let current = match connection.filter(Connection::is_fresh) {
                Some(current) => current,
                None => match line.exchange(&connect, wait).await? {
                    Some(Response::Connect { connection_id, .. }) => {
                        proven = true;
                        Connection {
                            id: connection_id,
                            received: Instant::now(),
                            port: socket.local_addr()?.port(),
                        }
                    }
                    _ => continue,
                },
            };
            connection = Some(current);
            let request = request(current.id, transaction_id);
            match line.exchange(&request, wait).await {
                Ok(Some(response)) => {
                    self.keep(address, current);
                    return Ok(response);
                }
                Ok(None) if !proven => connection = None,
                Ok(None) => {}
                Err(error) => {
                    // Refusing a torrent does not make the id a bad one.
                    self.keep(address, current);
                    return Err(error);
                }
            }
        }
        Err(Error::TimedOut)
    }

    /// Takes the connection out, so that no two exchanges share its port.
    fn take(&self, address: SocketAddr) -> Option<Connection> {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        connections.retain(|_, connection| connection.is_fresh());
        connections.remove(&address)
    }

    fn keep(&self, address: SocketAddr, connection: Connection) {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(address, connection);
    }
}

fn random_id() -> Result<u32, Error> {
    Ok(u32::from_be_bytes(random_bytes()?))
}

/// A socket on the local `port` (0 for any) that sends to `address` and
/// hears nobody else: the system drops packets from other addresses.
async fn open(address: SocketAddr, port: u16) -> io::Result<UdpSocket> {
    let local: SocketAddr = match address {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, port).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, port).into(),
    };
    let socket = UdpSocket::bind(local).await?;
    socket.connect(address).await?;
    Ok(socket)
}

/// A socket to one tracker, and room for its packets.
struct Line<'a> {
    socket: &'a UdpSocket,
    family: Family,
    wording: &'a Wording<'a>,
    buffer: Vec<u8>,
}

impl Line<'_> {
    /// Sends the request once and waits for its answer. `None` if there is
    /// none in time.
    ///
    /// Packets that answer something else are passed over and the wait goes
    /// on: they can be late, or made up by someone who guesses.
    async fn exchange(
        &mut self,
        request: &Request,
        wait: Duration,
    ) -> Result<Option<Response>, Error> {
        let (transaction_id, action) = request.expects();
        self.socket.send(&request.to_bytes()).await?;
        let deadline = Instant::now() + wait;
        // Asked each time round: with packets always at hand the timeout
        // would never get its turn.
        while Instant::now() < deadline {
            let received = timeout_at(deadline, self.socket.recv(&mut self.buffer));
            let Ok(length) = received.await else {
                break;
            };
            let packet = &self.buffer[..length?];
            match Response::read_worded(packet, transaction_id, self.family, self.wording) {
                Ok(response) if response.action() == action => return Ok(Some(response)),
                Ok(refusal @ Response::Error { .. }) => return Err(refusal.unexpected()),
                Ok(_)
                | Err(Error::TransactionId { .. } | Error::Action(_) | Error::Truncated { .. }) => {
                }
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }
}
