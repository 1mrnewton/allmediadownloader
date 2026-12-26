//! A private torrent (BEP 27): its peers come from its tracker, and nobody
//! else hears of it.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use allmedia_torrent::peer::Message;
use allmedia_torrent::pex::PexMessage;
use allmedia_torrent::session::{
    Error, PeerFinder, PeerSource, Session, TorrentRequest, TorrentState,
};
use allmedia_torrent::storage::{DiskStorage, Selection};
use allmedia_torrent::{Info, InfoHash, Magnet};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};

use crate::magnets::{album, link};
use crate::network::with_dht;
use crate::servers::HttpTracker;
use crate::storage_support::{Folder, Torrent};
use crate::stranger::{EXTENDED, Stranger, THEIR_PEX};
use crate::support::*;

/// The album, for members only.
fn private_album() -> Torrent {
    let public = album();
    let mut raw = public.info.as_bytes().to_vec();
    assert_eq!(raw.pop(), Some(b'e'));
    raw.extend(b"7:privatei1ee");
    let info = Info::from_bytes(&raw).unwrap();
    assert!(info.is_private());
    Torrent { info, ..public }
}

/// What looks like a node of the DHT, never answers, and notes what it is
/// asked.
struct Ear {
    address: SocketAddr,
    heard: Arc<Mutex<Vec<Vec<u8>>>>,
    _task: JoinSet<()>,
}

impl Ear {
    async fn open() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let notes = heard.clone();
        let mut task = JoinSet::new();
        task.spawn(async move {
            let mut buffer = [0; 2_048];
            while let Ok((length, _)) = socket.recv_from(&mut buffer).await {
                notes.lock().unwrap().push(buffer[..length].to_vec());
            }
        });
        Self {
            address,
            heard,
            _task: task,
        }
    }

    /// How many packets came, and how many of them name the torrent.
    fn heard(&self, info_hash: InfoHash) -> (usize, usize) {
        let heard = self.heard.lock().unwrap();
        let names = |packet: &&Vec<u8>| {
            let mut parts = packet.windows(20);
            parts.any(|part| part == info_hash.as_bytes())
        };
        (heard.len(), heard.iter().filter(names).count())
    }
}

/// What a stranger gets to hear of others.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Gossip {
    ports: usize,
    exchanges: usize,
}

/// Listens until the test is over.
async fn listen(mut stranger: Stranger, gossip: Arc<Mutex<Gossip>>) {
    let note = |message: Message<'_>| {
        let mut gossip = gossip.lock().unwrap();
        match message {
            Message::Port(_) => gossip.ports += 1,
            Message::Extended { id: THEIR_PEX, .. } => gossip.exchanges += 1,
            _ => {}
        }
        None::<()>
    };
    stranger.hear(note).await;
}

#[tokio::test]
async fn it_asks_no_dht_and_tells_no_peer_of_others() {
    let tracker = HttpTracker::saying(b"d8:intervali900e5:peers0:e").await;
    for is_private in [false, true] {
        let torrent = if is_private { private_album() } else { album() };
        let info_hash = torrent.info.info_hash();
        // One is known from the start, the other is named by a peer.
        let (first, second) = (Ear::open().await, Ear::open().await);
        let config = with_dht(&[first.address.to_string()], None);
        let session = Session::start(config).await.unwrap();
        let folder = Folder::new();
        let trackers = [tracker.link("/announce")];
        let request = request_with(&torrent, &folder, &trackers);
        let handle = session.add(request).unwrap();
        until(&handle, "ready", |stats| {
            matches!(stats.state, TorrentState::Downloading)
        })
        .await;

        let gossip = Arc::new(Mutex::new(Gossip::default()));
        let mut strangers = JoinSet::new();
        for port in [1, 2] {
            let address = session.local_addr();
            let mut stranger = Stranger::connect(address, info_hash, EXTENDED)
                .await
                .unwrap();
            assert_eq!(stranger.theirs.has_dht(), !is_private);
            let hello = stranger.introduce(Some(port), None).await.unwrap();
            let pex = hello.extensions.id(PexMessage::NAME);
            assert_eq!(pex.is_some(), !is_private);
            // It says all this whether or not it is asked to.
            stranger.say(Message::Port(second.address.port())).await;
            let nobody = SocketAddr::from(([127, 0, 0, 9], port));
            stranger.exchange(pex.unwrap_or(2), &[nobody]).await;
            strangers.spawn(listen(stranger, gossip.clone()));
        }
        let source = PeerSource::Dht;
        handle
            .add_peers(source, [SocketAddr::from(([127, 0, 0, 9], 3))])
            .await
            .unwrap();

        if is_private {
            // More than a public one needs for all of it, as is seen before.
            sleep(Duration::from_millis(2_500)).await;
            assert_eq!(first.heard(info_hash).1, 0);
            assert_eq!(second.heard(info_hash), (0, 0));
            assert_eq!(*gossip.lock().unwrap(), Gossip::default());
            // The two that are there.
            assert_eq!(handle.stats().addresses, 2);
        } else {
            let end = Instant::now() + LIMIT;
            loop {
                let heard = *gossip.lock().unwrap();
                if heard.ports == 2
                    && heard.exchanges == 2
                    && first.heard(info_hash).1 > 0
                    && second.heard(info_hash).0 > 0
                {
                    break;
                }
                assert!(Instant::now() < end, "{heard:?}");
                sleep(Duration::from_millis(5)).await;
            }
        }
        let lines = handle.trackers().await.unwrap();
        let has_dht = lines.iter().any(|line| line.name == PeerFinder::Dht);
        assert_eq!(has_dht, !is_private);
        assert_eq!(handle.peers().await.unwrap().len(), 2);
        session.stop().await;
    }
}

