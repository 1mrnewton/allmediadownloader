//! Sockets: getting connected, and moving bytes between a peer and the task
//! that owns the torrent. Nothing here looks at what the bytes say, apart
//! from the handshake.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{fmt, io};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::Throttle;
use crate::InfoHash;
use crate::peer::{Handshake, HandshakeReader};
use crate::picker::PeerKey;

/// The most that is read from a socket at a time.
const READ: usize = 32 * 1024;

/// The most that is written to a socket at a time, so that a limit is felt
/// evenly.
const WRITE: usize = 16 * 1024;

/// What the tasks of a peer tell the owner of the torrent.
#[derive(Debug)]
pub(super) enum FromPeer {
    /// Bytes from the peer, in order.
    Bytes(Vec<u8>),
    /// A [`Packet`] with so many bytes of a block has gone out.
    Sent(u32),
    /// The connection has ended.
    Ended(io::Error),
    /// From a web seed. It has the same way to the owner, so that it has to
    /// wait like everybody else.
    #[cfg(feature = "webseed")]
    Web(super::web::News),
}

/// Bytes for a peer.
#[derive(Debug)]
pub(super) struct Packet {
    pub(super) bytes: Vec<u8>,
    /// How many of them are of a block. If there are any, the owner hears
    /// when the packet is out.
    pub(super) payload: u32,
}

/// Reads until the connection ends or the owner is gone.
///
/// `held` is true while the limit keeps us from reading, so that nobody
/// blames the peer for the silence.
pub(super) async fn read(
    peer: PeerKey,
    mut socket: OwnedReadHalf,
    owner: mpsc::Sender<(PeerKey, FromPeer)>,
    limit: Option<Arc<dyn Throttle>>,
    held: Arc<AtomicBool>,
) {
    let mut buffer = vec![0; READ];
    // Small steps under a limit, or it would be all or nothing.
    let most = if limit.is_some() { WRITE } else { READ };
    loop {
        let length = match socket.read(&mut buffer[..most]).await {
            Ok(0) => {
                let end = io::Error::from(io::ErrorKind::UnexpectedEof);
                let _ = owner.send((peer, FromPeer::Ended(end))).await;
                return;
            }
            Ok(length) => length,
            Err(error) => {
                let _ = owner.send((peer, FromPeer::Ended(error))).await;
                return;
            }
        };
        let bytes = buffer[..length].to_vec();
        if owner.send((peer, FromPeer::Bytes(bytes))).await.is_err() {
            return;
        }
        if let Some(limit) = &limit {
            held.store(true, Ordering::Relaxed);
            limit.take(length as u64).await;
            held.store(false, Ordering::Relaxed);
        }
    }
}

/// Writes what the owner sends, until that ends. A peer that takes nothing
/// for as long as `patience` has gone.
pub(super) async fn write(
    peer: PeerKey,
    mut socket: OwnedWriteHalf,
    mut packets: mpsc::Receiver<Packet>,
    owner: mpsc::Sender<(PeerKey, FromPeer)>,
    limit: Option<Arc<dyn Throttle>>,
    patience: Duration,
) {
    while let Some(packet) = packets.recv().await {
        for part in packet.bytes.chunks(WRITE) {
            if let Some(limit) = &limit {
                limit.take(part.len() as u64).await;
            }
            let written = timeout(patience, socket.write_all(part)).await;
            let result = written.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
            if let Err(error) = result {
                let _ = owner.send((peer, FromPeer::Ended(error))).await;
                return;
            }
        }
        if packet.payload > 0
            && owner
                .send((peer, FromPeer::Sent(packet.payload)))
                .await
                .is_err()
        {
            return;
        }
    }
}

/// Why a connection did not come about.
#[derive(Debug)]
pub(super) enum NoPeer {
    /// Nobody is there, or nobody answers in time.
    Unreachable(io::Error),
    /// Somebody is there, but not a peer of this torrent.
    NotAPeer,
}

impl fmt::Display for NoPeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(error) => error.fmt(f),
            Self::NotAPeer => f.write_str("the other side is not a peer of this torrent"),
        }
    }
}

impl From<io::Error> for NoPeer {
    fn from(error: io::Error) -> Self {
        Self::Unreachable(error)
    }
}

/// Connects to a peer and exchanges handshakes. Each of the two may take as
/// long as `limit`.
pub(super) async fn dial(
    address: SocketAddr,
    ours: Handshake,
    limit: Duration,
) -> Result<(TcpStream, Handshake), NoPeer> {
    let late = |_| NoPeer::Unreachable(io::ErrorKind::TimedOut.into());
    let mut socket = timeout(limit, TcpStream::connect(address))
        .await
        .map_err(late)??;
    let greet = async {
        // Requests are small and must not wait for one another.
        socket.set_nodelay(true)?;
        socket.write_all(&ours.to_bytes()).await?;
        let theirs = Incoming::default().read_all(&mut socket).await?;
        if theirs.info_hash != ours.info_hash {
            return Err(NoPeer::NotAPeer);
        }
        Ok(theirs)
    };
    let theirs = timeout(limit, greet).await.map_err(late)??;
    Ok((socket, theirs))
}

/// The other side of [`dial`]: somebody has connected. `torrent` gives our
/// handshake for the torrent that is asked for. If there is none, nothing is
/// answered.
pub(super) async fn answer(
    socket: &mut TcpStream,
    torrent: impl FnOnce(InfoHash) -> Option<Handshake>,
) -> Result<Handshake, NoPeer> {
    socket.set_nodelay(true)?;
    let mut incoming = Incoming::default();
    // Some clients send the rest only after our handshake.
    let whole = incoming
        .read_until(socket, |reader| reader.info_hash().is_some())
        .await?;
    let asked = incoming.reader.info_hash();
    let ours = asked.and_then(torrent).ok_or(NoPeer::NotAPeer)?;
    socket.write_all(&ours.to_bytes()).await?;
    match whole {
        Some(theirs) => Ok(theirs),
        None => incoming.read_all(socket).await,
    }
}

/// The handshake of a peer, as far as it has arrived.
#[derive(Default)]
struct Incoming {
    reader: HandshakeReader,
    length: usize,
}

impl Incoming {
    /// Reads on until `enough` says so or the handshake is complete, and
    /// nothing past it: what follows is for the owner of the torrent.
    async fn read_until(
        &mut self,
        socket: &mut TcpStream,
        enough: impl Fn(&HandshakeReader) -> bool,
    ) -> Result<Option<Handshake>, NoPeer> {
        let mut buffer = [0; Handshake::LEN];
        while !enough(&self.reader) {
            let missing = Handshake::LEN - self.length;
            let length = socket.read(&mut buffer[..missing]).await?;
            if length == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            self.length += length;
            let read = self.reader.read(&mut &buffer[..length]);
            if let Some(handshake) = read.map_err(|_| NoPeer::NotAPeer)? {
                return Ok(Some(handshake));
            }
        }
        Ok(None)
    }

    async fn read_all(&mut self, socket: &mut TcpStream) -> Result<Handshake, NoPeer> {
        let handshake = self.read_until(socket, |_| false).await?;
        handshake.ok_or(NoPeer::NotAPeer)
    }
}
