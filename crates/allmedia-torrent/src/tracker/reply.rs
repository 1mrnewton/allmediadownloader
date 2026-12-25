//! What a tracker answers, the same for HTTP and UDP, and the bounds its
//! numbers are held to.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use super::Error;
use crate::PeerId;

/// The most peers one reply gives. What a tracker sends beyond them is
/// dropped. Trackers send 50 to 200.
pub const MAX_PEERS: usize = 1_000;

/// The shortest time between two announces a tracker can ask for: a smaller
/// number counts as this.
pub const MIN_INTERVAL: Duration = Duration::from_secs(60);

/// The longest time between two announces a tracker can ask for: a larger
/// number counts as this, so that no tracker can put a client to sleep.
pub const MAX_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// The time between two announces when a tracker names none.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// The longest text of a tracker that is kept, in characters.
const MAX_MESSAGE: usize = 300;

/// The longest tracker id that is sent back. It goes into a link.
const MAX_TRACKER_ID: usize = 256;

/// A peer as a tracker names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Peer {
    /// Where it accepts connections. The port is never 0.
    pub address: SocketAddr,
    /// Its id. Only the old form of an HTTP reply has it.
    pub id: Option<PeerId>,
}

/// The answer to an announce.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reply {
    /// How long to wait before the next regular announce. Between
    /// [`MIN_INTERVAL`] and [`MAX_INTERVAL`] whatever the tracker said, and
    /// not shorter than `min_interval`.
    pub interval: Duration,
    /// How long to wait at least, even when more peers are wanted. Within
    /// the same bounds. A UDP reply has none; there the interval itself is
    /// the least (BEP 15).
    pub min_interval: Option<Duration>,
    /// Peers that have the whole torrent.
    pub complete: Option<u32>,
    /// Peers that are still downloading.
    pub incomplete: Option<u32>,
    /// Peers to connect to: IPv4 first, each address once, at most
    /// [`MAX_PEERS`]. This client can be among them.
    pub peers: Vec<Peer>,
    /// Something the tracker wants the user to know. The announce counts all
    /// the same.
    pub warning: Option<String>,
    /// To be sent back as [`Announce::tracker_id`](super::Announce::tracker_id).
    pub tracker_id: Option<Vec<u8>>,
}

impl Reply {
    /// A reply with the intervals, given in seconds, brought within bounds.
    pub(super) fn new(interval: Option<i64>, min_interval: Option<i64>, peers: Vec<Peer>) -> Self {
        let min_interval = min_interval.map(bounded);
        let interval = interval.map_or(DEFAULT_INTERVAL, bounded);
        Self {
            interval: interval.max(min_interval.unwrap_or_default()),
            min_interval,
            complete: None,
            incomplete: None,
            peers,
            warning: None,
            tracker_id: None,
        }
    }
}

fn bounded(seconds: i64) -> Duration {
    // A negative number is no less nonsense than zero.
    Duration::from_secs(seconds.try_into().unwrap_or(0)).clamp(MIN_INTERVAL, MAX_INTERVAL)
}

/// A torrent's counts in the answer to a scrape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Swarm {
    /// Peers that have the whole torrent.
    pub complete: u32,
    /// Peers that are still downloading.
    pub incomplete: u32,
    /// How often the torrent has been downloaded to the end.
    pub downloaded: u32,
}

/// Gathers the peers of one reply and keeps out what is no use.
#[derive(Default)]
pub(super) struct Peers {
    /// With their addresses as the tracker wrote them.
    kept: Vec<Peer>,
    /// The same addresses in canonical form.
    seen: HashSet<SocketAddr>,
}

impl Peers {
    pub(super) fn is_full(&self) -> bool {
        self.kept.len() >= MAX_PEERS
    }

    /// Keeps the peer unless there are enough, it is there already, or
    /// nothing can be connected to at its address.
    pub(super) fn add(&mut self, ip: IpAddr, port: u16, id: Option<PeerId>) {
        // An IPv4 address in IPv6 clothes is the same peer.
        let canonical = ip.to_canonical();
        let nowhere = canonical.is_unspecified()
            || canonical.is_multicast()
            || matches!(canonical, IpAddr::V4(ip) if ip.is_broadcast());
        if port == 0 || nowhere || self.is_full() {
            return;
        }
        if self.seen.insert(SocketAddr::new(canonical, port)) {
            let address = SocketAddr::new(ip, port);
            self.kept.push(Peer { address, id });
        }
    }

    /// Adds a compact list of IPv4 peers (BEP 23): four bytes of address and
    /// two of port each.
    pub(super) fn add_compact_v4(&mut self, list: &[u8]) -> Result<(), Error> {
        self.add_compact::<4, 6>(list, |ip| Ipv4Addr::from(ip).into())
    }

    /// Adds a compact list of IPv6 peers (BEP 7): sixteen bytes of address
    /// and two of port each.
    pub(super) fn add_compact_v6(&mut self, list: &[u8]) -> Result<(), Error> {
        self.add_compact::<16, 18>(list, |ip| Ipv6Addr::from(ip).into())
    }

