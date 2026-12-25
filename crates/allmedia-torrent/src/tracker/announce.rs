//! What a client tells a tracker: the announce request as plain data.

use crate::peer_id::random_bytes;
use crate::{InfoHash, NoRandomBytes, PeerId};

/// A random key for [`Announce::key`].
///
/// The key lets a tracker know a client again when its address changes. Make
/// one for each torrent when it is started and send it with every announce.
pub fn random_key() -> Result<u32, NoRandomBytes> {
    random_bytes().map(u32::from_be_bytes)
}

/// Why an announce is sent now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Event {
    /// A regular announce, sent because the interval has passed or because
    /// more peers are needed.
    #[default]
    None,
    /// The first announce of a download.
    Started,
    /// The download has just finished. Not sent for a torrent that was
    /// complete when it was started.
    Completed,
    /// The client is leaving the swarm.
    Stopped,
}

impl Event {
    /// The word an HTTP tracker reads; `None` for a regular announce, which
    /// carries no `event`.
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Started => Some("started"),
            Self::Completed => Some("completed"),
            Self::Stopped => Some("stopped"),
        }
    }

    /// The number a UDP tracker reads (BEP 15): 0 none, 1 completed,
    /// 2 started, 3 stopped.
    pub fn number(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Completed => 1,
            Self::Started => 2,
            Self::Stopped => 3,
        }
    }

    /// The event a UDP tracker's number stands for. `None` for a number
    /// above 3.
    pub fn from_number(number: u32) -> Option<Self> {
        match number {
            0 => Some(Self::None),
            1 => Some(Self::Completed),
            2 => Some(Self::Started),
            3 => Some(Self::Stopped),
            _ => None,
        }
    }
}

/// One announce: everything a client tells a tracker about itself and one
/// torrent.
///
/// The same value is sent to an HTTP tracker as the query of a link
/// ([`http::announce_url`](super::http::announce_url)) and to a UDP tracker
/// as a packet ([`udp::Request`](super::udp::Request)).
///
/// ```
/// use allmedia_torrent::tracker::{Announce, Event};
/// use allmedia_torrent::{InfoHash, PeerId};
///
/// let id = PeerId::with_suffix(*b"abcdefghijkl");
/// let mut announce = Announce::new(InfoHash::of(b"abc"), id, 6881);
/// announce.left = 1_048_576;
/// announce.event = Event::Started;
/// assert_eq!(announce.downloaded, 0);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Announce {
    /// The torrent.
    pub info_hash: InfoHash,
    /// Who announces.
    pub peer_id: PeerId,
    /// The TCP port the client accepts peers on.
    pub port: u16,
    /// Bytes sent to peers since `started` was announced.
    pub uploaded: u64,
    /// Bytes received from peers since `started` was announced.
    pub downloaded: u64,
    /// Bytes still missing. Zero makes the client a seed in the tracker's
    /// eyes, so while the size is not known yet (a magnet link) this must be
    /// some other number.
    pub left: u64,
    /// Why the announce is sent.
    pub event: Event,
    /// How many peers the client would like. `None` leaves the number to
    /// the tracker (about 50 is common). Zero is right for `stopped`.
    pub num_want: Option<u32>,
    /// A number the tracker can know the client again by, should its
    /// address change. See [`random_key`].
    pub key: u32,
    /// The `tracker id` an HTTP tracker handed out in an earlier reply, to
    /// be sent back to that tracker and to no other. UDP has none.
    pub tracker_id: Option<Vec<u8>>,
}

impl Announce {
    /// A regular announce for a torrent of which nothing has been sent or
    /// received and nothing is left: set `left`, `event` and the counters
    /// as they are.
    pub fn new(info_hash: InfoHash, peer_id: PeerId, port: u16) -> Self {
        Self {
            info_hash,
            peer_id,
            port,
            uploaded: 0,
            downloaded: 0,
            left: 0,
            event: Event::None,
            num_want: None,
            key: 0,
            tracker_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_keys_differ() {
        let keys: Vec<u32> = (0..4).map(|_| random_key().unwrap()).collect();
        // Four equal 32-bit numbers in a row would be a broken generator.
        assert!(keys.iter().any(|key| *key != keys[0]));
    }

    #[test]
    fn events_have_the_words_and_numbers_of_the_protocols() {
        assert_eq!(Event::None.as_str(), None);
        assert_eq!(Event::Started.as_str(), Some("started"));
        assert_eq!(Event::Completed.as_str(), Some("completed"));
        assert_eq!(Event::Stopped.as_str(), Some("stopped"));
        // BEP 15: 0 none, 1 completed, 2 started, 3 stopped.
        assert_eq!(Event::None.number(), 0);
        assert_eq!(Event::Completed.number(), 1);
        assert_eq!(Event::Started.number(), 2);
        assert_eq!(Event::Stopped.number(), 3);
        for event in [
            Event::None,
            Event::Started,
            Event::Completed,
            Event::Stopped,
        ] {
            assert_eq!(Event::from_number(event.number()), Some(event));
        }
        assert_eq!(Event::from_number(4), None);
        assert_eq!(Event::default(), Event::None);
    }

    #[test]
    fn a_new_announce_is_a_regular_one() {
        let announce = Announce::new(InfoHash::new([1; 20]), PeerId::new([2; 20]), 6881);
        assert_eq!(announce.event, Event::None);
        assert_eq!(announce.port, 6881);
        assert_eq!(
            (announce.uploaded, announce.downloaded, announce.left),
            (0, 0, 0)
        );
        assert_eq!(announce.num_want, None);
        assert_eq!(announce.tracker_id, None);
    }
}
