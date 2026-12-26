//! A peer made by hand, that can say whatever a test wants.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use allmedia_torrent::peer::{
    Decoder, ExtendedHandshake, Extensions, Handshake, HandshakeReader, Message, MetadataMessage,
    Reserved,
};
use allmedia_torrent::pex::{PexFlags, PexMessage, PexPeer};
use allmedia_torrent::{InfoHash, PeerId};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

/// What it can do unless a test says otherwise.
pub(crate) const FAST: Reserved = Reserved::NONE.with_fast();

pub(crate) struct Stranger {
    pub(crate) socket: TcpStream,
    /// What the session says that it can do.
    pub(crate) theirs: Reserved,
    decoder: Decoder,
    unread: Vec<u8>,
}

impl Stranger {
    /// Connects to a session and shakes hands. `None` if it is turned away.
    pub(crate) async fn connect(
        address: SocketAddr,
        info_hash: InfoHash,
        reserved: Reserved,
    ) -> Option<Self> {
        let socket = TcpStream::connect(address).await.ok()?;
        Self::greet(socket, info_hash, reserved).await
    }

    /// Shakes hands with whoever is on the other side.
    pub(crate) async fn greet(
        socket: TcpStream,
        info_hash: InfoHash,
        reserved: Reserved,
    ) -> Option<Self> {
        Self::greet_as(PeerId::random().unwrap(), socket, info_hash, reserved).await
    }

    /// The same under a name of its own choice.
    pub(crate) async fn greet_as(
        peer_id: PeerId,
        mut socket: TcpStream,
        info_hash: InfoHash,
        reserved: Reserved,
    ) -> Option<Self> {
        let handshake = Handshake {
            reserved,
            info_hash,
            peer_id,
        };
        socket.write_all(&handshake.to_bytes()).await.ok()?;
        let mut theirs = [0; Handshake::LEN];
        socket.read_exact(&mut theirs).await.ok()?;
        let theirs = HandshakeReader::new().read(&mut &theirs[..]).unwrap();
        let theirs = theirs.unwrap();
        assert_eq!(theirs.info_hash, info_hash);
        Some(Self {
            socket,
            theirs: theirs.reserved,
            decoder: Decoder::new(None),
            unread: Vec::new(),
        })
    }

    /// False if the other side has gone.
    pub(crate) async fn say(&mut self, message: Message<'_>) -> bool {
        let mut bytes = Vec::new();
        message.encode_into(&mut bytes);
        self.socket.write_all(&bytes).await.is_ok()
    }

    /// The first thing in what the other side says for which `wanted` gives
    /// something. `None` if the connection ends before.
    pub(crate) async fn hear<T>(
        &mut self,
        mut wanted: impl FnMut(Message<'_>) -> Option<T>,
    ) -> Option<T> {
        loop {
            let mut input = &self.unread[..];
            let mut found = None;
            while found.is_none()
                && let Some(message) = self.decoder.decode(&mut input).unwrap()
            {
                found = wanted(message);
            }
            let read = self.unread.len() - input.len();
            self.unread.drain(..read);
            if found.is_some() {
                return found;
            }
            let mut buffer = [0; 16 * 1024];
            match self.socket.read(&mut buffer).await {
                Ok(0) | Err(_) => return None,
                Ok(length) => self.unread.extend(&buffer[..length]),
            }
        }
    }

    /// Waits until the other side closes the connection.
    pub(crate) async fn is_closed_within(&mut self, limit: Duration) -> bool {
        timeout(limit, self.hear(|_| None::<()>)).await.is_ok()
    }
}

/// It speaks the extension protocol and has a DHT node.
pub(crate) const EXTENDED: Reserved = Reserved::NONE.with_extension_protocol().with_dht();

/// The number under which a stranger wants each extension.
pub(crate) const THEIR_METADATA: u8 = 11;
pub(crate) const THEIR_PEX: u8 = 12;

impl Stranger {
    /// Sends an extended handshake with both extensions and says what the
    /// session's is.
    pub(crate) async fn introduce(
        &mut self,
        port: Option<u16>,
        metadata_size: Option<u32>,
    ) -> Option<ExtendedHandshake> {
        let hello = ExtendedHandshake {
            extensions: Extensions::from_iter([
                (MetadataMessage::NAME, THEIR_METADATA),
                (PexMessage::NAME, THEIR_PEX),
            ]),
            port,
            metadata_size,
            ..ExtendedHandshake::default()
        };
        let payload = hello.to_bytes();
        let hello = Message::Extended {
            id: 0,
            payload: &payload,
        };
        self.say(hello).await;
        self.hear(|message| match message {
            Message::Extended { id: 0, payload } => {
                Some(ExtendedHandshake::from_bytes(payload).unwrap())
            }
            _ => None,
        })
        .await
    }

    /// Names other peers, if the session speaks that extension under `id`.
    pub(crate) async fn exchange(&mut self, id: u8, peers: &[SocketAddr]) -> bool {
        let added = peers.iter().map(|address| PexPeer {
            address: *address,
            flags: PexFlags::NONE,
        });
        let message = PexMessage {
            added: added.collect(),
            dropped: Vec::new(),
        };
        let payload = message.to_bytes();
        let payload = &payload;
        self.say(Message::Extended { id, payload }).await
    }
}

/// Peers at an address that a session can dial. All of them do the same.
pub(crate) struct Strangers {
    pub(crate) address: SocketAddr,
    connections: Arc<AtomicUsize>,
    _task: JoinSet<()>,
}

impl Strangers {
    pub(crate) async fn start<F>(
        info_hash: InfoHash,
        reserved: Reserved,
        behaviour: impl Fn(Stranger) -> F + Send + 'static,
    ) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();
        let mut task = JoinSet::new();
        task.spawn(async move {
            let mut peers = JoinSet::new();
            while let Ok((socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                if let Some(peer) = Stranger::greet(socket, info_hash, reserved).await {
                    peers.spawn(behaviour(peer));
                }
            }
        });
        Self {
            address,
            connections,
            _task: task,
        }
    }

    /// How often it was dialled.
    pub(crate) fn connections(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }
}

/// Says that it has everything and gives to everybody, but never answers.
pub(crate) async fn never_answers(mut peer: Stranger) {
    peer.say(Message::HaveAll).await;
    peer.say(Message::Unchoke).await;
    peer.hear(|_| None::<()>).await;
}

/// Answers every request with bytes that are wrong.
pub(crate) async fn lies(mut peer: Stranger) {
    peer.say(Message::HaveAll).await;
    peer.say(Message::Unchoke).await;
    let request = |message: Message<'_>| match message {
        Message::Request(block) => Some(block),
        _ => None,
    };
    while let Some(block) = peer.hear(request).await {
        let data = vec![0xee; block.length as usize];
        let lie = Message::Piece {
            index: block.index,
            begin: block.begin,
            data: &data,
        };
        if !peer.say(lie).await {
            return;
        }
    }
}

/// Sends bytes without a meaning, for ever.
pub(crate) async fn babbles(mut peer: Stranger) {
    let mut random = crate::common::Random::new(3);
    loop {
        let bytes: Vec<u8> = (0..4096).map(|_| random.byte()).collect();
        if peer.socket.write_all(&bytes).await.is_err() {
            return;
        }
        sleep(Duration::from_millis(1)).await;
    }
}