    fn add_compact<const IP: usize, const ENTRY: usize>(
        &mut self,
        list: &[u8],
        address: fn([u8; IP]) -> IpAddr,
    ) -> Result<(), Error> {
        let (entries, rest) = list.as_chunks::<ENTRY>();
        if !rest.is_empty() {
            return Err(Error::CompactLength {
                length: list.len(),
                entry: ENTRY,
            });
        }
        for entry in entries {
            if self.is_full() {
                break;
            }
            if let Some((ip, port)) = entry.split_first_chunk::<IP>()
                && let Ok(port) = port.try_into()
            {
                self.add(address(*ip), u16::from_be_bytes(port), None);
            }
        }
        Ok(())
    }

    /// The peers with canonical addresses, ready to connect to.
    pub(super) fn into_vec(self) -> Vec<Peer> {
        let peers = self.kept.into_iter();
        peers
            .map(|peer| Peer {
                address: canonical(peer.address),
                ..peer
            })
            .collect()
    }

    /// The addresses in the form the tracker wrote them in.
    pub(super) fn into_addresses(self) -> Vec<SocketAddr> {
        self.kept.iter().map(|peer| peer.address).collect()
    }
}

/// The address with an IPv4 address in IPv6 clothes made a plain one.
pub(super) fn canonical(address: SocketAddr) -> SocketAddr {
    SocketAddr::new(address.ip().to_canonical(), address.port())
}

/// Makes the text of a tracker fit to be shown. The readers are handed one of
/// these, because what a text may repeat of the tracker's link has to come
/// out while the text is whole: half a key would not be recognised.
pub(super) type Wording<'a> = dyn Fn(&[u8]) -> String + Sync + 'a;

/// A tracker's text, fit to be shown: of bounded length, on one line, with
/// U+FFFD for what is not UTF-8.
pub(super) fn message(bytes: &[u8]) -> String {
    // A character has at most four bytes.
    let bytes = &bytes[..bytes.len().min(4 * MAX_MESSAGE)];
    let text: String = String::from_utf8_lossy(bytes)
        .trim_start()
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(MAX_MESSAGE)
        .collect();
    text.trim().to_owned()
}

/// A tracker id worth sending back.
pub(super) fn tracker_id(bytes: &[u8]) -> Option<Vec<u8>> {
    (1..=MAX_TRACKER_ID)
        .contains(&bytes.len())
        .then(|| bytes.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_are_kept_within_bounds() {
        let intervals = |interval, min_interval| {
            let reply = Reply::new(interval, min_interval, Vec::new());
            (
                reply.interval.as_secs(),
                reply.min_interval.map(|wait| wait.as_secs()),
            )
        };
        assert_eq!(intervals(Some(1_800), Some(300)), (1_800, Some(300)));
        assert_eq!(intervals(None, None), (1_800, None));
        assert_eq!(intervals(Some(0), Some(-5)), (60, Some(60)));
        assert_eq!(intervals(Some(i64::MIN), None), (60, None));
        assert_eq!(
            intervals(Some(i64::MAX), Some(i64::MAX)),
            (21_600, Some(21_600))
        );
        // The least wait also holds for a regular announce.
        assert_eq!(intervals(Some(600), Some(900)), (900, Some(900)));
    }

    #[test]
    fn only_peers_that_can_be_reached_are_kept_and_each_once() {
        let mut peers = Peers::default();
        for (ip, port) in [
            ("192.0.2.1", 0),
            ("0.0.0.0", 80),
            ("224.0.0.1", 80),
            ("255.255.255.255", 80),
            ("::", 80),
            ("ff02::1", 80),
            ("192.0.2.1", 80),
            ("::ffff:192.0.2.1", 80),
            ("192.0.2.1", 81),
            ("127.0.0.1", 80),
            ("2001:db8::1", 80),
        ] {
            peers.add(ip.parse().unwrap(), port, None);
        }
        let kept: Vec<String> = peers
            .into_vec()
            .iter()
            .map(|peer| peer.address.to_string())
            .collect();
        assert_eq!(
            kept,
            [
                "192.0.2.1:80",
                "192.0.2.1:81",
                "127.0.0.1:80",
                "[2001:db8::1]:80"
            ]
        );
    }

    #[test]
    fn a_long_list_is_cut() {
        let list: Vec<u8> = (0..5_000_u32)
            .flat_map(|n| {
                let [.., high, low] = n.to_be_bytes();
                [10, 0, high, low, 0x1a, 0xe1]
            })
            .collect();
        let mut peers = Peers::default();
        peers.add_compact_v4(&list).unwrap();
        assert_eq!(peers.into_vec().len(), MAX_PEERS);
    }

    #[test]
    fn messages_are_short_and_on_one_line() {
        assert_eq!(
            message(b" no\nsuch\ttorrent\0 \xff "),
            "no such torrent  \u{fffd}"
        );
        assert_eq!(message(&[b'a'; 100_000]).len(), MAX_MESSAGE);
        assert_eq!(
            message("\u{1f600}".repeat(1_000).as_bytes())
                .chars()
                .count(),
            MAX_MESSAGE
        );
    }

    #[test]
    fn only_a_short_tracker_id_is_kept() {
        assert_eq!(tracker_id(b"abc"), Some(b"abc".to_vec()));
        assert_eq!(tracker_id(b""), None);
        assert_eq!(tracker_id(&[0; 257]), None);
    }
}
