//! Peers that connect to us, and the torrents they can ask for.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tracing::debug;

use super::handle::TorrentHandle;
use super::wire;
use crate::peer::{Handshake, Reserved};
use crate::{InfoHash, PeerId};

/// How many connections may be without a whole handshake at a time.
const MOST_WAITING: usize = 64;

/// How many of them may come from one IP address, so that nobody can take
/// all the places.
const MOST_WAITING_PER_IP: usize = 8;

/// The pause after a connection could not be accepted, which mostly means
/// that there are too many open files.
const PAUSE: Duration = Duration::from_millis(200);

/// What our side of a connection can do.
pub(super) fn offered(has_dht: bool) -> Reserved {
    let offered = Reserved::NONE.with_fast().with_extension_protocol();
    if has_dht { offered.with_dht() } else { offered }
}

/// Somebody who has connected and asked for a torrent.
#[derive(Debug)]
pub(super) struct Arrival {
    pub(super) socket: TcpStream,
    pub(super) address: SocketAddr,
    pub(super) handshake: Handshake,
    /// Its place among the connections of the session.
    pub(super) permit: OwnedSemaphorePermit,
}

/// A torrent of the session, as the listener sees it.
#[derive(Debug)]
struct Entry {
    arrivals: mpsc::Sender<Arrival>,
    sign: Arc<Sign>,
    handle: TorrentHandle,
}

/// What a torrent lets the listener know.
#[derive(Debug, Default)]
struct Sign {
    /// False while the torrent wants nobody.
    is_open: AtomicBool,
    /// Peers are told that we have a DHT node.
    has_dht: AtomicBool,
}

/// The torrents of a session, by info-hash.
#[derive(Debug, Default)]
pub(super) struct Torrents(Mutex<HashMap<InfoHash, Entry>>);

impl Torrents {
    fn lock(&self) -> MutexGuard<'_, HashMap<InfoHash, Entry>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Enters a torrent, until the place that comes back is dropped. `None`
    /// if it is there already.
    pub(super) fn enter(
        self: &Arc<Self>,
        info_hash: InfoHash,
        handle: TorrentHandle,
        arrivals: mpsc::Sender<Arrival>,
    ) -> Option<Place> {
        let mut entries = self.lock();
        if entries.contains_key(&info_hash) {
            return None;
        }
        let sign = Arc::<Sign>::default();
        let entry = Entry {
            arrivals,
            sign: sign.clone(),
            handle,
        };
        entries.insert(info_hash, entry);
        Some(Place {
            torrents: self.clone(),
            info_hash,
            sign,
        })
    }

    pub(super) fn get(&self, info_hash: InfoHash) -> Option<TorrentHandle> {
        self.lock()
            .get(&info_hash)
            .map(|entry| entry.handle.clone())
    }

    pub(super) fn all(&self) -> Vec<TorrentHandle> {
        self.lock()
            .values()
            .map(|entry| entry.handle.clone())
            .collect()
    }

    /// Where to send those who ask for a torrent, if it wants them, and what
    /// we can do.
    fn door(&self, info_hash: InfoHash) -> Option<(mpsc::Sender<Arrival>, Reserved)> {
        let entries = self.lock();
        let Entry { arrivals, sign, .. } = entries.get(&info_hash)?;
        let offered = offered(sign.has_dht.load(Ordering::Relaxed));
        let is_open = sign.is_open.load(Ordering::Relaxed);
        is_open.then(|| (arrivals.clone(), offered))
    }
}

/// The place of a torrent among those of the session. Held by the task that
/// owns the torrent, and free again when that ends.
#[derive(Debug)]
pub(super) struct Place {
    torrents: Arc<Torrents>,
    info_hash: InfoHash,
    sign: Arc<Sign>,
}

impl Place {
    /// Says whether peers may connect.
    pub(super) fn open(&self, is_open: bool) {
        self.sign.is_open.store(is_open, Ordering::Relaxed);
    }

    /// Says whether peers are told that we have a DHT node.
    pub(super) fn show_dht(&self, has_dht: bool) {
        self.sign.has_dht.store(has_dht, Ordering::Relaxed);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.torrents.lock().remove(&self.info_hash);
    }
}

/// Accepts connections for ever, reads whom they want, and hands them over.
/// Whoever asks for a torrent that is not there gets no answer.
pub(super) async fn listen(
    listener: TcpListener,
    torrents: Arc<Torrents>,
    peer_id: PeerId,
    connections: Arc<Semaphore>,
    limit: Duration,
) {
    let mut greetings: JoinSet<IpAddr> = JoinSet::new();
    let mut waiting: HashMap<IpAddr, usize> = HashMap::new();
    loop {
        tokio::select! {
            Some(ip) = greetings.join_next() => {
                // They do nothing that could break off.
                if let Ok(ip) = ip
                    && let Some(count) = waiting.get_mut(&ip)
                {
                    *count -= 1;
                    if *count == 0 {
                        waiting.remove(&ip);
                    }
                }
            }
            accepted = listener.accept(), if greetings.len() < MOST_WAITING => {
                let (socket, address) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        debug!(%error, "a connection could not be accepted");
                        sleep(PAUSE).await;
                        continue;
                    }
                };
                let ip = address.ip().to_canonical();
                let count = waiting.entry(ip).or_default();
                if *count >= MOST_WAITING_PER_IP {
                    continue;
                }
                *count += 1;
                let address = SocketAddr::new(ip, address.port());
                let greeting = greet(socket, address, torrents.clone(), peer_id, connections.clone());
                greetings.spawn(async move {
                    let _ = timeout(limit, greeting).await;
                    ip
                });
            }
        }
    }
}

async fn greet(
    mut socket: TcpStream,
    address: SocketAddr,
    torrents: Arc<Torrents>,
    peer_id: PeerId,
    connections: Arc<Semaphore>,
) {
    let mut door = None;
    let greeted = wire::answer(&mut socket, |info_hash| {
        // The place is taken before we answer, so that a peer that is
        // answered has one.
        let permit = connections.try_acquire_owned().ok()?;
        let (arrivals, reserved) = torrents.door(info_hash)?;
        door = Some((arrivals, permit));
        Some(Handshake {
            reserved,
            info_hash,
            peer_id,
        })
    })
    .await;
    match (greeted, door) {
        (Ok(handshake), Some((arrivals, permit))) if handshake.peer_id != peer_id => {
            // If the torrent has many to look at already, this one is turned
            // away.
            let _ = arrivals.try_send(Arrival {
                socket,
                address,
                handshake,
                permit,
            });
        }
        (Err(error), _) => debug!(%address, %error, "somebody was turned away"),
        // Ourselves, or a door that was never asked for.
        _ => {}
    }
}
