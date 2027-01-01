//! The one session of the app, and the limits that count for all torrents.

use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use allmedia_engine::RateLimiter;
use allmedia_net::Net;
use allmedia_settings::PORTS;
use allmedia_torrent::{
    InfoHash,
    session::{DhtSettings, Session, SessionConfig, TorrentRequest},
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tracing::{info, warn};

use super::{TorrentConfig, failures, kept::Kept, limits::OwnLimits, run::Event};
use crate::{Failure, FailureKind, TakenPort, task::Internal};

/// How many ports are tried before the system may name one.
const TRIES: usize = 20;

/// How long the session may take to say goodbye. Its torrents have stopped
/// by then, but for those that wait for a choice.
const GOODBYE: Duration = Duration::from_secs(2);

/// What the settings say about a session that is to be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Wishes {
    pub(crate) port: Option<u16>,
    pub(crate) find_peers: bool,
}

/// Starts the session with the first torrent and stops it with the core.
pub(crate) struct Hub {
    config: TorrentConfig,
    net: Net,
    /// The app's limit for all downloads.
    down: RateLimiter,
    /// The limit for all torrents together that send.
    pub(crate) up: RateLimiter,
    pub(crate) kept: Kept,
    itx: mpsc::UnboundedSender<Internal>,
    wishes: Mutex<Wishes>,
    session: AsyncMutex<Slot>,
}

enum Slot {
    /// No torrent has run yet.
    Empty,
    Running(Arc<Session>),
    Stopped,
}

impl Hub {
    pub(crate) fn new(
        config: TorrentConfig,
        net: Net,
        down: RateLimiter,
        kept: Kept,
        itx: mpsc::UnboundedSender<Internal>,
        wishes: Wishes,
    ) -> Self {
        Self {
            config,
            net,
            down,
            up: RateLimiter::unlimited(),
            kept,
            itx,
            wishes: Mutex::new(wishes),
            session: AsyncMutex::new(Slot::Empty),
        }
    }

    pub(crate) fn config(&self) -> &TorrentConfig {
        &self.config
    }

    /// For the next start of the session.
    pub(crate) fn wish(&self, wishes: Wishes) {
        *self.wishes.lock().unwrap_or_else(PoisonError::into_inner) = wishes;
    }

    /// The session, which is started if this is the first torrent.
    pub(crate) async fn session(&self) -> Result<Arc<Session>, Failure> {
        let mut slot = self.session.lock().await;
        match &*slot {
            Slot::Running(session) => return Ok(session.clone()),
            Slot::Stopped => return Err(failures::stopped()),
            Slot::Empty => {}
        }
        let session = self.start().await.map_err(|e| {
            warn!("torrents can't start: {e}");
            Failure::new(
                FailureKind::Network,
                format!("couldn't open a port for torrents: {e}"),
            )
        })?;
        let session = Arc::new(session);
        *slot = Slot::Running(session.clone());
        Ok(session)
    }

    async fn start(&self) -> io::Result<Session> {
        let wishes = *self.wishes.lock().unwrap_or_else(PoisonError::into_inner);
        let dht = match self.config.dht.unwrap_or(wishes.find_peers) {
            false => None,
            true => {
                let mut dht = DhtSettings::default();
                dht.bootstrap.clone_from(&self.config.bootstrap);
                dht.saved = self.kept.dht().await;
                Some(dht)
            }
        };
        let open = async |address: SocketAddr| {
            let mut config = SessionConfig::new(self.net.clone());
            config.listen = address;
            config.dht = dht.clone();
            Session::start(config).await
        };
        let any = |port| SocketAddr::from((self.config.ip, port));
        if let Some(port) = self.config.port {
            return open(any(port)).await;
        }
        if let Some(port) = wishes.port {
            match open(any(port)).await {
                Ok(session) => return Ok(session),
                Err(e) => {
                    let session = open(any(0)).await?;
                    let used = session.local_addr().port();
                    warn!(
                        "port {port} can't be used for torrents ({e}); port {used} takes its \
                         place until the next start"
                    );
                    let taken = TakenPort {
                        wanted: port,
                        used,
                        is_in_use: e.kind() == io::ErrorKind::AddrInUse,
                    };
                    let _ = self.itx.send(Internal::Torrent(Event::PortTaken(taken)));
                    return Ok(session);
                }
            }
        }
        for _ in 0..TRIES {
            let port = a_port()?;
            if let Ok(session) = open(any(port)).await {
                info!("torrents have the port {port} from now on");
                let _ = self.itx.send(Internal::Torrent(Event::Port(port)));
                return Ok(session);
            }
        }
        open(any(0)).await
    }

    /// Adds the limits to a torrent, beside its own. The one for downloads is
    /// that of the whole app: a torrent has its share in it like any other
    /// download.
    pub(crate) fn limit(&self, request: &mut TorrentRequest, own: &OwnLimits) {
        request.down = Some(own.down(self.down.share()));
        request.up = Some(own.up(self.up.share()));
    }

    /// The limits for all, for downloads and for what is sent, in bytes per
    /// second. 0 is none.
    pub(crate) fn rates(&self) -> (u64, u64) {
        (self.down.rate(), self.up.rate())
    }

    /// Where peers can connect. `None` while there is no session.
    pub(crate) async fn address(&self) -> Option<SocketAddr> {
        match &*self.session.lock().await {
            Slot::Running(session) => Some(session.local_addr()),
            Slot::Empty | Slot::Stopped => None,
        }
    }

    /// Ends a torrent that the session still has.
    pub(crate) async fn forget(&self, info_hash: InfoHash) {
        let session = match &*self.session.lock().await {
            Slot::Running(session) => session.clone(),
            Slot::Empty | Slot::Stopped => return,
        };
        if let Some(handle) = session.get(info_hash) {
            let _ = handle.stop().await;
        }
    }

    /// Ends the session and keeps what it knows of the DHT. No other is
    /// started after this.
    pub(crate) async fn stop(&self) {
        let slot = std::mem::replace(&mut *self.session.lock().await, Slot::Stopped);
        let Slot::Running(session) = slot else {
            return;
        };
        match tokio::time::timeout(GOODBYE, session.stop()).await {
            Ok(state) => {
                if let Some(dht) = state.dht {
                    self.kept.keep_dht(dht).await;
                }
            }
            Err(_) => warn!("the torrents took too long to stop"),
        }
    }
}

/// A port that is not one of the system's own.
fn a_port() -> io::Result<u16> {
    // The standard library's hasher is seeded by the system's random numbers.
    use std::hash::{BuildHasher, RandomState};
    let random = RandomState::new().hash_one(0_u8);
    let count = u64::from(PORTS.end() - PORTS.start()) + 1;
    let port = u64::from(*PORTS.start()) + random % count;
    u16::try_from(port).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_port_is_one_the_settings_take_and_not_always_the_same() {
        let ports: Vec<u16> = (0..50).map(|_| a_port().unwrap()).collect();
        assert!(ports.iter().all(|port| PORTS.contains(port)));
        assert!(ports.iter().any(|port| *port != ports[0]));
    }
}