#[tokio::test]
async fn without_a_tracker_it_does_not_start() {
    let torrent = private_album();
    let session = session().await;
    let folder = Folder::new();
    let error = session.add(request(&torrent, &folder)).unwrap_err();
    assert!(matches!(error, Error::PrivateWithoutTracker));
    assert_eq!(
        error.to_string(),
        "the torrent is private, so its peers come from its tracker only, and it names none"
    );
    assert!(session.torrents().is_empty());

    // Of a link that is known when the details are here.
    let tracker = HttpTracker::saying(b"d8:intervali900e5:peers0:e").await;
    let trackers = [tracker.link("/announce")];
    let given = Folder::new();
    torrent.save(&given.root());
    let giver = crate::support::session().await;
    let seed = giver
        .add(request_with(&torrent, &given, &trackers))
        .unwrap();
    downloaded(&seed).await;
    let taker = Session::start(with_dht(&[], None)).await.unwrap();
    let link = link(&torrent, &[&giver]);
    for start in [
        TorrentRequest::magnet(link.clone()),
        TorrentRequest::magnet_into(link.clone(), folder.root()),
    ] {
        let handle = taker.add(start).unwrap();
        let failed = timeout(LIMIT, handle.downloaded()).await.unwrap();
        assert!(
            matches!(failed, Err(Error::PrivateWithoutTracker)),
            "{failed:?}"
        );
        handle.stop().await.unwrap();
    }

    // With one it goes on. What came from strangers meanwhile is forgotten,
    // and so are those who came themselves. It is a new session, because the
    // seed knows where the other one listens and would come too early.
    let late = Session::start(with_dht(&[], None)).await.unwrap();
    let link = Magnet::new(torrent.info.info_hash()).with_tracker(&trackers[0]);
    let handle = late.add(TorrentRequest::magnet(link)).unwrap();
    assert_eq!(handle.trackers().await.unwrap().len(), 2);
    let nobody = [SocketAddr::from(([127, 0, 0, 9], 3))];
    handle.add_peers(PeerSource::Dht, nobody).await.unwrap();
    until(&handle, "looking", |stats| {
        matches!(stats.state, TorrentState::GettingDetails(_))
    })
    .await;
    let mut stranger = Stranger::connect(late.local_addr(), torrent.info.info_hash(), EXTENDED)
        .await
        .unwrap();
    stranger.introduce(Some(4), None).await.unwrap();
    until(&handle, "told of both", |stats| stats.addresses == 2).await;
    let source = PeerSource::Caller;
    handle
        .add_peers(source, [giver.local_addr()])
        .await
        .unwrap();
    timeout(LIMIT, handle.details()).await.unwrap().unwrap();
    until(&handle, "waiting", |stats| {
        matches!(stats.state, TorrentState::WaitingForChoice) && stats.addresses == 1
    })
    .await;
    assert_eq!(handle.trackers().await.unwrap().len(), 1);
    let storage = DiskStorage::open(folder.root(), &torrent.info, Selection::all()).unwrap();
    handle.choose(storage, Vec::new()).await.unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    for session in [session, giver, taker, late] {
        session.stop().await;
    }
}
